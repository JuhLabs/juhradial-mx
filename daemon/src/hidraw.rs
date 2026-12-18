//! HID++ protocol handler for reading diverted button events via hidraw
//!
//! When buttons are diverted via HID++ configuration (Logitech's proprietary
//! protocol), they send HID++ notifications instead of standard evdev events.
//! This module reads those notifications from the hidraw device.
//!
//! SPDX-License-Identifier: GPL-3.0

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::mpsc;

use crate::evdev::GestureEvent;

/// Logitech vendor ID
pub const LOGITECH_VENDOR_ID: u16 = 0x046D;

/// Bolt receiver product ID
pub const BOLT_RECEIVER_PID: u16 = 0xC548;

/// HID++ report types
pub const HIDPP_SHORT: u8 = 0x10;
pub const HIDPP_LONG: u8 = 0x11;

/// HID++ 2.0 feature for diverted buttons
pub const FEATURE_REPROG_CONTROLS_V4: u16 = 0x1B04;

/// Diverted button notification function ID
pub const DIVERTED_BUTTONS_EVENT: u8 = 0x00;
/// REPROG_CONTROLS_V4 divertedRawMouseXYDataEvent (function 1): the motion
/// of a button diverted with raw XY while it is held, `dx` and `dy` as
/// big-endian i16 in bytes 4-7. The mouse sends these instead of moving the
/// pointer, so a directional gesture leaves the cursor where it was.
pub const RAW_XY_EVENT: u8 = 0x01;

/// HID++ 1.0 receiver notification sub-id: "device connection". Bolt and
/// Unifying receivers emit this SHORT report when a paired device's radio
/// link comes up or goes down, with byte 4 bit 6 set when the link is NOT
/// established. It arrives on the same hidraw node as the 2.0 feature
/// events, with the sub-id in the byte that 2.0 uses for the feature index.
pub const RECEIVER_CONNECTION_SUB_ID: u8 = 0x41;

/// Whether a report is a divertedButtonsEvent: function 0 with software id 0
/// (a notification; a reply to anyone's request carries its sender's id), on
/// the REPROG_CONTROLS_V4 index when that is known. Without these checks a
/// function-0 reply on any feature (getCount, another tool's request) was
/// decoded as a button press from its payload bytes.
fn is_diverted_button_event(feature_index: u8, function_sw_id: u8, reprog_controls: Option<u8>) -> bool {
    function_sw_id == DIVERTED_BUTTONS_EVENT << 4
        && reprog_controls.is_none_or(|index| index == feature_index)
}

/// Minimum spacing between divert-refresh triggers. A flapping radio link
/// (mouse at the edge of range) can emit connection notifications in bursts;
/// re-applying diverts is idempotent but costs HID++ round-trips, so bursts
/// are coalesced instead of refreshing per report (same spirit as the 500ms
/// hotplug debounce that guards issue #15).
const DIVERT_REFRESH_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Known button CIDs (Control IDs) for MX Master 4
pub mod button_cid {
    /// Middle button
    pub const MIDDLE_BUTTON: u16 = 82;
    /// Back button
    pub const BACK_BUTTON: u16 = 83;
    /// Forward button
    pub const FORWARD_BUTTON: u16 = 86;
    /// Gesture button (thumb button)
    pub const GESTURE_BUTTON: u16 = 195;
    /// Smart shift (scroll wheel click)
    pub const SMART_SHIFT: u16 = 196;
    /// Haptic feedback button (if present)
    pub const HAPTIC: u16 = 416;
}

/// A pause longer than this between thumb-wheel reports starts a new gesture.
/// Slow deliberate rotation reports about every 220 ms, with gaps up to about
/// 370 ms measured inside one turn, so the limit sits well above that. The
/// rotation status byte ends a gesture sooner on devices that report it.
const THUMBWHEEL_IDLE_RESET: std::time::Duration = std::time::Duration::from_millis(1000);

/// Most action repeats one thumb-wheel report may send, however fast the turn.
const THUMBWHEEL_MAX_REPEATS: u32 = 8;

/// Turns raw thumb-wheel counts into whole steps (issue #204). The wheel
/// sends 1 count per report when turned slowly and up to 7 when turned fast,
/// so one action per report made a light brush change the volume and a short
/// turn sweep it end to end.
#[derive(Debug, Default)]
struct ThumbwheelAccumulator {
    /// Counts not yet spent on a step (signed, |counts| < threshold).
    counts: i32,
    last: Option<Instant>,
    /// Mode the counts were collected for.
    mode: Option<crate::config::ThumbwheelMode>,
}

impl ThumbwheelAccumulator {
    /// Add one report's counts and return the whole steps completed (signed,
    /// rounded toward zero); the remainder waits for the next report. A
    /// reversal, a pause or a mode change drops the leftover counts first.
    fn feed(
        &mut self,
        delta: i32,
        threshold: i32,
        mode: crate::config::ThumbwheelMode,
        now: Instant,
    ) -> i32 {
        let idle = self
            .last
            .is_some_and(|last| now.duration_since(last) > THUMBWHEEL_IDLE_RESET);
        let reversed = self.counts != 0 && (self.counts < 0) != (delta < 0);
        if idle || reversed || self.mode != Some(mode) {
            self.counts = 0;
        }
        self.mode = Some(mode);
        self.last = Some(now);
        self.counts += delta;
        let steps = self.counts / threshold;
        self.counts %= threshold;
        steps
    }
}

/// HID++ hidraw handler for reading diverted button events
pub struct HidrawHandler {
    /// Channel to send gesture events
    event_tx: mpsc::Sender<GestureEvent>,
    /// Path to the hidraw device
    device_path: Option<PathBuf>,
    /// Time when gesture button was pressed
    press_time: Option<Instant>,
    /// Device file handle
    device: Option<File>,
    /// Device index (for Bolt receiver, typically 0x02)
    /// Reserved for future HID++ feature discovery
    _device_index: u8,
    /// Feature index for REPROG_CONTROLS_V4 (discovered at runtime)
    /// Reserved for future HID++ feature discovery
    _reprog_feature_index: Option<u8>,
    /// CIDs diverted for macros (not gesture buttons)
    /// Macro bindings (read live, so a new binding works without a restart).
    trigger_map: Option<crate::macros::SharedTriggerMap>,
    /// Track which macro CID is currently pressed (for release detection)
    active_macro_cid: Option<u16>,
    /// Shared configuration for button action lookup
    shared_config: Option<crate::config::SharedConfig>,
    /// The action that was triggered on button press (for release handling)
    active_button_action: Option<crate::config::ButtonAction>,
    /// A Custom button went down since all buttons were last up: its release
    /// must reach the daemon even when another button took over the slot.
    custom_down: bool,
    /// ThumbWheel feature index (0x2150), used to disambiguate diverted
    /// thumb-wheel rotation notifications from diverted button events.
    thumbwheel_feature_index: Option<u8>,
    /// Rotation counts collected toward the next thumb-wheel step.
    thumbwheel_counts: ThumbwheelAccumulator,
    /// Applied per-app profile and the profile map: its thumb-wheel mode
    /// overrides the global one while it is in front.
    profile_source: Option<(crate::replay::SharedActiveProfile, crate::profiles::SharedHardwareProfiles)>,
    /// Feature indices for device-originated hardware notifications (battery,
    /// host, DPI, ratchet), used for live hardware readback.
    notification_indices: crate::hidpp::notifications::NotificationIndices,
    /// Live KWin availability (D-Bus name ownership), used to pick the cursor
    /// backend on KDE instead of the XDG_CURRENT_DESKTOP env var (issue #32).
    kwin_available: Option<crate::compositor::KWinAvailability>,
    /// Set when the device announced it came (back) online, meaning its
    /// volatile HID++ state (button/thumb-wheel divert) is gone and must be
    /// re-applied (issue #102). `start()` returns so the hidraw loop can run
    /// its existing refresh path; the loop reads the flag via
    /// `take_divert_refresh_needed()`.
    divert_refresh_needed: bool,
    /// Receiver slot of the mouse (link-down notifications for it mean away).
    mouse_device_index: Option<u8>,
    /// Timestamp of the last accepted refresh trigger, for debouncing.
    last_refresh_trigger: Option<Instant>,
    /// Native KWin scripting client backed by the daemon's session connection.
    kwin_scripting: Option<crate::compositor::KWinScripting>,
    /// Gaming mode, to hand a game's ring job to the main loop (see
    /// gaming::ring_job_active).
    gaming_mode: Option<crate::gaming::SharedGamingMode>,
    /// Cursor-delta tracker for directional gestures, fed by the evdev loop.
    gesture_tracker: Option<crate::gesture::SharedGestureTracker>,
    /// The press in flight is a directional gesture (no radial menu traffic).
    directional_press: bool,
    /// Drop the next raw XY report: the first one after a press is spurious
    /// on REPROG_CONTROLS_V4 version 5 and later.
    skip_first_raw_xy: bool,
}

/// Map HID++ CID to evdev key code for macro trigger forwarding
pub fn cid_to_evdev_keycode(cid: u16) -> Option<u16> {
    match cid {
        button_cid::BACK_BUTTON => Some(0x113),    // BTN_SIDE
        button_cid::FORWARD_BUTTON => Some(0x114), // BTN_EXTRA
        button_cid::MIDDLE_BUTTON => Some(0x112),  // BTN_MIDDLE
        _ => None,
    }
}

/// Map evdev key code to HID++ CID (reverse of cid_to_evdev_keycode)
pub fn evdev_keycode_to_cid(keycode: u16) -> Option<u16> {
    match keycode {
        0x113 => Some(button_cid::BACK_BUTTON),    // BTN_SIDE -> Back
        0x114 => Some(button_cid::FORWARD_BUTTON), // BTN_EXTRA -> Forward
        0x112 => Some(button_cid::MIDDLE_BUTTON),  // BTN_MIDDLE -> Middle
        _ => None,
    }
}

impl HidrawHandler {
    /// Create a new hidraw handler
    pub fn new(event_tx: mpsc::Sender<GestureEvent>) -> Self {
        Self {
            event_tx,
            device_path: None,
            press_time: None,
            device: None,
            _device_index: 0x02, // Default for Bolt receiver
            _reprog_feature_index: None,
            trigger_map: None,
            active_macro_cid: None,
            shared_config: None,
            active_button_action: None,
            custom_down: false,
            thumbwheel_feature_index: None,
            thumbwheel_counts: ThumbwheelAccumulator::default(),
            profile_source: None,
            notification_indices: Default::default(),
            kwin_available: None,
            divert_refresh_needed: false,
            mouse_device_index: None,
            last_refresh_trigger: None,
            kwin_scripting: None,
            gaming_mode: None,
            gesture_tracker: None,
            directional_press: false,
            skip_first_raw_xy: false,
        }
    }

    /// Share the live KWin availability flag so the gesture handler can pick the
    /// cursor backend by D-Bus capability rather than an environment string.
    pub fn set_kwin_availability(&mut self, kwin: crate::compositor::KWinAvailability) {
        self.kwin_available = Some(kwin);
    }

    /// Reuse the daemon's native D-Bus connection for KWin cursor scripts.
    pub fn set_kwin_scripting(&mut self, scripting: crate::compositor::KWinScripting) {
        self.kwin_scripting = Some(scripting);
    }

    pub fn set_gaming_mode(&mut self, gaming: crate::gaming::SharedGamingMode) {
        self.gaming_mode = Some(gaming);
    }

    /// Share the directional-gesture tracker (started here on a directional
    /// press, accumulated by the evdev loop, read back on release).
    pub fn set_gesture_tracker(&mut self, tracker: crate::gesture::SharedGestureTracker) {
        self.gesture_tracker = Some(tracker);
    }


    /// Register CIDs that are diverted for macro triggers (not gesture buttons)
    pub fn set_trigger_map(&mut self, map: crate::macros::SharedTriggerMap) {
        self.trigger_map = Some(map);
    }

    /// Whether a diverted CID is a button a macro is bound to.
    fn is_macro_cid(&self, cid: u16) -> bool {
        let Some(code) = cid_to_evdev_keycode(cid) else { return false };
        self.trigger_map
            .as_ref()
            .and_then(|m| m.read().ok())
            .is_some_and(|m| m.get(code).is_some())
    }

    /// Register the ThumbWheel feature index so diverted rotation notifications
    /// can be told apart from diverted button events (both use function id 0).
    pub fn set_mouse_device_index(&mut self, index: Option<u8>) {
        self.mouse_device_index = index;
    }

    /// Called on every (re)connect, so leftover rotation counts from before
    /// a disconnect never complete a step afterwards.
    pub fn set_thumbwheel_feature_index(&mut self, index: Option<u8>) {
        self.thumbwheel_feature_index = index;
        self.thumbwheel_counts = ThumbwheelAccumulator::default();
    }

    /// Share the applied per-app profile, so rotation uses its thumb-wheel
    /// mode (the profile diverts the wheel for that mode).
    pub fn set_profile_source(
        &mut self,
        active: crate::replay::SharedActiveProfile,
        profiles: crate::profiles::SharedHardwareProfiles,
    ) {
        self.profile_source = Some((active, profiles));
    }

    /// Register the feature indices used to decode device-originated hardware
    /// notifications (battery, host, DPI, ratchet) for live readback.
    pub fn set_notification_indices(
        &mut self,
        indices: crate::hidpp::notifications::NotificationIndices,
    ) {
        self.notification_indices = indices;
    }

    /// Set the shared configuration for button action lookup
    pub fn set_shared_config(&mut self, config: crate::config::SharedConfig) {
        self.shared_config = Some(config);
    }

    /// Record that the device came (back) online and needs its volatile
    /// diverts re-applied. Debounced so a flapping radio link cannot turn
    /// into a refresh storm.
    fn flag_divert_refresh(&mut self, reason: &str) {
        let now = Instant::now();
        if let Some(last) = self.last_refresh_trigger {
            if now.duration_since(last) < DIVERT_REFRESH_DEBOUNCE {
                tracing::debug!(reason, "Divert refresh trigger debounced");
                return;
            }
        }
        self.last_refresh_trigger = Some(now);
        self.divert_refresh_needed = true;
        tracing::info!(reason, "Device back online - volatile diverts need re-apply");
    }

    /// Consume the divert-refresh flag. Returns true when `start()` exited
    /// because the device came back online (issue #102).
    pub fn take_divert_refresh_needed(&mut self) -> bool {
        std::mem::take(&mut self.divert_refresh_needed)
    }



    /// Find the Logitech hidraw device for HID++ button events
    ///
    /// Supports multiple receiver types:
    /// - Bolt receiver (046D:C548)
    /// - Unifying receiver (046D:C52B)
    /// - Direct USB connection (046D:B034, etc.)
    pub fn find_device() -> Result<PathBuf, HidrawError> {
        // Scan /sys/class/hidraw/ for Logitech devices
        let hidraw_dir = crate::hidpp::hidraw_class_dir();
        if !hidraw_dir.exists() {
            return Err(HidrawError::DeviceNotFound);
        }

        let mut candidates: Vec<(PathBuf, String, u8)> = Vec::new();

        for entry in std::fs::read_dir(&hidraw_dir).map_err(HidrawError::IoError)? {
            let entry = entry.map_err(HidrawError::IoError)?;
            let path = entry.path();

            // Check uevent for vendor/product ID
            let uevent_path = path.join("device/uevent");
            if let Ok(uevent) = std::fs::read_to_string(&uevent_path) {
                // MX Keypad has its own worker and must not receive mouse writes.
                if mx_keypad::matches_device(&uevent) { continue; }
                // Check for Logitech vendor ID (046D)
                if !uevent.contains("046D") && !uevent.contains("046d") {
                    continue;
                }

                // Prioritize by connection type
                let priority = if uevent.contains("C548") || uevent.contains("c548") {
                    // Bolt receiver - highest priority for HID++ events
                    3
                } else if uevent.contains("C52B") || uevent.contains("c52b") {
                    // Unifying receiver
                    2
                } else if uevent.contains("B034") || uevent.contains("b034") {
                    // MX Master 4 direct USB
                    2
                } else {
                    // Other Logitech device
                    1
                };

                if let Some(name) = path.file_name() {
                    let dev_path = PathBuf::from("/dev").join(name);
                    candidates.push((dev_path, uevent, priority));
                }
            }
        }

        // Sort by priority (highest first)
        candidates.sort_by_key(|c| std::cmp::Reverse(c.2));

        // Prefer interface 2 (input2) which is typically used for HID++ communication
        let max_priority = candidates.first().map(|(_, _, p)| *p).unwrap_or(0);
        for (dev_path, uevent, priority) in &candidates {
            if *priority == max_priority && uevent.contains("input2") {
                tracing::info!(
                    path = %dev_path.display(),
                    "Found Logitech hidraw device (interface 2)"
                );
                return Ok(dev_path.clone());
            }
        }

        // Fall back to first highest-priority candidate if no input2 found
        if let Some((dev_path, _, _)) = candidates.into_iter().next() {
            tracing::info!(
                path = %dev_path.display(),
                "Found Logitech hidraw device (fallback)"
            );
            return Ok(dev_path);
        }

        tracing::warn!("Logitech hidraw device not found");
        Err(HidrawError::DeviceNotFound)
    }

    /// What identifies the device behind a hidraw node across a replug, from
    /// its HID uevent: the device id, the physical path (USB port and
    /// interface for a receiver) and the unique id (the device's address
    /// over Bluetooth). The node's number changes when a receiver is plugged
    /// back in; this does not.
    fn node_identity_in(class_dir: &std::path::Path, path: &std::path::Path) -> Option<String> {
        let uevent = std::fs::read_to_string(class_dir.join(path.file_name()?).join("device/uevent")).ok()?;
        identity_from_uevent(&uevent)
    }

    /// The hidraw node that has `identity` now, if its device is present.
    fn find_by_identity_in(class_dir: &std::path::Path, identity: &str) -> Option<PathBuf> {
        std::fs::read_dir(class_dir)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let uevent = std::fs::read_to_string(entry.path().join("device/uevent")).ok()?;
                (identity_from_uevent(&uevent).as_deref() == Some(identity))
                    .then(|| PathBuf::from("/dev").join(entry.file_name()))
            })
            .min()
    }

    /// Which hidraw node the event listener should open. `manager_path` is
    /// the node the HID++ manager reached the mouse on, `mouse_node` the
    /// remembered identity of that node (updated here), `last` the node the
    /// listener used last (none means auto-detect).
    ///
    /// The manager's node wins. With no mouse held, the node that has the
    /// remembered identity now is taken if it is present, otherwise `last`.
    ///
    /// That middle step matters with a second Logitech receiver plugged in.
    /// While the mouse's receiver is away (a KVM, a replug) the listener
    /// falls back to the other one. When the mouse's receiver returns, the
    /// mouse links a few seconds after the node appears, and its receiver
    /// announces that on its own node. A listener left on the other receiver
    /// never reads it, and the mouse stays unseen until the next battery
    /// poll, up to a minute later.
    pub fn listener_node(
        manager_path: Option<PathBuf>,
        mouse_node: &mut Option<String>,
        last: Option<PathBuf>,
    ) -> Option<PathBuf> {
        Self::listener_node_in(&crate::hidpp::hidraw_class_dir(), manager_path, mouse_node, last)
    }

    /// The receiver (or Bluetooth link) of a node identity as `listener_node`
    /// remembers it, in the form the evdev scan compares input nodes with
    /// (`evdev::receiver_key`).
    pub fn receiver_of(identity: &str) -> Option<String> {
        let mut fields = identity.split('|').skip(1);
        crate::evdev::receiver_key(fields.next()?, fields.next()?)
    }

    fn listener_node_in(
        class_dir: &std::path::Path,
        manager_path: Option<PathBuf>,
        mouse_node: &mut Option<String>,
        last: Option<PathBuf>,
    ) -> Option<PathBuf> {
        if let Some(path) = manager_path {
            if let Some(identity) = Self::node_identity_in(class_dir, &path) {
                *mouse_node = Some(identity);
            }
            return Some(path);
        }
        mouse_node
            .as_deref()
            .and_then(|identity| Self::find_by_identity_in(class_dir, identity))
            .or(last)
    }

    /// Open the hidraw device for reading (auto-detect)
    pub fn open(&mut self) -> Result<(), HidrawError> {
        let path = Self::find_device()?;
        self.open_path(&path)
    }

    /// Open a specific hidraw device path for reading
    ///
    /// Used when the HidppDevice has already identified which Bolt receiver
    /// has the MX Master 4, to avoid connecting to the wrong receiver.
    pub fn open_path(&mut self, path: &std::path::Path) -> Result<(), HidrawError> {
        // Open with O_RDONLY and O_NONBLOCK
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    tracing::error!(
                        "Permission denied opening {:?}. The node should be root:input mode 0660 \
                         (check: ls -l {:?}) and this daemon's user must be in the 'input' group. \
                         Fix: sudo usermod -aG input $USER, then REBOOT (or fully log out and back \
                         in) so the systemd --user manager picks up the group, a stale session \
                         that predates the group change cannot access the device. See issue #52.",
                        path, path
                    );
                    HidrawError::PermissionDenied
                } else if e.kind() == io::ErrorKind::NotFound {
                    HidrawError::DeviceNotFound
                } else {
                    HidrawError::IoError(e)
                }
            })?;

        self.device_path = Some(path.to_path_buf());
        self.device = Some(file);

        tracing::info!(path = %path.display(), "Opened hidraw device for HID++ events");
        Ok(())
    }

    /// Start listening for HID++ diverted button events
    pub async fn start(&mut self) -> Result<(), HidrawError> {
        if self.device.is_none() {
            self.open()?;
        }

        let mut buf = [0u8; 64]; // HID++ reports are max 64 bytes

        tracing::info!("Listening for HID++ diverted button events...");

        loop {
            // Get device reference for read
            let read_result = {
                let device = self.device.as_mut().ok_or(HidrawError::DeviceNotFound)?;
                device.read(&mut buf)
            };

            // Process result outside of borrow
            match read_result {
                Ok(len) if len >= 7 => {
                    self.process_hidpp_report(&buf[..len]).await;
                    // The device announced it came back online (power switch,
                    // radio sleep): its volatile diverts are gone. Return so
                    // the hidraw loop re-applies them (issue #102).
                    if self.divert_refresh_needed {
                        return Ok(());
                    }
                }
                Ok(_) => {
                    // Short read, ignore
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // No data available, sleep before retry. The previous 1ms
                    // poll generated 1000 wakeups/sec on an idle mouse, which
                    // contended with the evdev forwarding task on the same
                    // tokio runtime. 10ms still keeps button latency well below
                    // the ~50ms human-perceptible threshold for click-to-action.
                    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                }
                Err(e) => {
                    tracing::error!(error = %e, "Error reading hidraw device");
                    return Err(HidrawError::IoError(e));
                }
            }
        }
    }

    /// Process a HID++ report
    async fn process_hidpp_report(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }

        let report_type = data[0];

        // Check for HID++ short or long report
        if report_type != HIDPP_SHORT && report_type != HIDPP_LONG {
            return; // Not a HID++ report
        }

        let _device_index = data[1];
        let feature_index = data[2];
        let function_sw_id = data[3];
        let function_id = function_sw_id >> 4;

        // Skip HID++ error responses (feature_index 0xFF) - these are NOT button events.
        // Error responses have function_id=0 in upper nibble which would falsely match
        // DIVERTED_BUTTONS_EVENT, producing bogus CIDs from error payload bytes.
        if feature_index == 0xFF {
            return;
        }

        // Receiver-protocol "device connection" notification: the Bolt keeps
        // its hidraw node while the mouse is off or asleep, so this SHORT
        // report (not any node hotplug) is what signals the radio coming back.
        // Byte 4 bit 6 set means "link not established" - only a link-up
        // report triggers a divert refresh (issue #102).
        if report_type == HIDPP_SHORT && feature_index == RECEIVER_CONNECTION_SUB_ID {
            if data.len() >= 5 && (data[4] & 0x40) == 0 {
                self.flag_divert_refresh("receiver device-connection notification");
            } else if data.len() >= 5 && Some(data[1]) == self.mouse_device_index {
                // Link-up is reported as connected once the refresh it
                // triggers reaches the mouse; link-down means it left.
                self.release_held_custom();
                if crate::link_state::report(crate::link_state::LinkState::Away, None) {
                    tracing::info!("Mouse link down (another host or switched off)");
                }
            }
            return;
        }

        // One receiver node carries every paired device's reports. With a
        // keyboard on the mouse's receiver its events (0x1004 battery,
        // backlight) would otherwise be decoded with the mouse's feature
        // indices: a wrong battery, or a phantom button press. Only receiver
        // slots (1..=6) are compared; a direct link (0xFF) has no neighbours.
        if self
            .mouse_device_index
            .is_some_and(|i| (1..=6).contains(&i) && i != data[1])
        {
            return;
        }

        // Log all HID++ reports for debugging
        tracing::debug!(
            report_type = format!("0x{:02X}", report_type),
            device_index = format!("0x{:02X}", _device_index),
            feature_index = format!("0x{:02X}", feature_index),
            function_id = function_id,
            data = format!("{:02X?}", &data[4..data.len().min(10)]),
            "HID++ report received"
        );

        // Live hardware readback: a report whose function/software-id low nibble
        // is zero is a SPONTANEOUS device event (not a response to a method we
        // issued). Route it by feature index to the notification decoder and, if
        // it decodes, surface it as a Hardware event and stop. Diverted button
        // and thumb-wheel events also have sw_id 0 but live on different feature
        // indices, so they fall through to their existing handlers below.
        if (function_sw_id & 0x0F) == 0 {
            if let Some(note) = self.notification_indices.route(feature_index, data) {
                tracing::debug!(?note, "Hardware notification decoded");
                use crate::hidpp::notifications::HardwareNotification as HN;
                match note {
                    // Wireless Device Status broadcast: the mouse just came
                    // back online and has cleared its volatile HID++ state.
                    // Internal signal only - nothing to surface on D-Bus.
                    HN::DeviceConnected => {
                        self.flag_divert_refresh("wireless device status broadcast");
                        return;
                    }
                    // An Easy-Switch return also clears volatile state; keep
                    // emitting the D-Bus signal as before, but refresh too.
                    HN::HostChanged { .. } => {
                        self.flag_divert_refresh("Easy-Switch host change");
                    }
                    _ => {}
                }
                let _ = self.event_tx.send(GestureEvent::Hardware(note)).await;
                return;
            }

            // Diverted thumb-wheel rotation events are spontaneous (sw_id 0) and
            // arrive on the ThumbWheel feature index (0x2150). Gating on sw_id
            // here is essential: the SetThumbwheelReporting *response* lands on
            // the same feature index with a non-zero sw_id, and must NOT be read
            // as a rotation (that fired a phantom volume/zoom the instant the
            // mode was enabled).
            if let Some(tw_idx) = self.thumbwheel_feature_index {
                if feature_index == tw_idx {
                    self.handle_thumbwheel_event(data).await;
                    return;
                }
            }

            // Raw XY motion of the diverted gesture button (directional
            // gestures). Gated on the REPROG_CONTROLS_V4 index: other
            // features' function-1 events (and getCidInfo replies, which
            // carry a non-zero sw_id and never reach here) must not count as
            // a drag.
            if function_id == RAW_XY_EVENT
                && self.notification_indices.reprog_controls == Some(feature_index)
            {
                self.handle_raw_xy_event(data);
                return;
            }
        }

        // Check for diverted button event (feature 0x1B04, function 0x00).
        // We also validate the CID in handle_button_event to ignore unknown buttons.
        if is_diverted_button_event(feature_index, function_sw_id, self.notification_indices.reprog_controls) {
            self.handle_button_event(data).await;
        }
    }

    /// Handle a diverted thumb-wheel rotation notification.
    ///
    /// The HID++ ThumbWheel (0x2150) rotation event carries a signed 16-bit
    /// rotation delta in bytes 4-5 (big endian) and the rotation status in
    /// byte 8. Deltas collect into steps of `threshold` counts, and each step
    /// maps to `speed` repeats of an action (volume / horizontal scroll /
    /// zoom) per the `thumbwheel` config section.
    async fn handle_thumbwheel_event(&mut self, data: &[u8]) {
        if data.len() < 6 {
            return;
        }

        // Rotation delta: signed 16-bit, big endian.
        let delta = i16::from_be_bytes([data[4], data[5]]);
        // rotationStatus, as measured on an MX Master 4: 0 inactive, 1 start,
        // 2 active, 3 stop. Start (it carries the first counts) and a
        // zero-delta stop or inactive report bound a gesture. Status 0 with
        // counts is not treated as a boundary, so a device that leaves the
        // byte at 0 still accumulates (idle and reversal resets still apply).
        let status = data.get(8).copied();
        if status == Some(1) || (delta == 0 && matches!(status, Some(0 | 3))) {
            self.thumbwheel_counts = ThumbwheelAccumulator::default();
        }
        if delta == 0 {
            return; // Status-only event (touch, rotation start/stop), no movement.
        }

        let profile_mode = self
            .profile_source
            .as_ref()
            .and_then(|(active, profiles)| crate::profiles::active_thumbwheel_mode(active, profiles));
        let cfg = match self.shared_config.as_ref().and_then(|c| c.read().ok()) {
            Some(c) => c.thumbwheel.clone().with_profile_mode(profile_mode),
            None => return,
        };
        if cfg.mode == crate::config::ThumbwheelMode::Off {
            return;
        }

        // Counts are collected before the software invert; inverting is a
        // sign flip, so steps and remainders come out the same, and resolve()
        // still applies the invert to the direction (issue #127).
        let steps = self.thumbwheel_counts.feed(
            i32::from(delta),
            i32::from(cfg.counts_per_step()),
            cfg.mode,
            Instant::now(),
        );
        if steps == 0 {
            return; // Below one step: a brush, or a slow turn still building up.
        }
        let output = match cfg.resolve(steps.signum() as i16) {
            Some(o) => o,
            None => return,
        };
        let repeats = (steps.unsigned_abs() * u32::from(cfg.repeats())).min(THUMBWHEEL_MAX_REPEATS) as u8;

        tracing::debug!(delta, steps, ?output, repeats, "ThumbWheel rotation");

        match output {
            crate::config::ThumbwheelOutput::Button(action) => {
                // Keep configured speed in one event and one helper invocation.
                let _ = self
                    .event_tx
                    .send(GestureEvent::ButtonActionEvent {
                        action,
                        pressed: true,
                        source: None,
                        repeats,
                    })
                    .await;
            }
            crate::config::ThumbwheelOutput::HorizontalScroll(dir) => {
                let _ = self
                    .event_tx
                    .send(GestureEvent::ThumbwheelScroll {
                        clicks: dir * repeats as i32,
                    })
                    .await;
            }
        }
    }

    /// Feed a divertedRawMouseXYDataEvent to the gesture tracker. The tracker
    /// ignores samples outside a directional press, so nothing is counted for
    /// a raw XY report that arrives while no press is in flight.
    fn handle_raw_xy_event(&mut self, data: &[u8]) {
        if data.len() < 8 {
            return;
        }
        if std::mem::take(&mut self.skip_first_raw_xy) {
            return;
        }
        let dx = i32::from(i16::from_be_bytes([data[4], data[5]]));
        let dy = i32::from(i16::from_be_bytes([data[6], data[7]]));
        if let Some(tracker) = &self.gesture_tracker {
            tracker.accumulate(dx, dy);
        }
    }

    /// Handle a diverted button event
    async fn handle_button_event(&mut self, data: &[u8]) {
        if data.len() < 7 {
            return;
        }

        // HID++ REPROG_CONTROLS_V4 diverted button notification format:
        // Byte 4-5: CID (Control ID) of the first pressed button (big endian)
        // Byte 6: Additional info or second button CID high byte
        // When no buttons are pressed, bytes 4-5 are 0x0000

        // Parse button CID from bytes 4-5 (big endian)
        let cid = ((data[4] as u16) << 8) | (data[5] as u16);

        // A CID of 0 means all buttons released
        let pressed = cid != 0;

        // One config read per event: whether this CID dispatches as a
        // configured action (gesture/haptic always; back/forward/middle/
        // shift-wheel only when reassigned, matching what divert applies),
        // which action, and whether the gesture button is in directional
        // mode, without re-locking per lookup.
        let (is_action, action, directional) =
            match self.shared_config.as_ref().and_then(|c| c.read().ok()) {
                Some(cfg) => {
                    let is_action = cid == button_cid::GESTURE_BUTTON
                        || cid == button_cid::HAPTIC
                        || cfg.remapped_button_cids().contains(&cid);
                    (is_action, cfg.action_for_cid(cid), cfg.directional_gestures_enabled())
                }
                None => {
                    // Fallback: gesture/haptic buttons default to radial menu
                    let action = match cid {
                        button_cid::GESTURE_BUTTON => crate::config::ButtonAction::VirtualDesktops,
                        button_cid::HAPTIC => crate::config::ButtonAction::RadialMenu,
                        _ => crate::config::ButtonAction::None,
                    };
                    (
                        cid == button_cid::GESTURE_BUTTON || cid == button_cid::HAPTIC,
                        action,
                        false,
                    )
                }
            };

        // Hot path: fires on every press/release, so keep logging at debug.
        tracing::debug!(
            cid = cid,
            pressed = pressed,
            known = is_action || cid == 0,
            raw_bytes = format!("{:02X} {:02X} {:02X}", data[4], data[5], data[6]),
            "Diverted button event"
        );

        // Settings lights the pin of whatever went down. Action presses
        // carry their CID already (ButtonActionEvent.source).
        let sends_action = is_action
            && action != crate::config::ButtonAction::RadialMenu
            && !(cid == button_cid::GESTURE_BUTTON && directional);
        if pressed && !sends_action {
            let _ = self.event_tx.send(GestureEvent::ButtonSeen { cid }).await;
        }

        if cid == button_cid::GESTURE_BUTTON && directional {
            // Directional gesture: track the drag only. No cursor query and
            // no Pressed event, so the radial overlay never opens for it.
            self.press_time = Some(Instant::now());
            self.directional_press = true;
            self.skip_first_raw_xy = self.notification_indices.reprog_controls_version >= 5;
            self.active_button_action = None;
            if let Some(tracker) = &self.gesture_tracker {
                let threshold = self
                    .shared_config
                    .as_ref()
                    .and_then(|c| c.read().ok().map(|c| c.buttons.gesture_directions.threshold_px))
                    .unwrap_or(0);
                // In the mouse's own counts at the DPI it runs now.
                tracker.set_threshold(crate::gesture::scaled_threshold(
                    threshold,
                    crate::hidpp::device::known_dpi(),
                ));
                tracker.start();
            }
            tracing::debug!(cid, "Gesture button pressed (directional)");
        } else if is_action {
            tracing::debug!(cid, %action, "Button pressed - config action lookup");

            if action == crate::config::ButtonAction::RadialMenu {
                // Radial menu flow: cursor query + ShowMenu via existing path
                self.active_button_action = Some(action);
                self.handle_gesture_button(true).await;
            } else {
                // Non-radial action: dispatch immediately via event channel
                self.custom_down |= action == crate::config::ButtonAction::Custom;
                self.active_button_action = Some(action);
                self.press_time = Some(Instant::now());
                let _ = self
                    .event_tx
                    .send(GestureEvent::ButtonActionEvent {
                        repeats: 1,
                        action,
                        pressed: true,
                        source: Some(cid),
                    })
                    .await;
            }
        } else if self.is_macro_cid(cid) {
            // Diverted macro button pressed - forward as MacroTriggered
            if let Some(key_code) = cid_to_evdev_keycode(cid) {
                tracing::debug!(
                    cid = cid,
                    key_code = format!("0x{:04X}", key_code),
                    "Macro button pressed (diverted)"
                );
                self.active_macro_cid = Some(cid);
                let _ = self
                    .event_tx
                    .send(GestureEvent::MacroTriggered {
                        key_code,
                        pressed: true,
                    })
                    .await;
            }
        } else if cid == 0 {
            // All buttons released. A held Custom whose slot another button
            // took over still gets its release (a duplicate is harmless).
            if std::mem::take(&mut self.custom_down)
                && self.active_button_action != Some(crate::config::ButtonAction::Custom)
            {
                let _ = self.event_tx.send(GestureEvent::ButtonActionEvent {
                    repeats: 1, action: crate::config::ButtonAction::Custom, pressed: false, source: None,
                }).await;
            }
            if self.press_time.is_some() && self.directional_press {
                self.directional_press = false;
                self.active_button_action = None;
                let duration_ms = self
                    .press_time
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(0);
                self.press_time = None;
                let (dx, dy) = self
                    .gesture_tracker
                    .as_ref()
                    .map(|t| t.finish())
                    .unwrap_or((0, 0));
                tracing::info!(duration_ms, dx, dy, "Gesture button released (directional)");
                let _ = self
                    .event_tx
                    .send(GestureEvent::GestureReleased { dx, dy, duration_ms })
                    .await;
            } else if self.press_time.is_some() {
                let active_action = self.active_button_action.take();
                match active_action {
                    Some(crate::config::ButtonAction::RadialMenu) | None => {
                        // Radial menu: send release to hide menu
                        self.handle_gesture_button(false).await;
                    }
                    Some(action) => {
                        // Non-radial action: send release event (no HideMenu)
                        let duration_ms = self
                            .press_time
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        self.press_time = None;
                        tracing::debug!(duration_ms, %action, "Button released (non-radial action)");
                        let _ = self
                            .event_tx
                            .send(GestureEvent::ButtonActionEvent {
                                repeats: 1,
                                action,
                                pressed: false,
                                source: None,
                            })
                            .await;
                    }
                }
            }
            if let Some(macro_cid) = self.active_macro_cid.take() {
                // Forward release event for the macro button
                if let Some(key_code) = cid_to_evdev_keycode(macro_cid) {
                    tracing::debug!(
                        cid = macro_cid,
                        key_code = format!("0x{:04X}", key_code),
                        "Macro button released (diverted)"
                    );
                    let _ = self
                        .event_tx
                        .send(GestureEvent::MacroTriggered {
                            key_code,
                            pressed: false,
                        })
                        .await;
                }
            }
        }
    }

    /// Handle gesture button press/release
    async fn handle_gesture_button(&mut self, pressed: bool) {
        if pressed {
            // Button pressed
            self.press_time = Some(Instant::now());

            // Desktop-aware cursor query:
            // - KDE: KWin script for accurate multi-monitor Wayland cursor
            // - Others (GNOME, Hyprland, Sway, COSMIC): direct query cascade
            // Pick the cursor backend by whether KWin owns its D-Bus name, not
            // by XDG_CURRENT_DESKTOP, which is empty when systemd starts the
            // daemon at cold boot and made KDE look non-KDE (issue #32).
            let kwin_owned = self
                .kwin_available
                .as_ref()
                .map(|k| k.is_owned())
                .unwrap_or(false);
            let ring_job = crate::gaming::ring_job_active(self.gaming_mode.as_ref());
            match crate::compositor::cursor_backend(kwin_owned && !ring_job) {
                crate::compositor::CursorBackend::KWin => {
                    tracing::info!(
                        kwin_owned,
                        "Gesture button PRESSED - triggering KWin cursor query"
                    );
                    let scripting = self.kwin_scripting.clone();
                    let event_tx = self.event_tx.clone();
                    crate::compositor::trigger_kwin_cursor_script(
                        scripting.as_ref(),
                        move || async move {
                            let (x, y) = Self::get_cursor_position().await;
                            tracing::warn!(
                                x,
                                y,
                                "KWin script failed, using fallback cursor position"
                            );
                            let _ = event_tx.send(GestureEvent::Pressed { x, y }).await;
                        },
                    )
                    .await;
                    // If KWin script succeeded, it calls ShowMenuAtCursor via D-Bus
                }
                crate::compositor::CursorBackend::Fallback => {
                    // The listener can be restarted while this waits (an
                    // input hotplug, a stale-listener check): the press is
                    // then dropped with nothing sent, and the menu does not
                    // open. Sending it from a detached task instead could
                    // deliver the press and lose the release with the
                    // restart, which leaves the menu open. The KWin branch
                    // above has waited the same way since it exists.
                    let (x, y) = Self::get_cursor_position().await;
                    tracing::info!(x, y, kwin_owned, "Gesture button PRESSED - cursor query");
                    let _ = self.event_tx.send(GestureEvent::Pressed { x, y }).await;
                }
            }
        } else {
            // Button released
            let duration_ms = self
                .press_time
                .map(|t| t.elapsed().as_millis() as u64)
                .unwrap_or(0);

            self.press_time = None;

            tracing::info!(duration_ms, "Gesture button RELEASED");

            let _ = self
                .event_tx
                .send(GestureEvent::Released { duration_ms })
                .await;
        }
    }

    /// Get current cursor position (fallback method), off the runtime's
    /// workers: see `cursor::get_cursor_position_off_runtime`.
    async fn get_cursor_position() -> (i32, i32) {
        let pos = crate::cursor::get_cursor_position_off_runtime().await;
        (pos.x, pos.y)
    }

    /// Check if handler is connected
    pub fn is_connected(&self) -> bool {
        self.device.is_some()
    }

    /// Get the currently opened hidraw path.
    pub fn device_path(&self) -> Option<PathBuf> {
        self.device_path.clone()
    }

    /// Close the current hidraw handle and clear transient press state.
    /// The mouse went away mid-hold (hidraw closed, or the receiver lost its
    /// link on an Easy-Switch): release a held Custom's keys on this computer.
    fn release_held_custom(&mut self) {
        if std::mem::take(&mut self.custom_down) {
            let _ = self.event_tx.try_send(GestureEvent::ButtonActionEvent {
                repeats: 1, action: crate::config::ButtonAction::Custom, pressed: false, source: None,
            });
        }
    }

    pub fn close(&mut self) {
        self.release_held_custom();
        self.device = None;
        self.device_path = None;
        self.press_time = None;
        self.active_macro_cid = None;
        self.active_button_action = None;
        self.directional_press = false;
    }
}

/// Hidraw error type
#[derive(Debug)]
pub enum HidrawError {
    /// Device not found
    DeviceNotFound,
    /// Permission denied
    PermissionDenied,
    /// I/O error
    IoError(std::io::Error),
}

impl std::fmt::Display for HidrawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HidrawError::DeviceNotFound => write!(f, "Logitech hidraw device not found"),
            HidrawError::PermissionDenied => {
                write!(f, "Permission denied. Ensure udev rules are installed.")
            }
            HidrawError::IoError(e) => write!(f, "I/O error: {}", e),
        }
    }
}

impl std::error::Error for HidrawError {}

/// `HID_ID`, `HID_PHYS` and `HID_UNIQ` of a HID uevent as one key: which
/// device (bus, vendor, product), where (USB port and interface, or the
/// Bluetooth adapter) and, over Bluetooth, which one. None without a physical
/// path. The id keeps another device plugged into the same port from
/// matching.
fn identity_from_uevent(uevent: &str) -> Option<String> {
    let field = |key: &str| uevent.lines().find_map(|line| line.strip_prefix(key)).unwrap_or("").trim();
    let phys = field("HID_PHYS=");
    (!phys.is_empty()).then(|| format!("{}|{phys}|{}", field("HID_ID="), field("HID_UNIQ=")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_button_cids() {
        assert_eq!(button_cid::GESTURE_BUTTON, 195);
        assert_eq!(button_cid::MIDDLE_BUTTON, 82);
        assert_eq!(button_cid::BACK_BUTTON, 83);
        assert_eq!(button_cid::FORWARD_BUTTON, 86);
    }

    #[test]
    fn test_hidpp_constants() {
        assert_eq!(HIDPP_SHORT, 0x10);
        assert_eq!(HIDPP_LONG, 0x11);
    }

    #[test]
    fn test_missing_hidraw_path_maps_to_device_not_found() {
        let (tx, _rx) = mpsc::channel(1);
        let mut handler = HidrawHandler::new(tx);
        let missing_path =
            std::env::temp_dir().join(format!("juhradial-missing-hidraw-{}", std::process::id()));

        let result = handler.open_path(&missing_path);

        assert!(matches!(result, Err(HidrawError::DeviceNotFound)));
    }

    #[test]
    fn test_hidraw_close_resets_connection_state() {
        let temp_file = tempfile::NamedTempFile::new().unwrap();
        let (tx, _rx) = mpsc::channel(1);
        let mut handler = HidrawHandler::new(tx);

        handler.open_path(temp_file.path()).unwrap();
        assert!(handler.is_connected());
        assert_eq!(handler.device_path(), Some(temp_file.path().to_path_buf()));

        handler.close();

        assert!(!handler.is_connected());
        assert_eq!(handler.device_path(), None);
    }

    fn test_handler() -> HidrawHandler {
        // The receiver is dropped: none of these reports reach the event
        // channel (connection paths return before sending), and the handler
        // ignores send failures anyway.
        let (tx, _rx) = mpsc::channel(4);
        HidrawHandler::new(tx)
    }

    /// Handler wired like `run_hidraw_loop`: shared config with directional
    /// gestures set as requested, plus the tracker the evdev loop would feed.
    fn directional_handler(
        enabled: bool,
    ) -> (
        HidrawHandler,
        mpsc::Receiver<GestureEvent>,
        crate::gesture::SharedGestureTracker,
    ) {
        let (tx, rx) = mpsc::channel(8);
        let mut h = HidrawHandler::new(tx);
        let config = crate::config::new_shared_config();
        config.write().unwrap().buttons.gesture_directions.enabled = enabled;
        config.write().unwrap().buttons.back = crate::config::ButtonAction::Copy;
        h.set_shared_config(config);
        let tracker = crate::gesture::GestureTracker::new_shared();
        h.set_gesture_tracker(tracker.clone());
        (h, rx, tracker)
    }

    /// REPROG_CONTROLS_V4 divertedButtonsEvent: bytes 4-5 carry the first
    /// pressed CID (big endian); CID 0 means everything released.
    fn diverted_button_report(cid: u16) -> [u8; 20] {
        let mut report = [0u8; 20];
        report[0] = 0x11;
        report[1] = 0x02;
        report[2] = 0x0b;
        report[4] = (cid >> 8) as u8;
        report[5] = cid as u8;
        report
    }

    fn drain(rx: &mut mpsc::Receiver<GestureEvent>) -> Vec<GestureEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    /// A directional press must never reach the overlay: no Pressed/Released
    /// (which would open the ring, stick it in toggle mode on a quick tap, or
    /// execute the hovered slice), only one GestureReleased with the drag.
    #[tokio::test]
    async fn directional_press_over_hidpp_emits_only_gesture_released() {
        let (mut h, mut rx, tracker) = directional_handler(true);

        h.handle_button_event(&diverted_button_report(button_cid::GESTURE_BUTTON))
            .await;
        assert!(tracker.is_active());
        // Only the pin-lighting notice, never Pressed.
        assert_eq!(
            drain(&mut rx),
            vec![GestureEvent::ButtonSeen { cid: button_cid::GESTURE_BUTTON }],
            "press must not emit Pressed"
        );

        // What the evdev loop feeds while the button is held.
        tracker.accumulate(-70, 12);

        h.handle_button_event(&diverted_button_report(0)).await;
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(
            matches!(events[0], GestureEvent::GestureReleased { dx: -70, dy: 12, .. }),
            "unexpected event: {:?}",
            events[0]
        );
        assert!(!tracker.is_active());
        assert!(!h.directional_press);
        assert!(h.press_time.is_none());
    }

    /// REPROG_CONTROLS_V4 divertedRawMouseXYDataEvent on feature index
    /// `feature` (function 1, sw_id 0): dx and dy as big-endian i16.
    fn raw_xy_report(feature: u8, dx: i16, dy: i16) -> [u8; 20] {
        let mut report = [0u8; 20];
        report[0] = 0x11;
        report[1] = 0x02;
        report[2] = feature;
        report[3] = RAW_XY_EVENT << 4;
        report[4..6].copy_from_slice(&dx.to_be_bytes());
        report[6..8].copy_from_slice(&dy.to_be_bytes());
        report
    }

    /// With the gesture button diverted with raw XY the drag arrives as HID++
    /// events on the REPROG_CONTROLS_V4 index (the pointer does not move):
    /// they count toward the gesture exactly as evdev motion would.
    #[tokio::test]
    async fn raw_xy_events_feed_the_directional_drag() {
        let (mut h, mut rx, tracker) = directional_handler(true);
        h.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
            reprog_controls: Some(0x0b),
            ..Default::default()
        });

        // Motion before the press is not a drag.
        h.process_hidpp_report(&raw_xy_report(0x0b, 50, 50)).await;
        h.handle_button_event(&diverted_button_report(button_cid::GESTURE_BUTTON)).await;
        assert!(tracker.is_active());
        h.process_hidpp_report(&raw_xy_report(0x0b, -40, 5)).await;
        h.process_hidpp_report(&raw_xy_report(0x0b, -30, 7)).await;
        // Function 1 on another feature's index is not motion.
        h.process_hidpp_report(&raw_xy_report(0x0c, 100, 100)).await;
        // A getCidInfo reply (function 1, our sw_id) on the same index is not motion.
        let mut reply = raw_xy_report(0x0b, 100, 100);
        reply[3] |= 0x01;
        h.process_hidpp_report(&reply).await;
        // Fewer than four parameter bytes: ignored rather than misread.
        h.process_hidpp_report(&raw_xy_report(0x0b, 100, 100)[..7]).await;

        h.handle_button_event(&diverted_button_report(0)).await;
        let events = drain(&mut rx);
        let released = events
            .iter()
            .find_map(|e| match e {
                GestureEvent::GestureReleased { dx, dy, .. } => Some((*dx, *dy)),
                _ => None,
            })
            .expect("GestureReleased");
        assert_eq!(released, (-70, 12), "{events:?}");
        assert!(!tracker.is_active());
    }

    /// REPROG_CONTROLS_V4 version 5 and later: the first raw XY report after
    /// a press is spurious and must not count; the second one does. On an
    /// older version every report counts.
    #[tokio::test]
    async fn first_raw_xy_sample_is_dropped_on_v5() {
        for (version, expected) in [(5u8, (-30, 7)), (4u8, (-70, 12))] {
            let (mut h, mut rx, _tracker) = directional_handler(true);
            h.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
                reprog_controls: Some(0x0b),
                reprog_controls_version: version,
                ..Default::default()
            });
            h.handle_button_event(&diverted_button_report(button_cid::GESTURE_BUTTON)).await;
            h.process_hidpp_report(&raw_xy_report(0x0b, -40, 5)).await;
            h.process_hidpp_report(&raw_xy_report(0x0b, -30, 7)).await;
            h.handle_button_event(&diverted_button_report(0)).await;
            let released = drain(&mut rx)
                .into_iter()
                .find_map(|e| match e {
                    GestureEvent::GestureReleased { dx, dy, .. } => Some((dx, dy)),
                    _ => None,
                })
                .expect("GestureReleased");
            assert_eq!(released, expected, "version {version}");
        }
    }

    /// A held Custom (hold-while-pressed keys) is released even when another
    /// diverted button takes the "first pressed" slot before everything is
    /// let go: its keys must never stay down.
    #[tokio::test]
    async fn held_custom_is_released_when_another_button_took_its_slot() {
        use crate::config::ButtonAction;
        let (tx, mut rx) = mpsc::channel(16);
        let mut h = HidrawHandler::new(tx);
        let config = crate::config::new_shared_config();
        config.write().unwrap().buttons.back = ButtonAction::Custom;
        config.write().unwrap().buttons.forward = ButtonAction::Copy;
        h.set_shared_config(config);
        let custom_edges = |events: &[GestureEvent]| -> Vec<bool> {
            events.iter().filter_map(|e| match e {
                GestureEvent::ButtonActionEvent { action: ButtonAction::Custom, pressed, .. } => Some(*pressed),
                _ => None,
            }).collect()
        };

        h.handle_button_event(&diverted_button_report(button_cid::BACK_BUTTON)).await;
        assert_eq!(custom_edges(&drain(&mut rx)), [true]);
        // Back let go while Forward is held: Forward is now the first pressed.
        h.handle_button_event(&diverted_button_report(button_cid::FORWARD_BUTTON)).await;
        let mut edges = custom_edges(&drain(&mut rx));
        h.handle_button_event(&diverted_button_report(0)).await;
        edges.extend(custom_edges(&drain(&mut rx)));
        assert!(!edges.is_empty() && edges.iter().all(|pressed| !pressed), "released, never pressed again: {edges:?}");
        assert!(!h.custom_down);

        // Plain press and release of the Custom button: exactly one release.
        h.handle_button_event(&diverted_button_report(button_cid::BACK_BUTTON)).await;
        h.handle_button_event(&diverted_button_report(0)).await;
        assert_eq!(custom_edges(&drain(&mut rx)), [true, false]);
    }

    /// A diverted-button event is a notification (software id 0) on the
    /// REPROG_CONTROLS_V4 index. A reply to a request (non-zero software id)
    /// or another feature's function-0 event is not a button press; with the
    /// index not known yet the software id alone decides.
    #[test]
    fn diverted_button_gate_needs_software_id_zero_and_the_reprog_index() {
        assert!(is_diverted_button_event(0x0b, 0x00, Some(0x0b)));
        assert!(!is_diverted_button_event(0x0b, 0x03, Some(0x0b)), "getCount reply, our sw id 3");
        assert!(!is_diverted_button_event(0x0b, 0x0B, Some(0x0b)), "another tool's reply (Solaar 0x0B)");
        assert!(!is_diverted_button_event(0x0c, 0x00, Some(0x0b)), "another feature's event");
        assert!(!is_diverted_button_event(0x0b, 0x10, Some(0x0b)), "raw XY is function 1");
        assert!(is_diverted_button_event(0x0c, 0x00, None), "index unknown: as before");
        assert!(!is_diverted_button_event(0x0c, 0x05, None), "a reply even then");
    }

    #[tokio::test]
    async fn only_real_diverted_button_notifications_reach_the_button_handler() {
        let (mut h, mut rx, _tracker) = directional_handler(false);
        h.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
            reprog_controls: Some(0x0b),
            ..Default::default()
        });
        let mut reply = diverted_button_report(button_cid::BACK_BUTTON);
        reply[3] = 0x03;
        h.process_hidpp_report(&reply).await;
        let mut other_feature = diverted_button_report(button_cid::BACK_BUTTON);
        other_feature[2] = 0x0c;
        h.process_hidpp_report(&other_feature).await;
        assert!(drain(&mut rx).is_empty(), "neither is a press");

        h.process_hidpp_report(&diverted_button_report(button_cid::BACK_BUTTON)).await;
        h.process_hidpp_report(&diverted_button_report(0)).await;
        assert_eq!(drain(&mut rx).len(), 2, "press and release");
    }

    /// With the feature off (the default and every existing config) the
    /// gesture button dispatches exactly as before.
    #[tokio::test]
    async fn directional_off_keeps_legacy_gesture_dispatch() {
        let (mut h, mut rx, tracker) = directional_handler(false);

        h.handle_button_event(&diverted_button_report(button_cid::GESTURE_BUTTON))
            .await;
        assert!(!tracker.is_active());
        h.handle_button_event(&diverted_button_report(0)).await;

        assert_eq!(
            drain(&mut rx),
            vec![
                GestureEvent::ButtonActionEvent {
                    repeats: 1,
                    action: crate::config::ButtonAction::VirtualDesktops,
                    pressed: true,
                    source: Some(button_cid::GESTURE_BUTTON),
                },
                GestureEvent::ButtonActionEvent {
                    repeats: 1,
                    action: crate::config::ButtonAction::VirtualDesktops,
                    pressed: false,
                    source: None,
                },
            ]
        );
    }

    /// Directional mode only claims the gesture button; other reassigned
    /// controls keep their normal dispatch.
    #[tokio::test]
    async fn directional_mode_leaves_other_buttons_alone() {
        let (mut h, mut rx, tracker) = directional_handler(true);

        h.handle_button_event(&diverted_button_report(button_cid::BACK_BUTTON))
            .await;
        assert!(!tracker.is_active());
        h.handle_button_event(&diverted_button_report(0)).await;

        assert_eq!(
            drain(&mut rx),
            vec![
                GestureEvent::ButtonActionEvent {
                    repeats: 1,
                    action: crate::config::ButtonAction::Copy,
                    pressed: true,
                    source: Some(button_cid::BACK_BUTTON),
                },
                GestureEvent::ButtonActionEvent {
                    repeats: 1,
                    action: crate::config::ButtonAction::Copy,
                    pressed: false,
                    source: None,
                },
            ]
        );
    }

    // Issue #102: a receiver "device connection" notification with the link
    // established must request a divert refresh...
    #[tokio::test]
    async fn receiver_link_up_requests_divert_refresh() {
        let mut h = test_handler();
        // [report, device idx, sub-id 0x41, protocol, device info (bit6 clear)]
        let report = [0x10, 0x01, 0x41, 0x04, 0x02, 0x00, 0x00];
        h.process_hidpp_report(&report).await;
        assert!(h.take_divert_refresh_needed());
        // take() consumes the flag
        assert!(!h.take_divert_refresh_needed());
    }

    // A link-down for the mouse's own slot publishes "away"; another slot's
    // does not touch the mouse state.
    #[tokio::test]
    async fn receiver_link_down_for_the_mouse_slot_reports_away() {
        use crate::link_state::{self, LinkState, Transport};
        let mut h = test_handler();
        h.set_mouse_device_index(Some(0x02));
        link_state::report(LinkState::Connected, Some(Transport::Bolt));
        h.process_hidpp_report(&[0x10, 0x01, 0x41, 0x04, 0x42, 0x00, 0x00]).await;
        assert_eq!(link_state::current().0, LinkState::Connected);
        h.process_hidpp_report(&[0x10, 0x02, 0x41, 0x04, 0x42, 0x00, 0x00]).await;
        assert_eq!(link_state::current().0, LinkState::Away);
        assert!(!h.take_divert_refresh_needed());
    }

    // ...while a link-DOWN notification (bit 6 set: mouse switched off) must not.
    #[tokio::test]
    async fn receiver_link_down_does_not_request_refresh() {
        let mut h = test_handler();
        let report = [0x10, 0x01, 0x41, 0x04, 0x42, 0x00, 0x00];
        h.process_hidpp_report(&report).await;
        assert!(!h.take_divert_refresh_needed());
    }

    // A LONG report whose feature index happens to be 0x41 is device feature
    // traffic, not a receiver notification, and must not trigger a refresh.
    #[tokio::test]
    async fn long_report_with_0x41_index_is_not_a_connection_notification() {
        let mut h = test_handler();
        let report = [0x11, 0x01, 0x41, 0x00, 0x02, 0x00, 0x00];
        h.process_hidpp_report(&report).await;
        assert!(!h.take_divert_refresh_needed());
    }

    // Issue #102: the Wireless Device Status (0x1D4B) broadcast the mouse
    // sends after power-on / radio sleep must request a divert refresh.
    #[tokio::test]
    async fn wireless_status_broadcast_requests_divert_refresh() {
        let mut h = test_handler();
        h.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
            wireless_status: Some(0x0c),
            ..Default::default()
        });
        // statusBroadcast: sw_id nibble 0, status=1, request=1
        let report = [0x11, 0x01, 0x0c, 0x00, 0x01, 0x01, 0x00];
        h.process_hidpp_report(&report).await;
        assert!(h.take_divert_refresh_needed());
    }

    // A keyboard on the same receiver (slot 1) sends a report on a feature
    // index the mouse (slot 2) uses too: it must not be decoded as the mouse's.
    #[tokio::test]
    async fn other_slots_reports_are_not_decoded_as_the_mouse() {
        let mut h = test_handler();
        h.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
            wireless_status: Some(0x0c),
            ..Default::default()
        });
        h.set_mouse_device_index(Some(0x02));
        h.process_hidpp_report(&[0x11, 0x01, 0x0c, 0x00, 0x01, 0x01, 0x00]).await;
        assert!(!h.take_divert_refresh_needed(), "the keyboard's report is ignored");
        h.process_hidpp_report(&[0x11, 0x02, 0x0c, 0x00, 0x01, 0x01, 0x00]).await;
        assert!(h.take_divert_refresh_needed(), "the mouse's own report still counts");
        // A direct link (Bluetooth, cable) reports index 0xFF: nothing is gated.
        let mut direct = test_handler();
        direct.set_notification_indices(crate::hidpp::notifications::NotificationIndices {
            wireless_status: Some(0x0c),
            ..Default::default()
        });
        direct.set_mouse_device_index(Some(0xFF));
        direct.process_hidpp_report(&[0x11, 0xFF, 0x0c, 0x00, 0x01, 0x01, 0x00]).await;
        assert!(direct.take_divert_refresh_needed());
    }

    // Issue #15 spirit: a burst of connection notifications (flapping link)
    // must coalesce into one refresh, not a refresh storm.
    #[tokio::test]
    async fn refresh_triggers_are_debounced() {
        let mut h = test_handler();
        let report = [0x10, 0x01, 0x41, 0x04, 0x02, 0x00, 0x00];
        h.process_hidpp_report(&report).await;
        assert!(h.take_divert_refresh_needed());
        // Immediately after, within the debounce window: no second trigger.
        h.process_hidpp_report(&report).await;
        assert!(!h.take_divert_refresh_needed());
    }

    /// ThumbWheel (0x2150) event: rotation in bytes 4-5 (big endian),
    /// rotationStatus in byte 8 (1 start, 2 active, 3 stop).
    fn thumbwheel_report(delta: i16, status: u8) -> [u8; 20] {
        let mut report = [0u8; 20];
        report[0] = HIDPP_LONG;
        report[1] = 0x02;
        report[2] = 0x13;
        report[4..6].copy_from_slice(&delta.to_be_bytes());
        report[8] = status;
        report
    }

    fn thumbwheel_handler(
        mode: crate::config::ThumbwheelMode,
        speed: u8,
        threshold: u8,
    ) -> (HidrawHandler, mpsc::Receiver<GestureEvent>) {
        let config = crate::config::new_shared_config();
        {
            let mut config = config.write().unwrap();
            config.thumbwheel.mode = mode;
            config.thumbwheel.speed = speed;
            config.thumbwheel.threshold = threshold;
        }
        let (tx, rx) = mpsc::channel(16);
        let mut handler = HidrawHandler::new(tx);
        handler.set_shared_config(config);
        (handler, rx)
    }

    fn repeats_of(event: &GestureEvent) -> Option<(crate::config::ButtonAction, u8)> {
        match event {
            GestureEvent::ButtonActionEvent { action, repeats, pressed: true, source: None } => {
                Some((*action, *repeats))
            }
            _ => None,
        }
    }

    // Issue #204: one report sends at most one event, and that event never
    // carries more than 8 repeats however many steps the report completes.
    #[tokio::test]
    async fn thumbwheel_repetitions_are_batched_into_one_event() {
        use crate::config::{ButtonAction, ThumbwheelMode};
        let (mut handler, mut rx) = thumbwheel_handler(ThumbwheelMode::Volume, 8, 1);
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1, "one rotation must send one event");
        assert_eq!(repeats_of(&events[0]), Some((ButtonAction::VolumeUp, 8)));

        handler.handle_thumbwheel_event(&thumbwheel_report(7, 2)).await;
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1, "a fast report still sends one event");
        assert_eq!(repeats_of(&events[0]), Some((ButtonAction::VolumeUp, 8)), "capped at 8");
    }

    #[tokio::test]
    async fn thumbwheel_brush_below_threshold_sends_nothing() {
        let (mut handler, mut rx) = thumbwheel_handler(crate::config::ThumbwheelMode::Volume, 1, 4);
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 1)).await;
        assert!(drain(&mut rx).is_empty(), "a light brush is the dead zone");
    }

    #[tokio::test]
    async fn thumbwheel_fast_report_carries_its_remainder() {
        use crate::config::{ButtonAction, ThumbwheelMode};
        let (mut handler, mut rx) = thumbwheel_handler(ThumbwheelMode::Volume, 2, 4);
        handler.handle_thumbwheel_event(&thumbwheel_report(-7, 2)).await;
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(repeats_of(&events[0]), Some((ButtonAction::VolumeDown, 2)), "1 step x speed 2");
        // 3 counts carried over: one more completes the next step.
        handler.handle_thumbwheel_event(&thumbwheel_report(-1, 2)).await;
        assert_eq!(drain(&mut rx).len(), 1);
    }

    #[tokio::test]
    async fn thumbwheel_gesture_boundaries_drop_leftover_counts() {
        let (mut handler, mut rx) = thumbwheel_handler(crate::config::ThumbwheelMode::Volume, 1, 4);
        handler.handle_thumbwheel_event(&thumbwheel_report(3, 2)).await;
        // A stop report ends the gesture; the next start begins from zero.
        handler.handle_thumbwheel_event(&thumbwheel_report(0, 3)).await;
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        assert!(drain(&mut rx).is_empty(), "stop must reset the count");

        handler.handle_thumbwheel_event(&thumbwheel_report(2, 2)).await;
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 1)).await;
        assert!(drain(&mut rx).is_empty(), "start must reset the count");

        // A zero-delta report mid-rotation (status active) keeps the count.
        handler.handle_thumbwheel_event(&thumbwheel_report(2, 2)).await;
        handler.handle_thumbwheel_event(&thumbwheel_report(0, 2)).await;
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        assert_eq!(drain(&mut rx).len(), 1);
    }

    #[tokio::test]
    async fn thumbwheel_reconnect_drops_leftover_counts() {
        let (mut handler, mut rx) = thumbwheel_handler(crate::config::ThumbwheelMode::Volume, 1, 4);
        handler.handle_thumbwheel_event(&thumbwheel_report(3, 2)).await;
        handler.set_thumbwheel_feature_index(Some(0x13));
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        assert!(drain(&mut rx).is_empty());
    }

    // The per-app profile diverts the wheel for its own mode, so the handler
    // must resolve with that mode, not the global one.
    #[tokio::test]
    async fn thumbwheel_uses_the_active_profile_mode() {
        use crate::config::{ButtonAction, ThumbwheelMode};
        let (mut handler, mut rx) = thumbwheel_handler(ThumbwheelMode::Off, 1, 1);
        let active = crate::replay::new_shared_active_profile();
        let profiles: crate::profiles::SharedHardwareProfiles = Default::default();
        profiles.write().unwrap().insert(
            "firefox".into(),
            crate::profiles::HardwareProfile { thumbwheel: Some(ThumbwheelMode::Volume), ..Default::default() },
        );
        handler.set_profile_source(active.clone(), profiles);

        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        assert!(drain(&mut rx).is_empty(), "global Off, no profile in front");

        *active.write().unwrap() = Some("firefox".into());
        handler.handle_thumbwheel_event(&thumbwheel_report(1, 2)).await;
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(repeats_of(&events[0]), Some((ButtonAction::VolumeUp, 1)));
    }

    mod accumulator {
        use super::super::ThumbwheelAccumulator;
        use crate::config::ThumbwheelMode::{Volume, Zoom};
        use std::time::{Duration, Instant};

        fn ms(t0: Instant, n: u64) -> Instant {
            t0 + Duration::from_millis(n)
        }

        #[test]
        fn single_brush_is_below_threshold() {
            let mut acc = ThumbwheelAccumulator::default();
            assert_eq!(acc.feed(1, 4, Volume, Instant::now()), 0);
        }

        #[test]
        fn four_slow_counts_make_one_step() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            let steps: Vec<i32> = (0..4).map(|i| acc.feed(1, 4, Volume, ms(t0, i * 220))).collect();
            assert_eq!(steps, [0, 0, 0, 1]);
        }

        #[test]
        fn fast_report_keeps_its_remainder() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            assert_eq!(acc.feed(7, 4, Volume, t0), 1);
            assert_eq!(acc.counts, 3);
            assert_eq!(acc.feed(1, 4, Volume, ms(t0, 11)), 1);
            assert_eq!(acc.counts, 0);
            assert_eq!(acc.feed(-7, 4, Volume, ms(t0, 22)), -1);
            assert_eq!(acc.counts, -3);
        }

        #[test]
        fn reversal_resets() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            assert_eq!(acc.feed(3, 4, Volume, t0), 0);
            assert_eq!(acc.feed(-1, 4, Volume, ms(t0, 11)), 0);
            assert_eq!(acc.counts, -1, "the +3 must not cancel against the reversal");
            assert_eq!(acc.feed(-3, 4, Volume, ms(t0, 22)), -1);
        }

        #[test]
        fn idle_gap_resets() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            assert_eq!(acc.feed(3, 4, Volume, t0), 0);
            assert_eq!(acc.feed(1, 4, Volume, ms(t0, 1001)), 0);
            assert_eq!(acc.counts, 1);
            assert_eq!(acc.feed(3, 4, Volume, ms(t0, 2001)), 1, "exactly the limit still continues");
        }

        #[test]
        fn mode_change_resets() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            assert_eq!(acc.feed(3, 4, Volume, t0), 0);
            assert_eq!(acc.feed(1, 4, Zoom, ms(t0, 11)), 0);
            assert_eq!(acc.counts, 1);
        }

        #[test]
        fn threshold_one_is_one_step_per_count() {
            let mut acc = ThumbwheelAccumulator::default();
            let t0 = Instant::now();
            assert_eq!(acc.feed(1, 1, Volume, t0), 1);
            assert_eq!(acc.feed(7, 1, Volume, ms(t0, 11)), 7);
            assert_eq!(acc.feed(-2, 1, Volume, ms(t0, 22)), -2);
            assert_eq!(acc.counts, 0);
        }
    }

    mod node_identity {
        use super::super::HidrawHandler;
        use std::path::{Path, PathBuf};

        const BOLT: &str = "0003:0000046D:0000C548";

        /// A hidraw class directory with one entry per `(node, phys, uniq)`,
        /// all of them Bolt receivers.
        fn class_dir(nodes: &[(&str, &str, &str)]) -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            for (node, phys, uniq) in nodes {
                add_node(dir.path(), node, BOLT, phys, uniq);
            }
            dir
        }

        fn add_node(class_dir: &Path, node: &str, hid_id: &str, phys: &str, uniq: &str) {
            let device = class_dir.join(node).join("device");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(
                device.join("uevent"),
                format!("DRIVER=hid-generic\nHID_ID={hid_id}\nHID_NAME=Some device\nHID_PHYS={phys}\nHID_UNIQ={uniq}\n"),
            )
            .unwrap();
        }

        const KEYBOARD_RECEIVER: &str = "usb-0000:00:14.0-9.2/input2";
        const MOUSE_RECEIVER: &str = "usb-0000:00:14.0-4/input2";

        #[test]
        fn a_replugged_receiver_is_found_under_its_new_node_number() {
            // Before the replug the mouse's receiver was hidraw9.
            let before = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, ""), ("hidraw9", MOUSE_RECEIVER, "")]);
            let identity = HidrawHandler::node_identity_in(before.path(), Path::new("/dev/hidraw9"))
                .expect("a receiver node has an identity");
            // After it the same port and interface are hidraw8; the keyboard's
            // receiver still sorts first.
            let after = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, ""), ("hidraw8", MOUSE_RECEIVER, "")]);
            assert_eq!(
                HidrawHandler::find_by_identity_in(after.path(), &identity),
                Some(PathBuf::from("/dev/hidraw8"))
            );
        }

        #[test]
        fn a_receiver_that_is_away_is_not_found() {
            let before = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, ""), ("hidraw9", MOUSE_RECEIVER, "")]);
            let identity = HidrawHandler::node_identity_in(before.path(), Path::new("/dev/hidraw9")).unwrap();
            let away = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, "")]);
            assert_eq!(HidrawHandler::find_by_identity_in(away.path(), &identity), None);
        }

        #[test]
        fn another_interface_of_the_same_receiver_is_not_taken() {
            let before = class_dir(&[("hidraw9", MOUSE_RECEIVER, "")]);
            let identity = HidrawHandler::node_identity_in(before.path(), Path::new("/dev/hidraw9")).unwrap();
            let after = class_dir(&[("hidraw6", "usb-0000:00:14.0-4/input0", ""), ("hidraw7", "usb-0000:00:14.0-4/input1", "")]);
            assert_eq!(HidrawHandler::find_by_identity_in(after.path(), &identity), None);
        }

        #[test]
        fn bluetooth_devices_on_one_adapter_are_told_apart_by_their_address() {
            // Over Bluetooth the physical path is the adapter's address.
            let adapter = "aa:bb:cc:dd:ee:ff";
            let dir = class_dir(&[("hidraw4", adapter, "11:11:11:11:11:11"), ("hidraw5", adapter, "22:22:22:22:22:22")]);
            let mouse = HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw5")).unwrap();
            assert_eq!(HidrawHandler::find_by_identity_in(dir.path(), &mouse), Some(PathBuf::from("/dev/hidraw5")));
        }

        /// Issue #230: the input scan has to end up on the receiver this side
        /// reached the mouse on. Its nodes are other interfaces of that
        /// receiver, so only the port (and over Bluetooth the two addresses)
        /// can be compared.
        #[test]
        fn the_receiver_of_a_node_is_what_the_input_scan_compares() {
            let dir = class_dir(&[("hidraw9", MOUSE_RECEIVER, "")]);
            let identity = HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw9")).unwrap();
            let port = MOUSE_RECEIVER.rsplit_once('/').unwrap().0;
            assert_eq!(
                HidrawHandler::receiver_of(&identity),
                crate::evdev::receiver_key(&format!("{port}/input1"), "")
            );
            assert_ne!(
                HidrawHandler::receiver_of(&identity),
                crate::evdev::receiver_key(KEYBOARD_RECEIVER, "")
            );

            let (adapter, mouse) = ("a0:b1:c2:d3:e4:f5", "d0:11:22:33:44:55");
            let bluetooth = tempfile::tempdir().unwrap();
            add_node(bluetooth.path(), "hidraw3", "0005:0000046D:0000B042", adapter, mouse);
            let identity =
                HidrawHandler::node_identity_in(bluetooth.path(), Path::new("/dev/hidraw3")).unwrap();
            assert_eq!(HidrawHandler::receiver_of(&identity), crate::evdev::receiver_key(adapter, mouse));
        }

        /// A Unifying receiver bound by hid-logitech-dj: HID++ is reached on
        /// the receiver's own input2 node (C52B, no uniq), the input node is
        /// the DJ child, phys "<receiver phys>:<index>", uniq the serial.
        #[test]
        fn a_unifying_dj_child_is_on_the_receiver_its_hidpp_node_is_on() {
            let dir = tempfile::tempdir().unwrap();
            add_node(dir.path(), "hidraw2", "0003:0000046D:0000C52B", MOUSE_RECEIVER, "");
            let identity = HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw2")).unwrap();
            assert_eq!(
                HidrawHandler::receiver_of(&identity),
                crate::evdev::receiver_key(&format!("{MOUSE_RECEIVER}:1"), "1a-2b-3c-4d")
            );
        }

        #[test]
        fn another_device_in_the_receivers_port_is_not_taken() {
            let before = class_dir(&[("hidraw9", MOUSE_RECEIVER, "")]);
            let identity = HidrawHandler::node_identity_in(before.path(), Path::new("/dev/hidraw9")).unwrap();
            // The receiver is gone for good and a keyboard of another maker
            // sits in its port, with an interface 2 of its own.
            let after = tempfile::tempdir().unwrap();
            add_node(after.path(), "hidraw9", "0003:00003434:00000353", MOUSE_RECEIVER, "");
            assert_eq!(HidrawHandler::find_by_identity_in(after.path(), &identity), None);
        }

        #[test]
        fn the_listener_follows_the_mouse_through_a_replug_of_its_receiver() {
            let keyboards = PathBuf::from("/dev/hidraw3");
            let mut mouse_node = None;

            // Connected: the manager's node is taken and remembered.
            let dir = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, ""), ("hidraw9", MOUSE_RECEIVER, "")]);
            let held = PathBuf::from("/dev/hidraw9");
            assert_eq!(
                HidrawHandler::listener_node_in(dir.path(), Some(held.clone()), &mut mouse_node, None),
                Some(held.clone())
            );
            assert!(mouse_node.is_some());

            // The mouse's receiver is away: nothing to go back to, the
            // listener keeps what it had (here its fallback, the keyboard's).
            let away = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, "")]);
            assert_eq!(
                HidrawHandler::listener_node_in(away.path(), None, &mut mouse_node, Some(keyboards.clone())),
                Some(keyboards.clone())
            );

            // It is back under another number and the mouse has not linked
            // yet: the listener goes to it, not to the keyboard's again.
            let back = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, ""), ("hidraw8", MOUSE_RECEIVER, "")]);
            assert_eq!(
                HidrawHandler::listener_node_in(back.path(), None, &mut mouse_node, Some(keyboards)),
                Some(PathBuf::from("/dev/hidraw8"))
            );
        }

        #[test]
        fn a_manager_node_sysfs_cannot_describe_keeps_what_was_remembered() {
            let dir = class_dir(&[("hidraw9", MOUSE_RECEIVER, "")]);
            let mut mouse_node = HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw9"));
            let remembered = mouse_node.clone();
            let unknown = PathBuf::from("/dev/hidraw42");
            assert_eq!(
                HidrawHandler::listener_node_in(dir.path(), Some(unknown.clone()), &mut mouse_node, None),
                Some(unknown)
            );
            assert_eq!(mouse_node, remembered);
        }

        #[test]
        fn nothing_known_means_auto_detect() {
            let dir = class_dir(&[("hidraw3", KEYBOARD_RECEIVER, "")]);
            assert_eq!(HidrawHandler::listener_node_in(dir.path(), None, &mut None, None), None);
        }

        #[test]
        fn a_node_sysfs_cannot_describe_has_no_identity() {
            let dir = class_dir(&[("hidraw3", "", "")]);
            assert_eq!(HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw3")), None);
            assert_eq!(HidrawHandler::node_identity_in(dir.path(), Path::new("/dev/hidraw7")), None);
        }
    }
}
