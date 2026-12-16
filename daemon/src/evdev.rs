//! evdev input handling for MX Master 4 gesture button detection
//!
//! Listens to Linux input events via evdev subsystem without requiring root
//! privileges (uses udev rules for device access).
//!
//! ## Device Detection
//! Scans `/dev/input/event*` for Logitech devices (vendor ID 0x046D)
//! and identifies the MX Master 4 by product ID. If no MX device is found,
//! falls back to detecting any mouse with EV_REL + REL_X + REL_Y capabilities
//! (generic mouse mode).
//!
//! ## Event Handling
//! Listens for EV_KEY events on the gesture button and emits
//! `GestureEvent::Pressed` and `GestureEvent::Released` accordingly.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, watch, Notify};

/// Name of the uinput virtual device created for button suppression.
///
/// The hotplug watcher in `main.rs` matches this name via sysfs to tell the
/// vdev's own Create/Remove churn apart from a real device change - creating
/// or dropping it fires genuine inotify events on /dev/input that would
/// otherwise cancel the very session that created it (issues #121/#125).
pub const VIRTUAL_DEVICE_NAME: &str = "JuhRadial Virtual Mouse";

/// MX Master 4 vendor ID (Logitech)
pub const LOGITECH_VENDOR_ID: u16 = 0x046D;

/// Known MX Master 4 product IDs (varies by connection type)
pub const MX_MASTER_4_PRODUCT_IDS: &[u16] = &[
    0xB034, // USB receiver
    0xB035, // Bluetooth
    0xB042, // Bluetooth (variant reported by some MX Master 4 units)
    0x4082, // Bolt receiver (variant)
    0xC548, // Unifying receiver (fallback)
];

/// Gesture button key code (MX Master 4 haptic thumb button)
pub const GESTURE_BUTTON_CODES: &[u16] = &[
    0x116, // BTN_BACK - this is the haptic/gesture button on MX Master 4
];

/// Default trigger button for generic mice (BTN_SIDE = 0x113, button 8 - common thumb button)
pub const GENERIC_TRIGGER_BUTTON: u16 = 0x113;

/// Primary mouse buttons that should never be treated as macro triggers
/// (BTN_LEFT, BTN_RIGHT, BTN_MIDDLE)
const PRIMARY_BUTTONS: &[u16] = &[0x110, 0x111, 0x112];

/// Where the kernel describes every input device without it being opened.
#[cfg(target_os = "linux")]
const SYSFS_INPUT: &str = "/sys/class/input";

/// One sysfs attribute of an event node's device, e.g. `capabilities/rel`.
/// `None` when it cannot be read (a sandbox that hides part of /sys).
#[cfg(target_os = "linux")]
fn input_attr(sysfs_input: &std::path::Path, event: &str, attr: &str) -> Option<String> {
    std::fs::read_to_string(sysfs_input.join(event).join("device").join(attr))
        .ok()
        .map(|value| value.trim().to_string())
}

/// The device's USB or Bluetooth vendor id, from sysfs.
#[cfg(target_os = "linux")]
fn input_vendor(sysfs_input: &std::path::Path, event: &str) -> Option<u16> {
    u16::from_str_radix(&input_attr(sysfs_input, event, "id/vendor")?, 16).ok()
}

/// Whether `event` (e.g. "event7") can be the mouse `scan_generic_mouse`
/// looks for, going by sysfs alone. Opening a node only to rule it out is
/// what made the scan slow: every close of an evdev node waits for an RCU
/// grace period in the kernel, about 16 ms each (issue #210). Only a clear
/// "no" from sysfs skips a node; one it cannot describe stays a candidate.
#[cfg(target_os = "linux")]
fn may_be_generic_mouse(sysfs_input: &std::path::Path, event: &str) -> bool {
    // Virtual devices (ydotool, our own uinput mouse) have no physical path.
    if input_attr(sysfs_input, event, "phys").is_some_and(|phys| phys.is_empty()) {
        return false;
    }
    // REL_X and REL_Y are bits 0 and 1 of the lowest mask word, the last one.
    let low_rel_word = input_attr(sysfs_input, event, "capabilities/rel")
        .and_then(|rel| u64::from_str_radix(rel.split_whitespace().last()?, 16).ok());
    if low_rel_word.is_some_and(|word| word & 0b11 != 0b11) {
        return false;
    }
    // Logitech devices belong to find_device().
    input_vendor(sysfs_input, event) != Some(LOGITECH_VENDOR_ID)
}

/// Whether `event` can be a Logitech device, going by sysfs alone. A node
/// sysfs cannot describe stays a candidate.
#[cfg(target_os = "linux")]
fn may_be_logitech(sysfs_input: &std::path::Path, event: &str) -> bool {
    input_vendor(sysfs_input, event).is_none_or(|vendor| vendor == LOGITECH_VENDOR_ID)
}

/// Which receiver, or which Bluetooth link, an input or hidraw node belongs
/// to: its `phys` up to the interface part, and its `uniq`. A Bolt receiver
/// is one USB device with several interfaces (`usb-0000:00:14.0-4/input1`
/// carries the mouse's buttons, `.../input2` its HID++ channel), so the port
/// is what its nodes share, and two receivers of the same vendor:product
/// differ in nothing else. Over Bluetooth `phys` is the adapter and `uniq`
/// the mouse's address. On USB the port alone counts: under hid-logitech-dj a
/// Unifying mouse is a child node of its receiver (`.../input2:1`) with its
/// serial as `uniq`, while HID++ answers on the receiver's node, which has
/// none. None for a node with no physical path (a virtual device).
pub fn receiver_key(phys: &str, uniq: &str) -> Option<String> {
    let (port, uniq) = phys.rsplit_once('/').map_or((phys, uniq), |(port, _interface)| (port, ""));
    (!port.is_empty()).then(|| format!("{port}|{uniq}"))
}

/// `candidates` with the nodes on `receiver` first, each group in the order
/// it came in. With no receiver known, or with none of its nodes present,
/// the order is the caller's: the first match by number, as before
/// (issue #230).
#[cfg(target_os = "linux")]
fn prefer_receiver(
    candidates: Vec<PathBuf>,
    sysfs_input: &std::path::Path,
    receiver: Option<&str>,
) -> Vec<PathBuf> {
    let Some(receiver) = receiver else {
        return candidates;
    };
    let on_receiver = |path: &PathBuf| {
        path.file_name().and_then(|name| name.to_str()).is_some_and(|event| {
            let attr = |name| input_attr(sysfs_input, event, name).unwrap_or_default();
            receiver_key(&attr("phys"), &attr("uniq")).as_deref() == Some(receiver)
        })
    };
    let (mut ordered, rest): (Vec<_>, Vec<_>) = candidates.into_iter().partition(on_receiver);
    ordered.extend(rest);
    ordered
}

/// Whether a session on `held` should make way for `pick`, the node a fresh
/// scan takes, when the mouse answers HID++ on `mouse_receiver`: only when
/// `held` is on another receiver and `pick` is on the mouse's. A scan that
/// comes back with a node off the mouse's receiver (its receiver is away, so
/// the scan fell back to the first by number) changes nothing.
#[cfg(target_os = "linux")]
fn should_leave(held: &DeviceInfo, pick: &DeviceInfo, mouse_receiver: &str) -> bool {
    held.receiver.as_deref() != Some(mouse_receiver) && pick.receiver.as_deref() == Some(mouse_receiver)
}

/// One session's view of the receiver the mouse answers HID++ on, as the
/// hidraw loop publishes it (issue #230). The generic mouse follows none.
#[cfg(target_os = "linux")]
struct MouseReceiver {
    published: Option<watch::Receiver<Option<String>>>,
    /// Set while the mouse is on another receiver whose node is present and
    /// only a key held on the node of this session keeps it here: when to
    /// ask again.
    retry_at: Option<tokio::time::Instant>,
    /// Looks left after the last event, see `LEAVE_LOOKS`.
    looks_left: u8,
}

#[cfg(target_os = "linux")]
impl MouseReceiver {
    fn new(published: Option<watch::Receiver<Option<String>>>) -> Self {
        Self { published, retry_at: None, looks_left: 0 }
    }

    /// An input hotplug, a newly said receiver or a session that starts off
    /// the mouse's receiver: the looks that may follow start over.
    fn refill(&mut self) {
        self.looks_left = LEAVE_LOOKS;
    }

    /// One more look in `LEAVE_RETRY`, while any are left.
    fn look_again(&mut self) {
        if self.looks_left > 0 {
            self.looks_left -= 1;
            self.retry_at = Some(tokio::time::Instant::now() + LEAVE_RETRY);
        }
    }

    /// The receiver as published now. What `changed` reports afterwards is a
    /// change that came later.
    fn current(&mut self) -> Option<String> {
        self.published.as_mut().and_then(|published| published.borrow_and_update().clone())
    }

    /// Resolves when another receiver is published; never without a
    /// subscription, or once the publishing side is gone.
    async fn changed(&mut self) {
        let changed = match self.published.as_mut() {
            Some(published) => published.changed().await.is_ok(),
            None => false,
        };
        if !changed {
            std::future::pending::<()>().await;
        }
    }

    /// Whether the session on `held` should end so that the next scan takes
    /// the input node of the mouse's receiver.
    ///
    /// Only when that node is there, and only with no key down on the held
    /// one: dropping a grab under a held button leaves it down for the whole
    /// seat (issue #150). A key that is down sets `retry_at`, and the caller
    /// asks again then. In every other case the session stays: no receiver
    /// known, the held node already on it, or its node away (a scan then
    /// falls back to the first by number, which is no reason to move).
    ///
    /// Two things say a key is down. `unsettled` (see `session_unsettled`):
    /// the virtual mouse or a macro still has a key pressed as far as this
    /// session has told them. And the kernel, through `kernel_held`. The
    /// kernel alone is not enough: it reports a key as up while the release
    /// still waits in the session's queue. Its answer (EVIOCGKEY) also
    /// removes the unread key events of the handle it is asked on, so the
    /// question goes to a handle of its own (`key_probe`), and to the
    /// blocking pool, because closing an input node is slow.
    async fn calls_away(
        &mut self,
        held: &DeviceInfo,
        unsettled: bool,
        kernel_held: impl FnOnce() -> std::io::Result<bool> + Send + 'static,
    ) -> bool {
        self.retry_at = None;
        let Some(receiver) = self.current() else {
            return false;
        };
        if held.receiver.as_deref() == Some(receiver.as_str()) {
            return false;
        }
        if unsettled {
            self.retry_at = Some(tokio::time::Instant::now() + LEAVE_RETRY);
            return false;
        }
        let pick = EvdevHandler::find_with(false, Some(receiver.clone())).await.ok();
        let Some(pick) = pick.filter(|pick| should_leave(held, pick, &receiver)) else {
            // Its node is away, or there and not open to this user yet.
            self.look_again();
            return false;
        };
        let kernel_held =
            tokio::task::spawn_blocking(kernel_held).await.unwrap_or_else(|e| Err(std::io::Error::other(e)));
        match kernel_held {
            Ok(false) => {
                tracing::info!(
                    from = %held.path.display(),
                    to = %pick.path.display(),
                    "The mouse answers on another receiver: moving to its input node"
                );
                true
            }
            Ok(true) => {
                self.retry_at = Some(tokio::time::Instant::now() + LEAVE_RETRY);
                false
            }
            Err(_) => false,
        }
    }
}

/// The keys a session has read a press for and no release yet: what the
/// virtual mouse and the macro engine were last told about them.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct KeysReadDown(HashSet<u16>);

#[cfg(target_os = "linux")]
impl KeysReadDown {
    /// A key event as read: 1 is a press, 0 a release. Autorepeat changes
    /// nothing.
    fn note(&mut self, code: u16, value: i32) {
        match value {
            1 => {
                self.0.insert(code);
            }
            0 => {
                self.0.remove(&code);
            }
            _ => {}
        }
    }

    fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

/// Whether a session still owes the virtual mouse or a macro a release: it
/// has read a press without its release, or it has read events of a frame
/// that has not ended. A release goes to the virtual mouse with the rest of
/// its frame, so until then the button is still down there.
#[cfg(target_os = "linux")]
fn session_unsettled(keys: &KeysReadDown, frame: &[evdev::InputEvent]) -> bool {
    keys.any() || !frame.is_empty()
}

/// Run a device scan on the blocking pool and hand back its result. A scan
/// opens and closes input nodes; on a runtime worker those waits hold up
/// everything else that worker drives, the forwarding of the grabbed mouse
/// included (issue #210).
async fn scan_off_runtime<T, F>(scan: F) -> Result<T, EvdevError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, EvdevError> + Send + 'static,
{
    match tokio::task::spawn_blocking(scan).await {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "Input device scan task failed");
            Err(EvdevError::DeviceNotFound)
        }
    }
}

/// The `/dev/input/eventN` nodes a scan has to open, lowest number first,
/// without the ones `may_match` rules out from sysfs. Numeric order matters:
/// physical mice sit below virtual devices. Which of two Bolt receivers has
/// the lower numbers is chance and changes with every replug: the MX scan
/// settles that with `prefer_receiver`.
#[cfg(target_os = "linux")]
fn scan_candidates(
    dev_input: &std::path::Path,
    sysfs_input: &std::path::Path,
    may_match: fn(&std::path::Path, &str) -> bool,
) -> std::io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = std::fs::read_dir(dev_input)?.flatten().collect();
    entries.sort_by_key(|e| {
        e.file_name()
            .to_str()
            .and_then(|n| n.strip_prefix("event").and_then(|num| num.parse::<u32>().ok()))
            .unwrap_or(u32::MAX)
    });
    Ok(entries
        .into_iter()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("event") && may_match(sysfs_input, name))
        })
        .map(|e| e.path())
        .collect())
}

/// Event types for gesture button
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureEvent {
    /// Gesture button pressed, includes cursor position
    Pressed { x: i32, y: i32 },
    /// Gesture button released, includes hold duration
    Released { duration_ms: u64 },
    /// Directional gesture finished: the press owner classifies nothing, it
    /// hands the accumulated cursor delta to the event processor. Never
    /// paired with `Pressed`/`Released`, so the overlay is not involved.
    GestureReleased { dx: i32, dy: i32, duration_ms: u64 },
    /// Cursor moved while button is held (for hover detection on Wayland)
    CursorMoved { x: i32, y: i32 },
    /// A non-gesture button was pressed/released (for macro trigger detection)
    MacroTriggered { key_code: u16, pressed: bool },
    /// A config-driven button action (non-radial-menu) was triggered
    ButtonActionEvent {
        /// One for physical buttons; diverted thumb-wheel speed is batched.
        repeats: u8,
        action: crate::config::ButtonAction,
        pressed: bool,
        /// CID of the button that fired (resolves `custom` actions via
        /// Config::slot_for_cid); None for synthetic presses.
        source: Option<u16>,
    },
    /// A diverted button went down (Settings lights its pin).
    ButtonSeen { cid: u16 },
    /// Horizontal scroll from the diverted thumb wheel (sign = direction).
    ThumbwheelScroll { clicks: i32 },
    /// A device-originated HID++ notification (live hardware state change).
    Hardware(crate::hidpp::notifications::HardwareNotification),
}

/// Information about a detected input device
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// Path to the event device (e.g., /dev/input/event5)
    pub path: PathBuf,
    /// Device name as reported by the kernel
    pub name: String,
    /// Vendor ID
    pub vendor_id: u16,
    /// Product ID
    pub product_id: u16,
    /// Whether this appears to be an MX Master 4
    pub is_mx_master_4: bool,
    /// Whether this is a generic (non-Logitech) mouse detected as fallback
    pub is_generic_mouse: bool,
    /// The receiver or Bluetooth link the node is on (see `receiver_key`)
    pub receiver: Option<String>,
}

/// evdev handler for MX Master 4 and generic mice
pub struct EvdevHandler {
    /// Channel to send gesture events
    event_tx: mpsc::Sender<GestureEvent>,
    /// Currently connected device path
    device_path: Option<PathBuf>,
    /// Time when gesture button was pressed
    press_time: Option<Instant>,
    /// Whether we're currently polling for device connection
    polling: bool,
    /// Current cursor X position (tracked while button held)
    cursor_x: i32,
    /// Current cursor Y position (tracked while button held)
    cursor_y: i32,
    /// Whether menu is currently active (button held)
    menu_active: bool,
    /// Whether the current physical input frame contains cursor movement
    pending_cursor_update: bool,
    /// Cursor movement buffered for the current physical input frame
    pending_cursor_dx: i32,
    pending_cursor_dy: i32,
    /// Trigger button code (GESTURE_BUTTON_CODES for MX, GENERIC_TRIGGER_BUTTON for generic)
    trigger_button: u16,
    /// Whether we are running in generic mouse mode
    generic_mode: bool,
    /// Last time we checked config file for trigger button changes
    last_config_check: Instant,
    /// Key codes to suppress from reaching the OS (macro-bound buttons).
    /// When non-empty, the device is grabbed (EVIOCGRAB) and events are
    /// forwarded through a virtual device, except for suppressed keys.
    suppressed_keys: HashSet<u16>,
    /// Macro bindings made after startup (ReloadMacroTriggers): suppressed
    /// too while the device is grabbed.
    live_suppressed: Option<crate::macros::SharedTriggerMap>,
    /// Shared configuration for button action lookup
    shared_config: Option<crate::config::SharedConfig>,
    /// The action triggered on button press (for release handling)
    active_button_action: Option<crate::config::ButtonAction>,
    /// Live KWin availability (D-Bus name ownership), used to pick the cursor
    /// backend on KDE instead of the XDG_CURRENT_DESKTOP env var (issue #32).
    kwin_available: Option<crate::compositor::KWinAvailability>,
    /// Native KWin scripting client backed by the daemon's session connection.
    kwin_scripting: Option<crate::compositor::KWinScripting>,
    /// Gaming mode, to hand a game's ring job to the main loop (see
    /// gaming::ring_job_active).
    gaming_mode: Option<crate::gaming::SharedGamingMode>,
    /// Cursor-delta tracker for directional gestures. Fed from this loop's
    /// REL events; started and finished by the HID++ handler that owns the
    /// diverted gesture button. The evdev button path is not involved: on
    /// this path BTN_BACK is the ring button (`buttons.thumb`), not the
    /// gesture button.
    gesture_tracker: Option<crate::gesture::SharedGestureTracker>,
    /// `/dev/input` hotplug notifications. The event loop keeps its grab and
    /// virtual mouse through a hotplug of some other device and only ends the
    /// session when the kernel no longer backs the device it holds (issue #150).
    hotplug: Option<Arc<Notify>>,
    /// The receiver the mouse answers HID++ on, published by the hidraw
    /// loop (issue #230). None for the generic mouse.
    mouse_receiver: Option<watch::Receiver<Option<String>>>,
    /// A CursorMoved was dropped since the last delivered one, so the release
    /// re-sends the final position first.
    cursor_update_dropped: bool,
    /// JUHRADIAL_NO_GRAB: skip the exclusive grab and the virtual mouse.
    grab_disabled: bool,
}

/// Delay between the kernel stamping a frame and the grabbed loop forwarding
/// it, past which the pointer visibly stalls (issue #210).
const STALL_LAG: Duration = Duration::from_millis(100);
/// Time one uinput write may take before it counts as a stall.
const STALL_EMIT: Duration = Duration::from_millis(50);
/// At most one stall warning per interval, so a long freeze logs one line.
const STALL_WARN_INTERVAL: Duration = Duration::from_secs(1);

/// Rate-limited stall warnings for the grabbed forwarding loop (issue #210).
#[derive(Default)]
struct StallDetector {
    last_warning: Option<SystemTime>,
}

impl StallDetector {
    /// Whether a frame forwarded `lag` after the kernel stamped it, with a
    /// uinput write of `emit`, should log a warning at `now`.
    fn should_warn(&mut self, lag: Duration, emit: Duration, now: SystemTime) -> bool {
        if lag <= STALL_LAG && emit <= STALL_EMIT {
            return false;
        }
        // A wall clock stepped back reads as "long ago" rather than muting
        // warnings until it catches up.
        let warned_recently = self.last_warning.is_some_and(|last| {
            now.duration_since(last)
                .is_ok_and(|since| since < STALL_WARN_INTERVAL)
        });
        if warned_recently {
            return false;
        }
        self.last_warning = Some(now);
        true
    }
}

/// Whether the kernel still backs the device behind an open handle.
///
/// evdev answers every ioctl with `ENODEV` once the device is disconnected
/// (or the handle revoked), so a plain state query on the held fd tells a live
/// device from a lingering node without opening, closing or grabbing anything.
/// The switch state is asked, not the key state: a state query also removes
/// the unread events of its type from the queue of the handle it is asked on,
/// and a key release dropped that way leaves the key down on the virtual
/// device. A mouse or a keyboard has no switch events to lose.
/// Only `ENODEV` counts as gone: any other error says nothing about the node,
/// and dropping a grab on it would reopen the very gap this guards against,
/// while a device that really is gone also fails the next read. Used on
/// hotplug notifications to choose between keeping a grab and re-scanning
/// (issue #150).
#[cfg(target_os = "linux")]
pub fn device_is_alive(device: &evdev::Device) -> bool {
    match device.get_switch_state() {
        Ok(_) => true,
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => false,
        Err(e) => {
            tracing::warn!("Liveness probe failed without ENODEV, keeping the device: {}", e);
            true
        }
    }
}

/// How often a grab that waits for a held key re-reads the key state.
#[cfg(target_os = "linux")]
const GRAB_RELEASE_POLL: Duration = Duration::from_millis(20);

/// Longest a grab waits for held keys. Past it the device is left ungrabbed
/// and the caller goes on without the grab: grabbing a key that is still down
/// would split its release from its press, the stuck key this wait prevents.
#[cfg(target_os = "linux")]
const GRAB_RELEASE_MAX_WAIT: Duration = Duration::from_secs(30);

/// How long a session waits before it asks again whether it may move to the
/// mouse's receiver, after a held key kept it on the node it has.
#[cfg(target_os = "linux")]
const LEAVE_RETRY: Duration = Duration::from_millis(500);

/// How many more times a session that is off the mouse's receiver looks for
/// that receiver's node after an event, one `LEAVE_RETRY` apart. A node that
/// was just created is in /dev before udev lets this user open it, and the
/// scan passes over what it cannot open: seen on hardware as PermissionDenied
/// on the first node of a receiver that had just come back, with no later
/// event to look again on. Bounded, so a receiver that stays away costs a few
/// scans per hotplug and nothing in between (issue #225).
const LEAVE_LOOKS: u8 = 4;

/// Open `path` again and grab it once no key or button on it is held.
///
/// A key held across the grab has its press and release split between two
/// devices: the compositor reads the press from the real node, and the
/// release reaches only the virtual device, where libinput drops it (that
/// device never pressed the key). The key then stays down seat-wide, and
/// mutter ignores every later press and release of it, so a left button held
/// across the grab leaves every click dead until the real node delivers a
/// release. Issue #150 stopped hotplugs from re-grabbing; a daemon start, a
/// re-scan after the node went away and a keyboard remap change still grab a
/// live device.
///
/// `probe`, an open and ungrabbed handle on the same node, is polled until
/// nothing is held. A fresh handle is then opened and grabbed, so the events
/// `probe` buffered while waiting are never forwarded a second time. A key
/// that went down between the check and the grab drops that handle, and with
/// it the grab, and the wait starts over. The fresh handle must be the same
/// device as `probe`: a node number freed and reused in between is refused.
///
/// A key still held after [`GRAB_RELEASE_MAX_WAIT`] ends the wait with
/// `ErrorKind::TimedOut` and no grab.
#[cfg(target_os = "linux")]
pub async fn grab_when_released(
    path: &std::path::Path,
    probe: &evdev::Device,
) -> std::io::Result<evdev::Device> {
    grab_when_released_with(
        || any_key_held(probe),
        || {
            let mut device = evdev::Device::open(path)?;
            if !same_device(probe, &device) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "the input node now belongs to another device",
                ));
            }
            device.grab()?;
            Ok(device)
        },
        any_key_held,
        || tokio::time::sleep(GRAB_RELEASE_POLL),
        (GRAB_RELEASE_MAX_WAIT.as_millis() / GRAB_RELEASE_POLL.as_millis()) as u32,
    )
    .await
}

#[cfg(target_os = "linux")]
fn any_key_held(device: &evdev::Device) -> std::io::Result<bool> {
    Ok(device.get_key_state()?.iter().next().is_some())
}

/// The question whether a key is down on the node `stream` reads, to be asked
/// on a handle of its own: the kernel's answer removes the unread key events
/// of the handle it is asked on, and those of `stream` are still to be read.
/// A node number that was freed and reused in between is refused.
#[cfg(target_os = "linux")]
fn key_probe(
    path: &std::path::Path,
    stream: &evdev::Device,
) -> impl FnOnce() -> std::io::Result<bool> + Send + 'static {
    let path = path.to_path_buf();
    let identity = device_identity(stream);
    move || {
        let probe = evdev::Device::open(&path)?;
        if device_identity(&probe) != identity {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "the input node now belongs to another device",
            ));
        }
        any_key_held(&probe)
    }
}

#[cfg(target_os = "linux")]
fn device_identity(device: &evdev::Device) -> (evdev::InputId, Option<String>, Option<String>, Option<String>) {
    let owned = |text: Option<&str>| text.map(str::to_string);
    (device.input_id(), owned(device.physical_path()), owned(device.unique_name()), owned(device.name()))
}

#[cfg(target_os = "linux")]
fn same_device(a: &evdev::Device, b: &evdev::Device) -> bool {
    device_identity(a) == device_identity(b)
}

/// [`grab_when_released`] with the device access and the pause injected.
async fn grab_when_released_with<H, P>(
    probe_held: impl Fn() -> std::io::Result<bool>,
    mut open_grabbed: impl FnMut() -> std::io::Result<H>,
    held: impl Fn(&H) -> std::io::Result<bool>,
    mut pause: impl FnMut() -> P,
    max_pauses: u32,
) -> std::io::Result<H>
where
    P: std::future::Future<Output = ()>,
{
    let mut pauses = 0u32;
    loop {
        if pauses >= max_pauses {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "a key or button stayed held, the device is not grabbed while it is down",
            ));
        }
        if probe_held()? {
            if pauses == 0 {
                tracing::info!("A key is held: grabbing once it is released");
            }
            pauses += 1;
            pause().await;
            continue;
        }
        let handle = open_grabbed()?;
        if !held(&handle)? {
            if pauses > 0 {
                tracing::info!("Keys released, device grabbed");
            }
            return Ok(handle);
        }
        // A key went down around the grab: dropping the handle ends the
        // grab. If the compositor saw the press, it now gets the release from
        // the node as well; if the press came after the grab, the compositor
        // saw neither and ignores the release.
        drop(handle);
        pauses += 1;
        pause().await;
    }
}

/// The next hotplug notification, subscribed the moment this is called (tokio
/// delivers `notify_waiters` to a `Notified` from its creation, polled or
/// not); never resolves without a subscription (generic mouse mode has none).
#[cfg(target_os = "linux")]
fn wait_for_hotplug(hotplug: Option<&Notify>) -> impl std::future::Future<Output = ()> + '_ {
    let notified = hotplug.map(Notify::notified);
    async move {
        match notified {
            Some(notified) => notified.await,
            None => std::future::pending().await,
        }
    }
}

impl EvdevHandler {
    /// Create a new evdev handler
    pub fn new(event_tx: mpsc::Sender<GestureEvent>) -> Self {
        Self {
            event_tx,
            device_path: None,
            press_time: None,
            polling: false,
            cursor_x: 0,
            cursor_y: 0,
            menu_active: false,
            pending_cursor_update: false,
            pending_cursor_dx: 0,
            pending_cursor_dy: 0,
            trigger_button: GESTURE_BUTTON_CODES[0],
            generic_mode: false,
            last_config_check: Instant::now(),
            suppressed_keys: HashSet::new(),
            live_suppressed: None,
            shared_config: None,
            active_button_action: None,
            kwin_available: None,
            kwin_scripting: None,
            gaming_mode: None,
            gesture_tracker: None,
            hotplug: None,
            mouse_receiver: None,
            cursor_update_dropped: false,
            grab_disabled: false,
        }
    }

    /// Create a new evdev handler for generic mouse mode
    pub fn new_generic(event_tx: mpsc::Sender<GestureEvent>, trigger_button: Option<u16>) -> Self {
        Self {
            event_tx,
            device_path: None,
            press_time: None,
            polling: false,
            cursor_x: 0,
            cursor_y: 0,
            menu_active: false,
            pending_cursor_update: false,
            pending_cursor_dx: 0,
            pending_cursor_dy: 0,
            trigger_button: trigger_button.unwrap_or(GENERIC_TRIGGER_BUTTON),
            generic_mode: true,
            last_config_check: Instant::now(),
            suppressed_keys: HashSet::new(),
            live_suppressed: None,
            shared_config: None,
            active_button_action: None,
            kwin_available: None,
            kwin_scripting: None,
            gaming_mode: None,
            gesture_tracker: None,
            hotplug: None,
            mouse_receiver: None,
            cursor_update_dropped: false,
            grab_disabled: false,
        }
    }

    /// Set the shared configuration for button action lookup
    pub fn set_shared_config(&mut self, config: crate::config::SharedConfig) {
        self.shared_config = Some(config);
    }

    /// Share the directional-gesture tracker. This loop feeds it relative
    /// motion whenever the HID++ handler has started it for a press.
    pub fn set_gesture_tracker(&mut self, tracker: crate::gesture::SharedGestureTracker) {
        self.gesture_tracker = Some(tracker);
    }

    /// Subscribe the event loop to `/dev/input` hotplug notifications, so a
    /// device that is gone is noticed even when its node lingers.
    pub fn set_hotplug(&mut self, hotplug: Arc<Notify>) {
        self.hotplug = Some(hotplug);
    }

    /// Follow the receiver the mouse answers HID++ on (see `receiver_key`),
    /// so that with two Logitech receivers plugged in the input node of the
    /// mouse's own receiver is the one that is read and grabbed (issue #230).
    pub fn set_mouse_receiver(&mut self, receiver: watch::Receiver<Option<String>>) {
        self.mouse_receiver = Some(receiver);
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

    /// Set which key codes should be suppressed (eaten) from the OS.
    /// When non-empty, the evdev device will be grabbed exclusively and
    /// events forwarded via a virtual device, minus the suppressed keys.
    pub fn set_suppressed_keys(&mut self, keys: HashSet<u16>) {
        self.suppressed_keys = keys;
    }

    /// Troubleshooting (JUHRADIAL_NO_GRAB): never grab the device or create
    /// the virtual mouse, so suppressed buttons reach the desktop too.
    pub fn set_grab_disabled(&mut self, disabled: bool) {
        self.grab_disabled = disabled;
    }

    pub fn set_live_suppression(&mut self, map: crate::macros::SharedTriggerMap) {
        self.live_suppressed = Some(map);
    }

    fn is_suppressed(&self, code: u16) -> bool {
        self.suppressed_keys.contains(&code)
            || self
                .live_suppressed
                .as_ref()
                .and_then(|m| m.read().ok())
                .is_some_and(|m| m.get(code).is_some())
    }

    /// Update the trigger button (e.g. after config reload)
    pub fn set_trigger_button(&mut self, code: u16) {
        self.trigger_button = code;
    }

    /// Re-read trigger button from config file if it changed (throttled to every 2s)
    fn reload_trigger_from_config(&mut self) {
        if self.last_config_check.elapsed().as_secs() < 2 {
            return;
        }
        self.last_config_check = Instant::now();

        let home = match std::env::var("HOME") {
            Ok(h) => h,
            Err(_) => return,
        };
        let path = std::path::PathBuf::from(home).join(".config/juhradial/config.json");
        let data = match std::fs::read_to_string(&path) {
            Ok(d) => d,
            Err(_) => return,
        };
        let json: serde_json::Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => return,
        };
        if let Some(code) = json.get("generic_trigger_button").and_then(|v| v.as_u64()) {
            let new_trigger = code as u16;
            if new_trigger != self.trigger_button {
                tracing::info!(
                    old = format!("{:#x}", self.trigger_button),
                    new = format!("{:#x}", new_trigger),
                    "Generic trigger button updated from config"
                );
                self.trigger_button = new_trigger;
            }
        }
    }

    /// `find_any_mouse()` (generic) or `find_device()`, for async callers:
    /// the scan runs on the blocking pool.
    pub async fn find(generic: bool) -> Result<DeviceInfo, EvdevError> {
        Self::find_with(generic, None).await
    }

    /// The device a session of this handler would read now: as `find`, and
    /// for the MX mouse the node on the receiver it answers HID++ on, when
    /// that is known and present.
    pub async fn find_own(&self) -> Result<DeviceInfo, EvdevError> {
        let receiver = self.mouse_receiver.as_ref().and_then(|receiver| receiver.borrow().clone());
        Self::find_with(self.generic_mode, receiver).await
    }

    async fn find_with(generic: bool, receiver: Option<String>) -> Result<DeviceInfo, EvdevError> {
        scan_off_runtime(move || {
            if generic {
                Self::find_any_mouse()
            } else {
                Self::find_device_on(receiver.as_deref())
            }
        })
        .await
    }

    /// Scan /dev/input/ for MX Master 4 device
    ///
    /// Returns the first matching device found.
    pub fn find_device() -> Result<DeviceInfo, EvdevError> {
        Self::find_device_on(None)
    }

    /// As `find_device`, with the nodes of `receiver` looked at first.
    fn find_device_on(receiver: Option<&str>) -> Result<DeviceInfo, EvdevError> {
        // On non-Linux systems, return an error
        #[cfg(not(target_os = "linux"))]
        {
            tracing::warn!("evdev is only available on Linux");
            return Err(EvdevError::DeviceNotFound);
        }

        #[cfg(target_os = "linux")]
        {
            Self::scan_linux_devices(receiver)
        }
    }

    /// Scan all input devices on Linux
    #[cfg(target_os = "linux")]
    fn scan_linux_devices(receiver: Option<&str>) -> Result<DeviceInfo, EvdevError> {

        let input_dir = PathBuf::from("/dev/input");
        if !input_dir.exists() {
            tracing::error!("Input directory does not exist: {:?}", input_dir);
            return Err(EvdevError::DeviceNotFound);
        }

        let sysfs_input = std::path::Path::new(SYSFS_INPUT);
        let candidates = scan_candidates(&input_dir, sysfs_input, may_be_logitech)
            .map_err(EvdevError::IoError)?;
        for path in prefer_receiver(candidates, sysfs_input, receiver) {
            match Self::check_device(&path) {
                Ok(Some(info)) => {
                    tracing::info!(
                        path = %path.display(),
                        name = %info.name,
                        vendor = format!("0x{:04X}", info.vendor_id),
                        product = format!("0x{:04X}", info.product_id),
                        "Found device"
                    );

                    if info.is_mx_master_4 {
                        tracing::info!("MX Master 4 detected at {:?}", path);
                        return Ok(info);
                    }
                }
                Ok(None) => continue,
                Err(e) => {
                    tracing::debug!("Could not check device {:?}: {:?}", path, e);
                    continue;
                }
            }
        }

        // Polled while the mouse is away; the callers say so once.
        tracing::debug!("MX Master 4 not found. Waiting for connection...");
        Err(EvdevError::DeviceNotFound)
    }

    /// Scan /dev/input/ for ANY mouse device (generic fallback)
    ///
    /// Looks for devices with EV_REL + REL_X + REL_Y capabilities (i.e., a mouse).
    /// Returns the first matching device found.
    pub fn find_any_mouse() -> Result<DeviceInfo, EvdevError> {
        #[cfg(not(target_os = "linux"))]
        {
            tracing::warn!("Generic mouse detection is only available on Linux");
            return Err(EvdevError::DeviceNotFound);
        }

        #[cfg(target_os = "linux")]
        {
            Self::scan_generic_mouse()
        }
    }

    /// Scan all input devices for any mouse on Linux
    #[cfg(target_os = "linux")]
    fn scan_generic_mouse() -> Result<DeviceInfo, EvdevError> {
        use evdev::{Device, EventType, RelativeAxisCode};

        let input_dir = PathBuf::from("/dev/input");
        if !input_dir.exists() {
            tracing::error!("Input directory does not exist: {:?}", input_dir);
            return Err(EvdevError::DeviceNotFound);
        }

        let candidates = scan_candidates(&input_dir, std::path::Path::new(SYSFS_INPUT), may_be_generic_mouse)
            .map_err(EvdevError::IoError)?;
        for path in candidates {
            // Try to open the device
            let device = match Device::open(&path) {
                Ok(d) => d,
                Err(_) => continue,
            };

            // Skip virtual devices (ydotool, uinput, etc.) - they have no physical path
            let phys = device.physical_path().unwrap_or("");
            if phys.is_empty() {
                let dev_name = device.name().unwrap_or("?");
                tracing::debug!(
                    path = %path.display(),
                    name = %dev_name,
                    "Skipping virtual device (no physical path)"
                );
                continue;
            }

            // Check for mouse capabilities: EV_REL with REL_X and REL_Y
            let has_rel = device.supported_events().contains(EventType::RELATIVE);
            if !has_rel {
                continue;
            }

            let has_rel_axes = device
                .supported_relative_axes()
                .map(|axes| {
                    axes.contains(RelativeAxisCode::REL_X) && axes.contains(RelativeAxisCode::REL_Y)
                })
                .unwrap_or(false);

            if !has_rel_axes {
                continue;
            }

            // Must also have EV_KEY (buttons) to be a real mouse, not just a trackball sensor
            let has_keys = device.supported_events().contains(EventType::KEY);
            if !has_keys {
                continue;
            }

            let input_id = device.input_id();
            let vendor_id = input_id.vendor();
            let product_id = input_id.product();
            let name = device.name().unwrap_or("Unknown Mouse").to_string();

            // Skip Logitech devices - those should be handled by find_device()
            if vendor_id == LOGITECH_VENDOR_ID {
                continue;
            }

            tracing::info!(
                path = %path.display(),
                name = %name,
                vendor = format!("0x{:04X}", vendor_id),
                product = format!("0x{:04X}", product_id),
                phys = %phys,
                "Found generic mouse"
            );

            return Ok(DeviceInfo {
                path: path.clone(),
                name,
                vendor_id,
                product_id,
                is_mx_master_4: false,
                is_generic_mouse: true,
                receiver: receiver_key(phys, device.unique_name().unwrap_or("")),
            });
        }

        // Polled every minute while none is plugged in; the caller says so once.
        tracing::debug!("No generic mouse found");
        Err(EvdevError::DeviceNotFound)
    }

    /// Check if a device path is a Logitech MX Master 4 with gesture buttons
    #[cfg(target_os = "linux")]
    fn check_device(path: &PathBuf) -> Result<Option<DeviceInfo>, EvdevError> {
        use evdev::Device;

        let device = Device::open(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                EvdevError::PermissionDenied
            } else {
                EvdevError::IoError(e)
            }
        })?;

        let input_id = device.input_id();
        let vendor_id = input_id.vendor();
        let product_id = input_id.product();
        let name = device.name().unwrap_or("Unknown").to_string();

        // Check if this is a Logitech device
        if vendor_id != LOGITECH_VENDOR_ID {
            return Ok(None);
        }

        // Check if this device has the gesture button keys (BTN_SIDE or BTN_EXTRA)
        // This filters out touchpad devices that have same vendor/product ID
        // BTN_SIDE = 0x113 (275), BTN_EXTRA = 0x114 (276)
        let supported_keys = device.supported_keys();
        let has_gesture_buttons = supported_keys
            .map(|keys| {
                // Check by raw key codes
                keys.iter().any(|k| k.code() == 0x113 || k.code() == 0x114)
            })
            .unwrap_or(false);

        // Only consider devices with gesture buttons as MX Master 4
        let is_mx_master_4 = MX_MASTER_4_PRODUCT_IDS.contains(&product_id) && has_gesture_buttons;

        if is_mx_master_4 {
            tracing::debug!(
                path = %path.display(),
                name = %name,
                "Found device with gesture buttons"
            );
        }

        Ok(Some(DeviceInfo {
            path: path.clone(),
            name,
            vendor_id,
            product_id,
            is_mx_master_4,
            is_generic_mouse: false,
            receiver: receiver_key(
                device.physical_path().unwrap_or(""),
                device.unique_name().unwrap_or(""),
            ),
        }))
    }

    /// Get a list of all Logitech input devices
    pub fn list_logitech_devices() -> Vec<DeviceInfo> {
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }

        #[cfg(target_os = "linux")]
        {
            use std::fs;

            let input_dir = PathBuf::from("/dev/input");
            let mut devices = Vec::new();

            if let Ok(entries) = fs::read_dir(&input_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(Some(info)) = Self::check_device(&path) {
                        devices.push(info);
                    }
                }
            }

            devices
        }
    }

    /// Start listening for gesture button events
    ///
    /// This is an async function that runs until the device is disconnected
    /// or an error occurs.
    pub async fn start(&mut self) -> Result<(), EvdevError> {
        #[cfg(not(target_os = "linux"))]
        {
            tracing::warn!("evdev event listening is only available on Linux");
            // On non-Linux, just return Ok to allow development
            Ok(())
        }

        #[cfg(target_os = "linux")]
        {
            self.deactivate_cursor_tracking();
            let result = self.run_event_loop().await;
            self.deactivate_cursor_tracking();
            result
        }
    }

    /// Run the event loop on Linux
    #[cfg(target_os = "linux")]
    async fn run_event_loop(&mut self) -> Result<(), EvdevError> {
        use evdev::{uinput::VirtualDevice as UinputDevice, Device, EventType};

        // Subscribe to hotplug before touching the device, so a removal during
        // the scan, open or grab below is not lost: `notify_waiters` stores
        // no permit for a late subscriber.
        let hotplug = self.hotplug.clone();
        let mut next_hotplug = std::pin::pin!(wait_for_hotplug(hotplug.as_deref()));

        // The receiver the mouse answers HID++ on, as the scan below uses
        // it: the loop is then told only about a change that comes later.
        let mut mouse_receiver = MouseReceiver::new(self.mouse_receiver.clone());

        // Find the device based on mode
        let device_info = Self::find_with(self.generic_mode, mouse_receiver.current()).await?;
        self.device_path = Some(device_info.path.clone());
        // The scan may itself have passed over a node that was not open to
        // this user yet: `calls_away` settles whether there is one to wait for.
        if !self.generic_mode {
            mouse_receiver.refill();
            mouse_receiver.look_again();
        }

        // Open the device for reading
        let mut device = Device::open(&device_info.path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                tracing::error!(
                    "Permission denied opening {:?}. Make sure udev rules are installed \
                     and user is in 'input' group.",
                    device_info.path
                );
                EvdevError::PermissionDenied
            } else {
                EvdevError::IoError(e)
            }
        })?;

        let mode_label = if self.generic_mode { "generic" } else { "MX" };
        tracing::info!(
            "Listening for events on {} ({:?}) [{}]",
            device_info.name,
            device_info.path,
            mode_label
        );

        // If we have macro-bound buttons to suppress, grab the device
        // exclusively and forward non-suppressed events via a virtual device.
        // This prevents the OS from seeing macro-bound button presses (e.g.,
        // Back button won't trigger browser-back when a macro is assigned).
        let mut virtual_device = None;
        if !self.grab_disabled && !self.suppressed_keys.is_empty() {
            // Grab first: if another process already holds the grab (EBUSY),
            // failing before the vdev exists avoids creating and immediately
            // destroying a node whose Create/Remove churn the hotplug watcher
            // would then race to classify by sysfs name (issues #121/#125).
            // The grab waits for held buttons to come up, see
            // `grab_when_released`.
            let grabbed = grab_when_released(&device_info.path, &device).await;
            let vdev_result = grabbed.and_then(|grabbed| {
                device = grabbed;
                let built = (|| -> Result<_, std::io::Error> {
                    let mut builder = UinputDevice::builder()?.name(VIRTUAL_DEVICE_NAME);
                    if let Some(keys) = device.supported_keys() {
                        builder = builder.with_keys(keys)?;
                    }
                    if let Some(rel) = device.supported_relative_axes() {
                        builder = builder.with_relative_axes(rel)?;
                    }
                    builder.build()
                })();
                match built {
                    Ok(vdev) => Ok(vdev),
                    Err(e) => {
                        // Never keep an exclusive grab without a forwarder,
                        // or the OS stops seeing the pointer entirely.
                        let _ = device.ungrab();
                        Err(e)
                    }
                }
            });

            match vdev_result {
                Ok(vdev) => {
                    tracing::info!(
                        suppressed = ?self.suppressed_keys,
                        "Device grabbed: all input is re-sent through the virtual mouse except \
                         the suppressed button codes (the gesture button's evdev fallback on \
                         the MX path, plus any macro-bound buttons)"
                    );
                    virtual_device = Some(vdev);
                }
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    tracing::warn!(
                        "A button stayed held for {} s, so the mouse is not grabbed this time: \
                         bound buttons also reach the OS until it reconnects.",
                        GRAB_RELEASE_MAX_WAIT.as_secs()
                    );
                    // The handle that waited has queued up to half a minute of
                    // input: read on from a fresh one, so none of it is acted
                    // on late.
                    if let Ok(fresh) = Device::open(&device_info.path) {
                        device = fresh;
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to grab device for button suppression: {}. \
                         Ensure the uinput kernel module is loaded (modprobe uinput). \
                         Macros will still fire but bound buttons will also reach the OS.",
                        e
                    );
                }
            }
        }

        // Create async event stream using into_event_stream()
        let mut events = device.into_event_stream().map_err(EvdevError::IoError)?;

        // Buffer for batching events between SYN_REPORT frames.
        // Physical mice group REL_X + REL_Y + SYN_REPORT into one report.
        // Emitting each event individually adds extra SYN_REPORTs which can
        // cause cursor jitter at high polling rates (1000Hz). Instead, we
        // collect events and emit the full batch when SYN_REPORT arrives.
        let mut event_batch: Vec<evdev::InputEvent> = Vec::with_capacity(8);
        let mut stall = StallDetector::default();
        let mut keys_read_down = KeysReadDown::default();

        // Hotplug notifications are taken here instead of by cancelling this
        // future from the outside: cancelling drops the device handle, which
        // releases the grab and destroys the virtual mouse. A click inside
        // that gap reaches the compositor from the physical node while its
        // release arrives from the new virtual mouse, and the button stays
        // held for the whole seat (issue #150). The session therefore ends
        // only when the held device is gone: the dead-node case the hotplug
        // arm from #104 guarded against, now told apart from a live node by
        // the kernel itself.
        //
        // One more reason ends it (issue #230): the mouse answers on another
        // receiver whose input node is present, and no key is down here.
        loop {
            let retry_at = mouse_receiver.retry_at;
            let next = tokio::select! {
                next = events.next_event() => next,
                _ = mouse_receiver.changed() => {
                    mouse_receiver.refill();
                    let unsettled = session_unsettled(&keys_read_down, &event_batch);
                    let kernel_held = key_probe(&device_info.path, events.device());
                    if mouse_receiver.calls_away(&device_info, unsettled, kernel_held).await {
                        return Err(EvdevError::ReceiverChanged);
                    }
                    continue;
                }
                _ = tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)),
                    if retry_at.is_some() =>
                {
                    let unsettled = session_unsettled(&keys_read_down, &event_batch);
                    let kernel_held = key_probe(&device_info.path, events.device());
                    if mouse_receiver.calls_away(&device_info, unsettled, kernel_held).await {
                        return Err(EvdevError::ReceiverChanged);
                    }
                    continue;
                }
                _ = &mut next_hotplug => {
                    next_hotplug.set(wait_for_hotplug(hotplug.as_deref()));
                    if device_is_alive(events.device()) {
                        mouse_receiver.refill();
                        let unsettled = session_unsettled(&keys_read_down, &event_batch);
                        let kernel_held = key_probe(&device_info.path, events.device());
                        if mouse_receiver.calls_away(&device_info, unsettled, kernel_held).await {
                            return Err(EvdevError::ReceiverChanged);
                        }
                        tracing::info!(
                            "Input hotplug elsewhere, keeping {:?} [{}]",
                            device_info.path,
                            mode_label
                        );
                        continue;
                    }
                    tracing::info!(
                        "Device {:?} is gone after input hotplug, re-scanning [{}]",
                        device_info.path,
                        mode_label
                    );
                    return Err(EvdevError::DeviceNotFound);
                }
            };
            match next {
                Ok(event) => {
                    if event.event_type() == EventType::KEY {
                        keys_read_down.note(event.code(), event.value());
                    }

                    // Determine if this event should be suppressed from the OS.
                    // Only suppress KEY press/release (value 0 or 1) for macro-bound buttons.
                    let is_suppressed_key = event.event_type() == EventType::KEY
                        && self.is_suppressed(event.code())
                        && (event.value() == 0 || event.value() == 1);

                    // Batch events for the virtual device.
                    // When SYN_REPORT arrives, emit the entire batch at once
                    // (emit() auto-appends SYN_REPORT, preserving original timing).
                    if let Some(ref mut vdev) = virtual_device {
                        if event.event_type() == EventType::SYNCHRONIZATION {
                            if !event_batch.is_empty() {
                                // evdev stamps events with CLOCK_REALTIME unless
                                // a reader switches it (EVIOCSCLOCKID, never done
                                // here), so SystemTime is the matching clock.
                                let before = SystemTime::now();
                                let _ = vdev.emit(&event_batch);
                                let after = SystemTime::now();
                                event_batch.clear();
                                let lag =
                                    before.duration_since(event.timestamp()).unwrap_or_default();
                                let emit = after.duration_since(before).unwrap_or_default();
                                if stall.should_warn(lag, emit, after) {
                                    tracing::warn!(
                                        lag_ms = lag.as_millis() as u64,
                                        emit_ms = emit.as_millis() as u64,
                                        "Pointer forwarding stalled: the frame reached the virtual \
                                         mouse late or the uinput write was slow (issue #210)"
                                    );
                                }
                            }
                        } else if !is_suppressed_key {
                            event_batch.push(event);
                        }
                    }

                    match event.event_type() {
                        EventType::KEY => {
                            let key_code = event.code();
                            let is_trigger = if self.generic_mode {
                                // Re-read trigger from config on each key event
                                // so rebinds in settings take effect immediately
                                self.reload_trigger_from_config();
                                key_code == self.trigger_button
                            } else {
                                GESTURE_BUTTON_CODES.contains(&key_code)
                            };
                            if is_trigger {
                                self.handle_gesture_event(event.value()).await;
                            } else if !PRIMARY_BUTTONS.contains(&key_code) {
                                // Forward non-primary, non-gesture buttons for macro trigger detection
                                let value = event.value();
                                if value == 0 || value == 1 {
                                    let _ = self
                                        .event_tx
                                        .send(GestureEvent::MacroTriggered {
                                            key_code,
                                            pressed: value == 1,
                                        })
                                        .await;
                                }
                            }
                        }
                        EventType::RELATIVE | EventType::SYNCHRONIZATION => {
                            self.handle_cursor_input_event(event).await
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::WouldBlock {
                        // No events available, continue waiting
                        continue;
                    }
                    if e.raw_os_error() == Some(libc::ENODEV) {
                        // The kernel dropped the device under the open fd
                        // (unplug, receiver reset): the same outcome as the
                        // hotplug probe, so the caller re-scans at once.
                        tracing::info!(
                            "Device {:?} is gone (ENODEV), re-scanning [{}]",
                            device_info.path,
                            mode_label
                        );
                        return Err(EvdevError::DeviceNotFound);
                    }
                    tracing::error!("Error reading event: {:?}", e);
                    return Err(EvdevError::IoError(e));
                }
            }
        }
    }

    /// Accumulate cursor movement and emit one update at a physical frame boundary.
    #[cfg(target_os = "linux")]
    async fn handle_cursor_input_event(&mut self, event: evdev::InputEvent) {
        use evdev::{EventType, RelativeAxisCode, SynchronizationCode};

        match event.event_type() {
            EventType::RELATIVE => {
                let axis = RelativeAxisCode(event.code());
                // Directional gestures: the tracker ignores samples unless a
                // press has started it, so this costs one atomic load per REL.
                if let Some(tracker) = &self.gesture_tracker {
                    match axis {
                        RelativeAxisCode::REL_X => tracker.accumulate(event.value(), 0),
                        RelativeAxisCode::REL_Y => tracker.accumulate(0, event.value()),
                        _ => {}
                    }
                }
                if self.menu_active {
                    match axis {
                        RelativeAxisCode::REL_X => {
                            self.pending_cursor_dx += event.value();
                            self.pending_cursor_update = true;
                        }
                        RelativeAxisCode::REL_Y => {
                            self.pending_cursor_dy += event.value();
                            self.pending_cursor_update = true;
                        }
                        _ => {}
                    }
                }
            }
            EventType::SYNCHRONIZATION if event.code() == SynchronizationCode::SYN_DROPPED.0 => {
                self.discard_pending_cursor_frame();
            }
            EventType::SYNCHRONIZATION
                if event.code() == SynchronizationCode::SYN_REPORT.0
                    && self.menu_active
                    && self.pending_cursor_update =>
            {
                self.cursor_x += self.pending_cursor_dx;
                self.cursor_y += self.pending_cursor_dy;
                self.discard_pending_cursor_frame();
                // Each update carries the full position, so the next frame
                // supersedes this one: drop it rather than stall the loop on a
                // full channel (issue #210). The release re-sends a dropped
                // final position.
                let moved = GestureEvent::CursorMoved {
                    x: self.cursor_x,
                    y: self.cursor_y,
                };
                self.cursor_update_dropped = self.event_tx.try_send(moved).is_err();
            }
            _ => {}
        }
    }

    fn activate_cursor_tracking(&mut self) {
        self.menu_active = true;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.cursor_update_dropped = false;
        self.discard_pending_cursor_frame();
    }

    fn deactivate_cursor_tracking(&mut self) {
        self.menu_active = false;
        self.discard_pending_cursor_frame();
    }

    fn discard_pending_cursor_frame(&mut self) {
        self.pending_cursor_update = false;
        self.pending_cursor_dx = 0;
        self.pending_cursor_dy = 0;
    }

    /// Get the configured action for the evdev trigger button.
    ///
    /// On MX Master 4, the radial thumb button normally arrives through HID++
    /// as CID 0x01A0 and maps to `buttons.thumb`. If Easy-Switch clears HID++
    /// volatile divert, that same physical control falls back to evdev 0x116,
    /// so this fallback path must use the thumb action as well.
    fn get_evdev_button_action(&self) -> crate::config::ButtonAction {
        if self.generic_mode {
            return crate::config::ButtonAction::RadialMenu;
        }

        if let Some(ref config) = self.shared_config {
            if let Ok(cfg) = config.read() {
                return cfg.action_for_cid(crate::hidraw::button_cid::HAPTIC);
            }
        }
        // Default fallback
        crate::config::ButtonAction::RadialMenu
    }

    /// Handle a gesture button event
    async fn handle_gesture_event(&mut self, value: i32) {
        match value {
            1 => {
                // Button pressed - check configured action
                let action = self.get_evdev_button_action();
                self.active_button_action = Some(action);
                self.press_time = Some(Instant::now());

                if action == crate::config::ButtonAction::RadialMenu {
                    // Radial menu flow: need cursor position
                    self.activate_cursor_tracking();

                    // Pick the cursor backend by whether KWin owns its D-Bus
                    // name, not by XDG_CURRENT_DESKTOP, which is empty when
                    // systemd starts the daemon at cold boot (issue #32).
                    let kwin_owned = self
                        .kwin_available
                        .as_ref()
                        .map(|k| k.is_owned())
                        .unwrap_or(false);

                    let ring_job = crate::gaming::ring_job_active(self.gaming_mode.as_ref());
                    if crate::compositor::cursor_backend(kwin_owned && !ring_job)
                        == crate::compositor::CursorBackend::KWin
                    {
                        tracing::info!(
                            kwin_owned,
                            "Gesture button pressed (radial_menu) - triggering KWin cursor query"
                        );
                        let scripting = self.kwin_scripting.clone();
                        let event_tx = self.event_tx.clone();
                        crate::compositor::trigger_kwin_cursor_script(
                            scripting.as_ref(),
                            move || async move {
                                let pos = crate::cursor::get_cursor_position_off_runtime().await;
                                tracing::warn!(
                                    x = pos.x,
                                    y = pos.y,
                                    "KWin script failed, using fallback"
                                );
                                let _ = event_tx
                                    .send(GestureEvent::Pressed { x: pos.x, y: pos.y })
                                    .await;
                            },
                        )
                        .await;
                    } else {
                        // Off the runtime's workers (issue #210). This loop
                        // still waits for the answer, to keep the press ahead
                        // of its release: the pointer of this mouse pauses
                        // for the length of the query, nothing else does.
                        let pos = crate::cursor::get_cursor_position_off_runtime().await;
                        tracing::info!(
                            x = pos.x,
                            y = pos.y,
                            kwin_owned,
                            "Gesture button pressed (radial_menu) - cursor query"
                        );
                        let _ = self
                            .event_tx
                            .send(GestureEvent::Pressed { x: pos.x, y: pos.y })
                            .await;
                    }
                } else {
                    // Non-radial action: dispatch via event channel
                    self.deactivate_cursor_tracking();
                    tracing::info!(%action, "Gesture button pressed - non-radial action");
                    let _ = self
                        .event_tx
                        .send(GestureEvent::ButtonActionEvent {
                            repeats: 1,
                            action,
                            pressed: true,
                            source: Some(crate::hidraw::button_cid::GESTURE_BUTTON),
                        })
                        .await;
                }
            }
            0 => {
                // Button released
                self.deactivate_cursor_tracking();
                let duration_ms = self
                    .press_time
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(0);
                self.press_time = None;

                let active_action = self.active_button_action.take();
                match active_action {
                    Some(crate::config::ButtonAction::RadialMenu) | None => {
                        tracing::info!(duration_ms, "Gesture button released (radial_menu)");
                        // The overlay picks the slice under the last known
                        // position: hand over the final one if it was dropped.
                        if std::mem::take(&mut self.cursor_update_dropped) {
                            let _ = self
                                .event_tx
                                .send(GestureEvent::CursorMoved {
                                    x: self.cursor_x,
                                    y: self.cursor_y,
                                })
                                .await;
                        }
                        let _ = self
                            .event_tx
                            .send(GestureEvent::Released { duration_ms })
                            .await;
                    }
                    Some(action) => {
                        tracing::info!(duration_ms, %action, "Gesture button released (non-radial)");
                        let _ = self
                            .event_tx
                            .send(GestureEvent::ButtonActionEvent {
                                repeats: 1,
                                action,
                                pressed: false,
                                source: Some(crate::hidraw::button_cid::GESTURE_BUTTON),
                            })
                            .await;
                    }
                }
            }
            _ => {
                // Repeat events (value=2) are ignored
            }
        }
    }

    /// Poll for device connection
    ///
    /// Call this periodically when device is not connected.
    pub async fn poll_for_device(&mut self) -> Option<DeviceInfo> {
        if self.device_path.is_some() {
            return None;
        }

        self.polling = true;
        let result = if self.generic_mode {
            Self::find_any_mouse()
        } else {
            Self::find_device()
        };
        match result {
            Ok(info) => {
                self.polling = false;
                Some(info)
            }
            Err(_) => {
                self.polling = false;
                None
            }
        }
    }

    /// Check if handler is currently connected to a device
    pub fn is_connected(&self) -> bool {
        self.device_path.is_some()
    }

    /// Check if handler is polling for device
    pub fn is_polling(&self) -> bool {
        self.polling
    }
}

/// evdev error type
#[derive(Debug)]
pub enum EvdevError {
    /// MX Master 4 device not found
    DeviceNotFound,
    /// Permission denied accessing device
    PermissionDenied,
    /// I/O error
    IoError(std::io::Error),
    /// The mouse answers on another receiver, whose input node is present:
    /// the session ended so that the next scan takes that node.
    ReceiverChanged,
}

impl std::fmt::Display for EvdevError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvdevError::DeviceNotFound => write!(f, "MX Master 4 not found"),
            EvdevError::PermissionDenied => write!(
                f,
                "Permission denied. Ensure udev rules are installed and user is in 'input' group."
            ),
            EvdevError::IoError(e) => write!(f, "I/O error: {}", e),
            EvdevError::ReceiverChanged => write!(f, "The mouse is on another receiver"),
        }
    }
}

impl std::error::Error for EvdevError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    use evdev::{EventType, InputEvent, RelativeAxisCode, SynchronizationCode};

    #[cfg(target_os = "linux")]
    fn relative_event(code: RelativeAxisCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::RELATIVE.0, code.0, value)
    }

    #[cfg(target_os = "linux")]
    fn synchronization_event(code: SynchronizationCode) -> InputEvent {
        InputEvent::new(EventType::SYNCHRONIZATION.0, code.0, 0)
    }

    #[cfg(target_os = "linux")]
    fn cursor_events(rx: &mut mpsc::Receiver<GestureEvent>) -> Vec<GestureEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if matches!(event, GestureEvent::CursorMoved { .. }) {
                events.push(event);
            }
        }
        events
    }

    /// Probe answers in order, then "nothing held" for good.
    fn script(answers: &[bool]) -> impl Fn() -> std::io::Result<bool> + '_ {
        let next = std::cell::Cell::new(0);
        move || {
            let i = next.get();
            next.set(i + 1);
            Ok(answers.get(i).copied().unwrap_or(false))
        }
    }

    #[tokio::test]
    async fn grab_when_released_grabs_at_once_when_nothing_is_held() {
        let opened = std::cell::Cell::new(0);
        let paused = std::cell::Cell::new(0);
        let handle = grab_when_released_with(
            script(&[]),
            || {
                opened.set(opened.get() + 1);
                Ok(false)
            },
            |held: &bool| Ok(*held),
            || {
                paused.set(paused.get() + 1);
                std::future::ready(())
            },
            100,
        )
        .await;
        assert!(handle.is_ok());
        assert_eq!((opened.get(), paused.get()), (1, 0));
    }

    #[tokio::test]
    async fn grab_when_released_waits_for_a_held_button_before_grabbing() {
        let opened = std::cell::Cell::new(0);
        let paused = std::cell::Cell::new(0);
        grab_when_released_with(
            script(&[true, true, true]),
            || {
                opened.set(opened.get() + 1);
                Ok(false)
            },
            |held: &bool| Ok(*held),
            || {
                paused.set(paused.get() + 1);
                std::future::ready(())
            },
            100,
        )
        .await
        .unwrap();
        // No grab while the button is down: the compositor gets its release.
        assert_eq!((opened.get(), paused.get()), (1, 3));
    }

    #[tokio::test]
    async fn grab_when_released_lets_go_of_a_press_that_raced_the_grab() {
        // The probe saw nothing, but the button went down before the grab:
        // that grab is dropped and the wait starts over.
        let grabbed_held = [true, false];
        let opened = std::cell::Cell::new(0);
        let dropped = std::rc::Rc::new(std::cell::Cell::new(0));
        struct Handle(bool, std::rc::Rc<std::cell::Cell<u32>>);
        impl Drop for Handle {
            fn drop(&mut self) {
                self.1.set(self.1.get() + 1);
            }
        }
        let handle = grab_when_released_with(
            script(&[false, true]),
            || {
                let i = opened.get();
                opened.set(i + 1);
                Ok(Handle(grabbed_held[i], dropped.clone()))
            },
            |h: &Handle| Ok(h.0),
            || std::future::ready(()),
            100,
        )
        .await
        .unwrap();
        assert!(!handle.0, "the kept grab has nothing held");
        assert_eq!(opened.get(), 2);
        assert_eq!(dropped.get(), 1, "the raced grab was released");
    }

    /// A key that is still down after the longest wait is never grabbed: a
    /// grab would split its release from its press, which is the stuck key
    /// this function exists to prevent. The caller goes on without the grab.
    #[tokio::test]
    async fn grab_when_released_does_not_grab_a_key_that_stays_held() {
        let opened = std::cell::Cell::new(0);
        let paused = std::cell::Cell::new(0);
        let result = grab_when_released_with(
            || Ok(true),
            || {
                opened.set(opened.get() + 1);
                Ok(true)
            },
            |held: &bool| Ok(*held),
            || {
                paused.set(paused.get() + 1);
                std::future::ready(())
            },
            3,
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert_eq!((opened.get(), paused.get()), (0, 3), "never opened, never grabbed");
    }

    #[tokio::test]
    async fn grab_when_released_passes_a_probe_error_on() {
        let result = grab_when_released_with(
            || Err::<bool, _>(std::io::Error::from_raw_os_error(libc::ENODEV)),
            || Ok(()),
            |_: &()| Ok(false),
            || std::future::ready(()),
            100,
        )
        .await;
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ENODEV));
    }

    /// The liveness probe behind hotplug handling (issue #150): a grabbed
    /// device must read alive, and dead once the kernel has dropped its node.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore] // Needs /dev/uinput; run with `cargo test -- --ignored` on a desktop.
    fn grabbed_device_reads_dead_once_its_node_is_gone() {
        use evdev::{uinput::VirtualDevice, AttributeSet, Device, KeyCode};
        use std::time::Duration;

        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_LEFT);
        let mut victim = VirtualDevice::builder()
            .expect("uinput available")
            .name("JuhRadial hotplug test device")
            .with_keys(&keys)
            .expect("key set")
            .build()
            .expect("virtual device");
        let node = victim
            .enumerate_dev_nodes_blocking()
            .expect("dev nodes")
            .find_map(Result::ok)
            .expect("event node");

        // udev may still be settling the new node's permissions.
        let mut held = Err(std::io::Error::other("not tried"));
        for _ in 0..50 {
            held = Device::open(&node);
            if held.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut held = held.expect("open the new node");
        held.grab().expect("grab");
        assert!(device_is_alive(&held), "a grabbed live device reads alive");

        drop(victim);
        let mut gone = false;
        for _ in 0..50 {
            if !device_is_alive(&held) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone, "a device whose node is gone reads dead (ENODEV)");
    }

    /// The liveness probe runs on the handle the session reads from, and the
    /// key question before a session moves is about that handle's node.
    /// Asking the handle itself for its keys (EVIOCGKEY) drops the key events
    /// it has not read yet, a queued release included.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore] // Needs /dev/uinput; run with `cargo test -- --ignored` on a desktop.
    fn the_liveness_probe_and_the_key_question_leave_unread_key_events_in_the_queue() {
        use evdev::{uinput::VirtualDevice, AttributeSet, Device, EventType, InputEvent, KeyCode};
        use std::time::Duration;

        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::BTN_LEFT);
        let mut victim = VirtualDevice::builder()
            .expect("uinput available")
            .name("JuhRadial hotplug test device")
            .with_keys(&keys)
            .expect("key set")
            .build()
            .expect("virtual device");
        let node = victim
            .enumerate_dev_nodes_blocking()
            .expect("dev nodes")
            .find_map(Result::ok)
            .expect("event node");

        // udev may still be settling the new node's permissions.
        let mut reader = Err(std::io::Error::other("not tried"));
        for _ in 0..50 {
            reader = Device::open(&node);
            if reader.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut reader = reader.expect("open the new node");
        // Grabbed, so the click below reaches no other reader of the node.
        reader.grab().expect("grab");
        reader.set_nonblocking(true).expect("non-blocking");

        let left = |value| InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, value);
        victim.emit(&[left(1)]).expect("press");
        victim.emit(&[left(0)]).expect("release");
        std::thread::sleep(Duration::from_millis(50));

        assert!(device_is_alive(&reader));
        assert!(!key_probe(&node, &reader)().expect("a handle of its own"), "no key is down");
        let read: Vec<i32> = reader
            .fetch_events()
            .map(|events| events.filter(|e| e.event_type() == EventType::KEY).map(|e| e.value()).collect())
            .unwrap_or_default();
        assert_eq!(read, [1, 0], "press and release are still there to be read");
    }

    #[cfg(target_os = "linux")]
    fn active_handler() -> (EvdevHandler, mpsc::Receiver<GestureEvent>) {
        let (tx, rx) = mpsc::channel(16);
        let mut handler = EvdevHandler::new(tx);
        handler.activate_cursor_tracking();
        (handler, rx)
    }

    #[cfg(target_os = "linux")]
    fn all_events(rx: &mut mpsc::Receiver<GestureEvent>) -> Vec<GestureEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    /// The evdev loop feeds the shared tracker only while the HID++ handler
    /// has started it for a directional press, and that motion never turns
    /// into CursorMoved events while the radial menu is inactive.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rel_motion_feeds_tracker_only_while_started() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut handler = EvdevHandler::new(tx);
        let tracker = crate::gesture::GestureTracker::new_shared();
        handler.set_gesture_tracker(tracker.clone());

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 9))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        assert_eq!(tracker.finish(), (0, 0), "inactive tracker must ignore motion");

        tracker.start();
        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 30))
            .await;
        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_Y, -55))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        assert!(
            all_events(&mut rx).is_empty(),
            "no CursorMoved while the menu is inactive"
        );
        assert_eq!(tracker.finish(), (30, -55));
    }

    #[test]
    fn test_vendor_id() {
        assert_eq!(LOGITECH_VENDOR_ID, 0x046D);
    }

    #[test]
    fn test_mx_master_4_product_ids() {
        assert!(!MX_MASTER_4_PRODUCT_IDS.is_empty());
        assert!(MX_MASTER_4_PRODUCT_IDS.contains(&0xB034));
    }

    #[test]
    fn test_gesture_button_codes() {
        assert!(!GESTURE_BUTTON_CODES.is_empty());
        // BTN_BACK - haptic/gesture button on MX Master 4
        assert!(GESTURE_BUTTON_CODES.contains(&0x116));
    }

    #[test]
    fn test_generic_trigger_button() {
        // BTN_SIDE = 0x113 (button 8 - common thumb button on gaming mice)
        assert_eq!(GENERIC_TRIGGER_BUTTON, 0x113);
    }

    #[test]
    fn test_gesture_event_equality() {
        let e1 = GestureEvent::Pressed { x: 100, y: 200 };
        let e2 = GestureEvent::Pressed { x: 100, y: 200 };
        let e3 = GestureEvent::Released { duration_ms: 500 };

        assert_eq!(e1, e2);
        assert_ne!(e1, e3);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cursor_movement_is_coalesced_until_syn_report() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 7))
            .await;
        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_Y, -4))
            .await;
        assert!(cursor_events(&mut rx).is_empty());

        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;

        assert_eq!(
            cursor_events(&mut rx),
            vec![GestureEvent::CursorMoved { x: 7, y: -4 }]
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn single_axis_frames_each_emit_once() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 5))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_Y, 3))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;

        assert_eq!(
            cursor_events(&mut rx),
            vec![
                GestureEvent::CursorMoved { x: 5, y: 0 },
                GestureEvent::CursorMoved { x: 5, y: 3 },
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn consecutive_two_axis_frames_emit_final_coordinates_once_per_frame() {
        let (mut handler, mut rx) = active_handler();

        for event in [
            relative_event(RelativeAxisCode::REL_X, 2),
            relative_event(RelativeAxisCode::REL_Y, 3),
            synchronization_event(SynchronizationCode::SYN_REPORT),
            relative_event(RelativeAxisCode::REL_X, -1),
            relative_event(RelativeAxisCode::REL_Y, 4),
            synchronization_event(SynchronizationCode::SYN_REPORT),
        ] {
            handler.handle_cursor_input_event(event).await;
        }

        assert_eq!(
            cursor_events(&mut rx),
            vec![
                GestureEvent::CursorMoved { x: 2, y: 3 },
                GestureEvent::CursorMoved { x: 1, y: 7 },
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn irrelevant_synchronization_does_not_flush_cursor_movement() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        assert!(cursor_events(&mut rx).is_empty());

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 9))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_CONFIG))
            .await;
        assert!(cursor_events(&mut rx).is_empty());

        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        assert_eq!(
            cursor_events(&mut rx),
            vec![GestureEvent::CursorMoved { x: 9, y: 0 }]
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn release_drops_pending_cursor_movement() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 11))
            .await;
        handler.handle_gesture_event(0).await;
        assert!(!handler.pending_cursor_update);
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;

        assert!(cursor_events(&mut rx).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn lifecycle_reset_drops_pending_cursor_movement() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_Y, 13))
            .await;
        handler.deactivate_cursor_tracking();
        assert!(!handler.pending_cursor_update);
        handler.activate_cursor_tracking();
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;

        assert!(cursor_events(&mut rx).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropped_frame_discards_pending_cursor_movement() {
        let (mut handler, mut rx) = active_handler();

        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 17))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_DROPPED))
            .await;
        assert!(!handler.pending_cursor_update);
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;

        assert!(cursor_events(&mut rx).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropped_x_does_not_leak_into_a_later_valid_y_frame() {
        let (mut handler, mut rx) = active_handler();

        for event in [
            relative_event(RelativeAxisCode::REL_X, 17),
            synchronization_event(SynchronizationCode::SYN_DROPPED),
            synchronization_event(SynchronizationCode::SYN_REPORT),
            relative_event(RelativeAxisCode::REL_Y, 5),
            synchronization_event(SynchronizationCode::SYN_REPORT),
        ] {
            handler.handle_cursor_input_event(event).await;
        }

        assert_eq!(
            cursor_events(&mut rx),
            vec![GestureEvent::CursorMoved { x: 0, y: 5 }]
        );
    }

    /// A slow consumer must never stop the grabbed loop from forwarding
    /// motion (issue #210): a full channel drops the cursor update.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn full_channel_never_blocks_cursor_frames() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut handler = EvdevHandler::new(tx.clone());
        handler.activate_cursor_tracking();
        tx.try_send(GestureEvent::ThumbwheelScroll { clicks: 1 })
            .unwrap();

        let frame = async {
            handler
                .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 4))
                .await;
            handler
                .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
                .await;
        };
        tokio::time::timeout(std::time::Duration::from_millis(500), frame)
            .await
            .expect("a full channel must not stall the forwarding loop");
        assert_eq!(
            all_events(&mut rx),
            vec![GestureEvent::ThumbwheelScroll { clicks: 1 }]
        );
    }

    /// Cursor updates dropped on a full channel are made up for on release:
    /// the final cumulative position goes out right before Released, so the
    /// overlay selects from where the pointer really ended up.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropped_cursor_update_is_resent_before_release() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut handler = EvdevHandler::new(tx.clone());
        handler.activate_cursor_tracking();
        tx.try_send(GestureEvent::ThumbwheelScroll { clicks: 1 })
            .unwrap();
        tx.try_send(GestureEvent::ThumbwheelScroll { clicks: 2 })
            .unwrap();

        for dx in [4, 3] {
            handler
                .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, dx))
                .await;
            handler
                .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
                .await;
        }
        assert_eq!(all_events(&mut rx).len(), 2, "both frames were dropped");

        tokio::time::timeout(
            std::time::Duration::from_millis(500),
            handler.handle_gesture_event(0),
        )
        .await
        .expect("release delivered");
        let events = all_events(&mut rx);
        assert_eq!(events[0], GestureEvent::CursorMoved { x: 7, y: 0 });
        assert!(matches!(events[1], GestureEvent::Released { .. }));
        assert_eq!(events.len(), 2);
    }

    /// A release after delivered cursor updates sends no extra position.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn delivered_cursor_update_is_not_resent_on_release() {
        let (mut handler, mut rx) = active_handler();
        handler
            .handle_cursor_input_event(relative_event(RelativeAxisCode::REL_X, 4))
            .await;
        handler
            .handle_cursor_input_event(synchronization_event(SynchronizationCode::SYN_REPORT))
            .await;
        handler.handle_gesture_event(0).await;

        let events = all_events(&mut rx);
        assert_eq!(events[0], GestureEvent::CursorMoved { x: 4, y: 0 });
        assert!(matches!(events[1], GestureEvent::Released { .. }));
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn stall_detector_ignores_frames_within_budget() {
        let mut stall = StallDetector::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        assert!(!stall.should_warn(Duration::from_millis(100), Duration::from_millis(50), now));
        assert!(!stall.should_warn(Duration::ZERO, Duration::ZERO, now));
    }

    #[test]
    fn stall_detector_warns_on_lag_or_slow_emit() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut stall = StallDetector::default();
        assert!(stall.should_warn(Duration::from_millis(101), Duration::ZERO, start));
        let mut stall = StallDetector::default();
        assert!(stall.should_warn(Duration::ZERO, Duration::from_millis(51), start));
    }

    #[test]
    fn stall_detector_logs_at_most_once_per_second() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let lag = Duration::from_millis(900);
        let mut stall = StallDetector::default();
        assert!(stall.should_warn(lag, Duration::ZERO, start));
        assert!(!stall.should_warn(lag, Duration::ZERO, start + Duration::from_millis(999)));
        assert!(stall.should_warn(lag, Duration::ZERO, start + Duration::from_secs(1)));
        // A wall clock stepped back must not mute later warnings.
        assert!(stall.should_warn(lag, Duration::ZERO, start - Duration::from_secs(60)));
    }

    #[test]
    fn test_mx_evdev_fallback_uses_thumb_action() {
        let (tx, _rx) = mpsc::channel(1);
        let mut handler = EvdevHandler::new(tx);
        let config = crate::config::Config {
            buttons: crate::config::ButtonsConfig {
                gesture: crate::config::ButtonAction::VirtualDesktops,
                thumb: crate::config::ButtonAction::RadialMenu,
                ..Default::default()
            },
            ..Default::default()
        };
        handler.set_shared_config(std::sync::Arc::new(std::sync::RwLock::new(config)));

        assert_eq!(
            handler.get_evdev_button_action(),
            crate::config::ButtonAction::RadialMenu
        );
    }

    #[test]
    fn test_generic_evdev_trigger_opens_radial_menu() {
        let (tx, _rx) = mpsc::channel(1);
        let mut handler = EvdevHandler::new_generic(tx, None);
        let config = crate::config::Config {
            buttons: crate::config::ButtonsConfig {
                gesture: crate::config::ButtonAction::VirtualDesktops,
                thumb: crate::config::ButtonAction::VirtualDesktops,
                ..Default::default()
            },
            ..Default::default()
        };
        handler.set_shared_config(std::sync::Arc::new(std::sync::RwLock::new(config)));

        assert_eq!(
            handler.get_evdev_button_action(),
            crate::config::ButtonAction::RadialMenu
        );
    }

    #[test]
    fn test_evdev_error_display() {
        let err = EvdevError::DeviceNotFound;
        assert_eq!(format!("{}", err), "MX Master 4 not found");

        let err = EvdevError::PermissionDenied;
        assert!(format!("{}", err).contains("Permission denied"));
    }

    // --- issue #210: device scans must not open nodes that cannot match ---

    /// An event node and its `capabilities/rel`, `phys` and `id/vendor`.
    #[cfg(target_os = "linux")]
    type SysfsNode<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);

    /// A sysfs input class tree: one `eventN/device` per entry, with the
    /// attributes given (`None` leaves the file out).
    #[cfg(target_os = "linux")]
    fn sysfs_tree(nodes: &[SysfsNode]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (event, rel, phys, vendor) in nodes {
            let device = root.path().join(event).join("device");
            std::fs::create_dir_all(device.join("capabilities")).unwrap();
            std::fs::create_dir_all(device.join("id")).unwrap();
            for (file, value) in [("capabilities/rel", rel), ("phys", phys), ("id/vendor", vendor)] {
                if let Some(value) = value {
                    std::fs::write(device.join(file), format!("{value}\n")).unwrap();
                }
            }
        }
        root
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_generic_scan_only_opens_nodes_that_can_be_a_mouse() {
        let tree = sysfs_tree(&[
            // A wired mouse: REL_X and REL_Y, a physical path, not Logitech.
            ("event3", Some("903"), Some("usb-0000:00:14.0-2/input0"), Some("1532")),
            // A keyboard: no relative axes.
            ("event4", Some("0"), Some("usb-0000:00:14.0-3/input0"), Some("04d9")),
            // A scroll-only control: REL_WHEEL without X and Y.
            ("event5", Some("100"), Some("usb-0000:00:14.0-4/input1"), Some("04d9")),
            // ydotool's virtual pointer: axes, but no physical path.
            ("event6", Some("3"), Some(""), Some("2333")),
            // A Logitech receiver's mouse node: the MX scan's business.
            ("event7", Some("1943"), Some("usb-0000:00:14.0-5/input1:1"), Some("046d")),
            // More than one mask word: the lowest word is the last one.
            ("event8", Some("1 0"), Some("usb-0000:00:14.0-6/input0"), Some("1532")),
        ]);
        let may = |event| may_be_generic_mouse(tree.path(), event);
        assert!(may("event3"), "a mouse is a candidate");
        assert!(!may("event4"), "a keyboard is not opened");
        assert!(!may("event5"), "a wheel without X and Y is not opened");
        assert!(!may("event6"), "a virtual device is not opened");
        assert!(!may("event7"), "a Logitech node is not opened by the generic scan");
        assert!(!may("event8"), "the low mask word is the last one");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_mx_scan_only_opens_logitech_nodes() {
        let tree = sysfs_tree(&[
            ("event3", Some("903"), Some("usb-0000:00:14.0-2/input0"), Some("1532")),
            ("event7", Some("1943"), Some("usb-0000:00:14.0-5/input1:1"), Some("046d")),
            ("event9", Some("1943"), Some("usb-0000:00:14.0-5/input1:1"), Some("046D")),
        ]);
        assert!(!may_be_logitech(tree.path(), "event3"), "another vendor is not opened");
        assert!(may_be_logitech(tree.path(), "event7"));
        assert!(may_be_logitech(tree.path(), "event9"), "hex case does not matter");
    }

    /// A sandbox or container can hide part of /sys. A node sysfs says
    /// nothing readable about stays a candidate and is opened as before, so
    /// a mouse can never become invisible because of the prefilter.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_node_sysfs_cannot_describe_is_still_opened() {
        let tree = sysfs_tree(&[
            ("event3", None, None, None),
            ("event4", Some("not hex"), Some("usb-0000:00:14.0-2/input0"), Some("zz")),
        ]);
        for event in ["event3", "event4", "event99"] {
            assert!(may_be_generic_mouse(tree.path(), event), "{event}");
            assert!(may_be_logitech(tree.path(), event), "{event}");
        }
    }

    /// What the scans iterate over: event nodes in numeric order, minus the
    /// ones sysfs rules out. Without this the prefilter could be dropped
    /// from a scan and every other test would still pass.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_scan_walks_event_nodes_in_order_and_skips_what_sysfs_rules_out() {
        let dev = tempfile::tempdir().unwrap();
        for node in ["event10", "event3", "event4", "mouse0", "mice", "js0"] {
            std::fs::write(dev.path().join(node), "").unwrap();
        }
        std::fs::create_dir(dev.path().join("by-id")).unwrap();
        let tree = sysfs_tree(&[
            ("event3", Some("903"), Some("usb-0000:00:14.0-2/input0"), Some("1532")),
            ("event4", Some("0"), Some("usb-0000:00:14.0-3/input0"), Some("04d9")),
            // event10 is not described at all: it stays a candidate.
        ]);
        let nodes = |may_match| -> Vec<String> {
            scan_candidates(dev.path(), tree.path(), may_match)
                .unwrap()
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(nodes(may_be_generic_mouse), ["event3", "event10"]);
        assert_eq!(nodes(may_be_logitech), ["event10"]);
    }

    /// A scan closes input nodes, and each close waits for the kernel: it
    /// must not run on the thread that drives the runtime (and with it the
    /// forwarding of the grabbed mouse).
    #[tokio::test]
    async fn a_scan_does_not_run_on_the_runtime() {
        let runtime_thread = std::thread::current().id();
        let scan_thread = scan_off_runtime(|| Ok(std::thread::current().id())).await.unwrap();
        assert_ne!(scan_thread, runtime_thread);
    }

    // --- issue #230: two Logitech receivers, and the mouse is on one of them ---

    #[test]
    fn a_receiver_is_its_usb_port_and_a_bluetooth_link_its_two_addresses() {
        assert_eq!(receiver_key("usb-0000:00:14.0-4/input1", "").as_deref(), Some("usb-0000:00:14.0-4|"));
        // The mouse's buttons and its HID++ channel: two interfaces, one receiver.
        assert_eq!(
            receiver_key("usb-0000:00:14.0-4/input1", ""),
            receiver_key("usb-0000:00:14.0-4/input2", "")
        );
        // A port whose name starts like another port's is another receiver.
        assert_ne!(
            receiver_key("usb-0000:00:14.0-9/input1", ""),
            receiver_key("usb-0000:00:14.0-9.1/input1", "")
        );
        // Bluetooth: the adapter, and which mouse.
        assert_eq!(
            receiver_key("a0:b1:c2:d3:e4:f5", "d0:11:22:33:44:55").as_deref(),
            Some("a0:b1:c2:d3:e4:f5|d0:11:22:33:44:55")
        );
        assert_ne!(
            receiver_key("a0:b1:c2:d3:e4:f5", "d0:11:22:33:44:55"),
            receiver_key("a0:b1:c2:d3:e4:f5", "d0:11:22:33:44:66")
        );
        // A Unifying mouse under hid-logitech-dj: a child of the receiver,
        // with its serial as uniq, is on the receiver HID++ answers on.
        assert_eq!(
            receiver_key("usb-0000:00:14.0-4/input2:1", "1a-2b-3c-4d"),
            receiver_key("usb-0000:00:14.0-4/input2", "")
        );
        // A virtual device is on no receiver.
        assert_eq!(receiver_key("", ""), None);
    }

    const KEYBOARD_PORT: &str = "usb-0000:00:14.0-9.1";
    const MOUSE_PORT: &str = "usb-0000:00:14.0-4";

    /// Two Bolt receivers of the same vendor:product. The keyboard's has the
    /// lower event numbers, so the first match by number is the wrong one.
    #[cfg(target_os = "linux")]
    fn two_receivers() -> (Vec<PathBuf>, tempfile::TempDir) {
        let keyboard_node = format!("{KEYBOARD_PORT}/input1");
        let mouse_node = format!("{MOUSE_PORT}/input1");
        let tree = sysfs_tree(&[
            ("event4", Some("1943"), Some(&keyboard_node), Some("046d")),
            ("event5", Some("0"), Some(&keyboard_node), Some("046d")),
            ("event12", Some("1943"), Some(&mouse_node), Some("046d")),
            ("event13", Some("0"), Some(&mouse_node), Some("046d")),
            // The daemon's own virtual mouse: no physical path.
            ("event20", Some("3"), Some(""), Some("046d")),
        ]);
        let candidates = ["event4", "event5", "event12", "event13", "event20"]
            .map(|event| PathBuf::from("/dev/input").join(event))
            .to_vec();
        (candidates, tree)
    }

    #[cfg(target_os = "linux")]
    fn scan_order(candidates: Vec<PathBuf>, tree: &tempfile::TempDir, receiver: Option<&str>) -> Vec<String> {
        prefer_receiver(candidates, tree.path(), receiver)
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_starts_with_the_receiver_the_mouse_answers_on() {
        let (candidates, tree) = two_receivers();
        let receiver = receiver_key(&format!("{MOUSE_PORT}/input2"), "");
        assert_eq!(
            scan_order(candidates, &tree, receiver.as_deref()),
            ["event12", "event13", "event4", "event5", "event20"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_is_the_first_by_number_while_no_receiver_is_known() {
        let (candidates, tree) = two_receivers();
        assert_eq!(
            scan_order(candidates, &tree, None),
            ["event4", "event5", "event12", "event13", "event20"]
        );
    }

    /// The mouse's receiver is away (a KVM, a replug into another port): the
    /// scan falls back to the first by number, it does not wait for a port
    /// that may never come back.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_is_the_first_by_number_while_the_mouses_receiver_is_away() {
        let (candidates, tree) = two_receivers();
        let away = receiver_key("usb-0000:00:14.0-7/input2", "");
        assert_eq!(
            scan_order(candidates.clone(), &tree, away.as_deref()),
            ["event4", "event5", "event12", "event13", "event20"]
        );
        // Port 9 is not port 9.1.
        let prefix = receiver_key("usb-0000:00:14.0-9/input2", "");
        assert_eq!(
            scan_order(candidates, &tree, prefix.as_deref()),
            ["event4", "event5", "event12", "event13", "event20"]
        );
    }

    /// A Bolt receiver left plugged in while the mouse is on Bluetooth.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_starts_with_the_bluetooth_mouse_when_that_is_where_it_answers() {
        let tree = sysfs_tree(&[
            ("event4", Some("1943"), Some("usb-0000:00:14.0-4/input1"), Some("046d")),
            ("event30", Some("1943"), Some("a0:b1:c2:d3:e4:f5"), Some("046d")),
            // Another Logitech device on the same adapter.
            ("event31", Some("1943"), Some("a0:b1:c2:d3:e4:f5"), Some("046d")),
        ]);
        std::fs::write(tree.path().join("event30/device/uniq"), "d0:11:22:33:44:55\n").unwrap();
        std::fs::write(tree.path().join("event31/device/uniq"), "d0:11:22:33:44:66\n").unwrap();
        let candidates =
            ["event4", "event30", "event31"].map(|event| PathBuf::from("/dev/input").join(event)).to_vec();
        let receiver = receiver_key("a0:b1:c2:d3:e4:f5", "d0:11:22:33:44:55");
        assert_eq!(scan_order(candidates, &tree, receiver.as_deref()), ["event30", "event4", "event31"]);
    }

    #[cfg(target_os = "linux")]
    fn node(path: &str, receiver: Option<&str>) -> DeviceInfo {
        DeviceInfo {
            path: PathBuf::from(path),
            name: "Logitech USB Receiver Mouse".to_string(),
            vendor_id: LOGITECH_VENDOR_ID,
            product_id: 0xC548,
            is_mx_master_4: true,
            is_generic_mouse: false,
            receiver: receiver.map(str::to_string),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_leaves_only_for_a_node_on_the_mouses_receiver() {
        let mouse = receiver_key(&format!("{MOUSE_PORT}/input2"), "").unwrap();
        let keyboard = receiver_key(&format!("{KEYBOARD_PORT}/input1"), "");
        let wrong = node("/dev/input/event4", keyboard.as_deref());
        let right = node("/dev/input/event12", Some(&mouse));
        assert!(should_leave(&wrong, &right, &mouse));
        // Already on the mouse's receiver.
        assert!(!should_leave(&right, &right, &mouse));
        // The mouse's receiver is away and the scan comes back with the node
        // the session has: the same node again means keep (issues #121, #125).
        assert!(!should_leave(&wrong, &wrong, &mouse));
        // ... or with some third node that is not on the mouse's receiver either.
        assert!(!should_leave(&wrong, &node("/dev/input/event2", Some("usb-0000:00:14.0-1|")), &mouse));
        // A node with no physical path is never a reason to move.
        assert!(!should_leave(&wrong, &node("/dev/input/event20", None), &mouse));
    }

    #[cfg(target_os = "linux")]
    /// The looks after an event are few: a receiver that stays away must not
    /// turn into a scan every half second (issue #225).
    #[tokio::test]
    async fn a_session_off_the_mouses_receiver_looks_again_a_few_times_only() {
        let mut session = MouseReceiver::new(None);
        session.look_again();
        assert!(session.retry_at.is_none(), "no event, no look");

        session.refill();
        for look in 1..=LEAVE_LOOKS {
            session.retry_at = None;
            session.look_again();
            assert!(session.retry_at.is_some(), "look {look} of {LEAVE_LOOKS}");
        }
        session.retry_at = None;
        session.look_again();
        assert!(session.retry_at.is_none(), "the looks are used up until the next event");

        session.refill();
        session.look_again();
        assert!(session.retry_at.is_some(), "an event starts them over");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_keys_a_session_has_read_down_follow_press_and_release() {
        let mut keys = KeysReadDown::default();
        assert!(!keys.any());
        keys.note(0x110, 1);
        keys.note(0x113, 1);
        keys.note(0x110, 2);
        keys.note(0x110, 0);
        assert!(keys.any(), "the side button is still down, autorepeat or not");
        keys.note(0x113, 0);
        assert!(!keys.any());
        // A release whose press was never read changes nothing.
        keys.note(0x111, 0);
        assert!(!keys.any());
    }

    /// A release that still waits in the queue: the kernel already reports
    /// the key as up, and asking it removes that release from the queue
    /// (EVIOCGKEY drops the unread key events of the handle it is asked on).
    /// The session has to read the release first, or a macro that runs while
    /// its button is held never stops.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_session_that_has_read_a_press_stays_and_does_not_ask_the_kernel() {
        let mouse = receiver_key(&format!("{MOUSE_PORT}/input2"), "").unwrap();
        let keyboard = receiver_key(&format!("{KEYBOARD_PORT}/input1"), "");
        let wrong = node("/dev/input/event4", keyboard.as_deref());
        let (_publisher, published) = watch::channel(Some(mouse));
        let mut session = MouseReceiver::new(Some(published));

        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let kernel_held = {
            let asked = asked.clone();
            move || {
                asked.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(false)
            }
        };
        assert!(!session.calls_away(&wrong, true, kernel_held).await, "a press without its release keeps it");
        assert!(!asked.load(std::sync::atomic::Ordering::SeqCst), "the kernel is not asked meanwhile");
        assert!(session.retry_at.is_some(), "it asks again once the release has been read");
    }

    /// A release clears the key the moment it is read, but it reaches the
    /// virtual mouse with the rest of its frame: until then the button is
    /// still down there, and the session must not end.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_release_that_waits_for_the_end_of_its_frame_keeps_the_session() {
        use evdev::{EventType, InputEvent};
        let mut keys = KeysReadDown::default();
        let mut frame = Vec::new();
        assert!(!session_unsettled(&keys, &frame));

        keys.note(0x110, 1);
        assert!(session_unsettled(&keys, &frame), "a press without its release");

        keys.note(0x110, 0);
        frame.push(InputEvent::new(EventType::KEY.0, 0x110, 0));
        assert!(session_unsettled(&keys, &frame), "the release is read and not passed on yet");

        frame.clear();
        assert!(!session_unsettled(&keys, &frame), "the frame has ended");
    }

    #[tokio::test]
    async fn a_receiver_change_wakes_the_session_and_a_gone_publisher_does_not_spin_it() {
        let wait = Duration::from_millis(50);
        let (publisher, published) = watch::channel(Some("usb-0000:00:14.0-9.1|".to_string()));
        let mut session = MouseReceiver::new(Some(published));
        assert_eq!(session.current().as_deref(), Some("usb-0000:00:14.0-9.1|"));
        assert!(tokio::time::timeout(wait, session.changed()).await.is_err(), "nothing changed yet");

        publisher.send(Some("usb-0000:00:14.0-4|".to_string())).unwrap();
        assert!(tokio::time::timeout(wait, session.changed()).await.is_ok());
        assert_eq!(session.current().as_deref(), Some("usb-0000:00:14.0-4|"));

        drop(publisher);
        assert!(
            tokio::time::timeout(wait, session.changed()).await.is_err(),
            "a closed channel must not wake the loop over and over"
        );

        // The generic mouse follows no receiver.
        let mut generic = MouseReceiver::new(None);
        assert_eq!(generic.current(), None);
        assert!(tokio::time::timeout(wait, generic.changed()).await.is_err());
    }
}
