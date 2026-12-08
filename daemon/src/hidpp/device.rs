//! HID++ device communication
//!
//! Low-level HidppDevice for direct hidraw access to MX Master 4.
//! Handles device discovery, HID++ 2.0 protocol, feature enumeration,
//! button divert, haptics, DPI, SmartShift, battery, and Easy-Switch.

use std::collections::HashSet;

use super::controls::ControlInfo;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;

use super::constants::{blocklisted_features, features, report_type};
use super::error::HapticError;
use super::messages::ConnectionType;
use super::patterns::Mx4HapticPattern;

/// Software ID for HID++ message tracking
const SOFTWARE_ID: u8 = 0x01;

/// The sensor DPI the daemon last set or read on the connected mouse
/// (0 = not known yet). Every DPI writer (Settings, replay, app profiles,
/// gaming mode, the DPI buttons, precision hold) goes through `set_dpi` and
/// every reader through `get_dpi`, so this follows the mouse without a
/// request per gesture; the directional gesture drag distance scales by it.
static KNOWN_DPI: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// The DPI the mouse was last set to or read at, if any.
pub fn known_dpi() -> Option<u16> {
    match KNOWN_DPI.load(std::sync::atomic::Ordering::Relaxed) {
        0 => None,
        dpi => Some(dpi),
    }
}

/// Record a DPI the mouse reported on its own (0x2201 change notification,
/// a DPI button on the mouse, another tool's write) so the gesture drag
/// distance follows it too.
pub fn remember_dpi(dpi: u16) {
    KNOWN_DPI.store(dpi, std::sync::atomic::Ordering::Relaxed);
}

/// Wait for `fd` to become readable, up to `deadline`.
///
/// Used by the HID++ request loops (here and in the battery module) instead of
/// fixed 10ms sleeps, so responses are picked up the moment they arrive.
/// Returns false on timeout or poll error; retries on EINTR with the remaining
/// budget.
pub(crate) fn wait_readable(fd: std::os::unix::io::RawFd, deadline: std::time::Instant) -> bool {
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // Round up so a sub-millisecond remainder does not busy-spin.
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ret > 0 {
            return true;
        }
        if ret == 0 {
            return false;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// HID++ device wrapper for communication with MX Master 4
///
/// Uses direct hidraw device access for reliable HID++ communication.
/// This approach matches the battery module and avoids hidapi enumeration issues.
pub struct HidppDevice {
    /// The underlying hidraw file handle
    device: File,
    /// Device index for HID++ messages (0xFF for direct, 0x01-0x06 for receiver)
    device_index: u8,
    /// Connection type
    connection_type: ConnectionType,
    /// Cached feature table (feature_id -> feature_index)
    feature_table: std::collections::HashMap<u16, u8>,
    /// Whether haptic feature is available (legacy force feedback 0x8123)
    haptic_supported: bool,
    /// Haptic feature index for legacy force feedback (0x8123)
    haptic_feature_index: Option<u8>,
    /// Whether MX Master 4 haptic feature is available (0x19B0)
    mx4_haptic_supported: bool,
    /// MX Master 4 haptic feature index (0x19B0)
    mx4_haptic_feature_index: Option<u8>,
    /// Whether adjustable DPI feature is available (0x2201)
    dpi_supported: bool,
    /// Adjustable DPI feature index (0x2201)
    dpi_feature_index: Option<u8>,
    /// getSensorDpiList answer (connection-scoped; read on first use)
    dpi_caps: Option<DpiCaps>,
    /// Whether SmartShift feature is available (0x2111 or 0x2110)
    smartshift_supported: bool,
    /// SmartShift feature index (0x2111 Enhanced preferred, 0x2110 legacy fallback)
    smartshift_feature_index: Option<u8>,
    /// True when bound to SmartShift Enhanced (0x2111), which uses function IDs
    /// [1] getRatchetControlMode / [2] setRatchetControlMode (its [0] is
    /// getCapabilities). Legacy 0x2110 uses [0] get / [1] set.
    smartshift_is_enhanced: bool,
    /// Whether unified battery feature is available (0x1004)
    battery_supported: bool,
    /// Battery feature index (0x1004 or 0x1000)
    battery_feature_index: Option<u8>,
    /// Whether using UNIFIED_BATTERY (true) or BATTERY_STATUS (false)
    is_unified_battery: bool,
    /// Whether REPROG_CONTROLS_V4 feature is available (0x1B04)
    reprog_controls_supported: bool,
    /// REPROG_CONTROLS_V4 feature index (0x1B04) - for button divert
    reprog_controls_feature_index: Option<u8>,
    /// REPROG_CONTROLS_V4 feature version (getFeatureId byte 7, 0 when the
    /// reply did not carry it). From version 5 the first raw XY report after
    /// a press is spurious (Solaar's MX Master 3S workaround).
    reprog_controls_version: u8,
    /// Whether ThumbWheel feature is available (0x2150)
    thumbwheel_supported: bool,
    /// ThumbWheel feature index (0x2150) - for thumb-wheel divert
    thumbwheel_feature_index: Option<u8>,
    /// Path to the hidraw device we connected to
    device_path: PathBuf,
    /// REPROG_CONTROLS_V4 inventory from the last `list_controls()` scan
    /// (connection-scoped; empty until scanned).
    controls: Vec<ControlInfo>,
    /// HID++ 1.0 error the receiver answered to our last request (`0x8F`),
    /// cleared by the next matched reply. 0x04 means the paired device's
    /// radio is parked (idle or on another host): see `link_parked()`.
    last_receiver_error: Option<u8>,
    /// Unit id from DEVICE_INFORMATION (0x0003): unique per physical device,
    /// the key for per-device config overrides (`devices.0xXXXXXXXX`).
    unit_id: Option<u32>,
    /// Main firmware versions (0x0003 getFwInfo), read once on first ask.
    firmware: Option<Vec<String>>,
    /// True once `divert_buttons` saw the gesture button (CID 0x00C3) in the
    /// REPROG_CONTROLS_V4 table (connection-scoped; read by GetCapabilities).
    gesture_button_seen: bool,
    /// The gesture button was diverted with raw XY on this connection. The
    /// raw XY change gate is written only to set it or to clear it, so a
    /// mouse that never had it sees exactly the divert bytes it always did.
    gesture_raw_xy_applied: bool,
}

/// Unit id from a `getDeviceInfo` reply (bytes 5..9, big-endian); zero means
/// the device reports none.
fn parse_unit_id(resp: &[u8]) -> Option<u32> {
    if resp.len() < 9 {
        return None;
    }
    let id = u32::from_be_bytes([resp[5], resp[6], resp[7], resp[8]]);
    (id != 0).then_some(id)
}

/// A main-firmware entity from DEVICE_INFORMATION (0x0003) getFwInfo
/// (fn 1) payload `[type, prefix(3), major, minor, build(2 BE), ..]` as
/// "RBM 27.00.B0015" (Solaar's notation); `None` for the bootloader (type 1),
/// hardware (2) and other entities. Layout read on an MX Master 4, which
/// reports two main entities, RBM 27.00.B0015 and RBM 27.03.B0019.
pub fn parse_firmware_entity(payload: &[u8]) -> Option<String> {
    if payload.len() < 8 || payload[0] & 0x0F != 0 {
        return None;
    }
    let prefix: String = payload[1..4]
        .iter()
        .filter(|b| b.is_ascii_alphanumeric())
        .map(|&b| b as char)
        .collect();
    let build = u16::from_be_bytes([payload[6], payload[7]]);
    let mut version = format!("{:02X}.{:02X}", payload[4], payload[5]);
    if build != 0 {
        version.push_str(&format!(".B{build:04X}"));
    }
    Some(if prefix.is_empty() { version } else { format!("{prefix} {version}") })
}

/// Device kind in a receiver pairing-information register reply (long
/// register 0xB5): Bolt answers sub 0x50+slot with the kind in the low
/// nibble of byte 5, Unifying answers sub 0x20+slot-1 with it in byte 11
/// (Solaar `device_pairing_information`). 1 = keyboard, 2 = mouse.
pub fn parse_pairing_kind(bolt: bool, reply: &[u8]) -> Option<u8> {
    let at = if bolt { 5 } else { 11 };
    (reply.len() > at && reply[2] == 0x83 && reply[3] == 0xB5).then(|| reply[at] & 0x0F)
}

/// One paired device in a receiver's pairing table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub slot: u8,
    /// HID++ 1.0 device kind: 1 keyboard, 2 mouse, 3 numpad, ...
    pub kind: u8,
    pub wpid: u16,
    pub name: String,
}

/// A slot's pairing information (long register 0xB5): (kind, wireless PID).
/// Bolt: sub 0x50+slot, kind in byte 5, WPID little-endian in bytes 6..7.
/// Unifying: sub 0x20+slot-1, WPID in bytes 7..8, kind in byte 11 (Solaar
/// `device_pairing_information`).
pub fn parse_pairing_info(bolt: bool, reply: &[u8]) -> Option<(u8, u16)> {
    let kind = parse_pairing_kind(bolt, reply)?;
    let wpid = if bolt {
        u16::from_le_bytes([*reply.get(6)?, *reply.get(7)?])
    } else {
        u16::from_be_bytes([*reply.get(7)?, *reply.get(8)?])
    };
    Some((kind, wpid))
}

/// A slot's code name (long register 0xB5). Bolt: sub 0x60+slot, length in
/// byte 6, name from byte 7; Unifying: sub 0x40+slot-1, length in byte 5,
/// name from byte 6 (Solaar `device_codename`).
pub fn parse_codename(bolt: bool, reply: &[u8]) -> Option<String> {
    if reply.len() < 7 || reply[2] != 0x83 || reply[3] != 0xB5 {
        return None;
    }
    let (len_at, from) = if bolt { (6, 7) } else { (5, 6) };
    let len = usize::from(*reply.get(len_at)?).min(14);
    let bytes = reply.get(from..from + len)?;
    let name: String = bytes.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
    (!name.trim().is_empty()).then(|| name.trim().to_string())
}

/// 0x1982 BACKLIGHT2 state, from getBacklightConfig (fn 0) and, when the
/// feature version has it, getBacklightInfo (fn 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacklightState {
    pub enabled: bool,
    /// Raw options byte (bits 3-4 = mode).
    pub options: u8,
    /// Capability byte: 0x08 Automatic, 0x10 temporary manual, 0x20 Manual.
    pub caps: u8,
    /// 1 Automatic (light sensor), 2 set by the keyboard's keys, 3 Manual.
    pub mode: u8,
    /// Level the config holds (what a Manual write keeps).
    pub stored_level: u8,
    /// Stay-on durations in 5 s units: hands away, hands near, on a cable.
    pub dho: u16,
    pub dhi: u16,
    pub dpow: u16,
    pub levels: u8,
    /// Level lit right now (fn 2), else the stored one.
    pub level: u8,
    /// fn 2 status: 0 off by software, 1 off at critical battery, 2 automatic,
    /// 3 automatic but the room is bright, 4 set by the keys, 5 manual.
    pub status: Option<u8>,
}

impl BacklightState {
    pub fn automatic_supported(&self) -> bool {
        self.caps & 0x08 != 0
    }

    /// The setBacklightConfig (fn 1) payload `[enabled, options, effect 0xFF
    /// (unchanged), level, dho, dhi, dpow]` (u16 little-endian). Mode 2
    /// cannot be written and goes back as Automatic; the level only counts
    /// in Manual, so other modes send 0 (Solaar).
    pub fn config_params(&self) -> [u8; 10] {
        let mode = if self.mode == 2 { 1 } else { self.mode };
        let options = (self.options & !0x18) | (mode << 3);
        let level = if mode == 3 { self.stored_level } else { 0 };
        let [ho0, ho1] = self.dho.to_le_bytes();
        let [hi0, hi1] = self.dhi.to_le_bytes();
        let [pw0, pw1] = self.dpow.to_le_bytes();
        [self.enabled as u8, options, 0xFF, level, ho0, ho1, hi0, hi1, pw0, pw1]
    }
}

/// Decode getBacklightConfig (`[enabled, options, caps, effects(2), level,
/// dho(2), dhi(2), dpow(2)]`, little-endian) plus the optional getBacklightInfo
/// (`[levels, live level, status, ..]`).
pub fn parse_backlight(config: &[u8], info: Option<&[u8]>) -> Option<BacklightState> {
    if config.len() < 12 {
        return None;
    }
    let stored_level = config[5];
    Some(BacklightState {
        enabled: config[0] != 0,
        options: config[1],
        caps: config[2],
        mode: (config[1] >> 3) & 0x03,
        stored_level,
        dho: u16::from_le_bytes([config[6], config[7]]),
        dhi: u16::from_le_bytes([config[8], config[9]]),
        dpow: u16::from_le_bytes([config[10], config[11]]),
        levels: info
            .and_then(|i| i.first().copied())
            .filter(|n| (2..=16).contains(n))
            .unwrap_or(8),
        level: info.and_then(|i| i.get(1).copied()).unwrap_or(stored_level),
        status: info.and_then(|i| i.get(2).copied()),
    })
}

/// Seconds to 0x1982 duration units (5 s, 1..=1440, i.e. 5 s to 2 h).
pub fn backlight_duration_units(seconds: u16) -> u16 {
    seconds.div_ceil(5).clamp(1, 1440)
}

/// One Easy-Switch slot from HOSTS_INFO (0x1815 getHostInfo): whether a
/// computer is paired there, how (bus type), and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSlot {
    /// 0x1815 status byte: 1 = a computer is paired in this slot.
    pub status: u8,
    /// 0x1815 bus type: 1 = USB receiver (Unifying/Bolt), 2 = Bluetooth...
    pub bus: u8,
    pub name: String,
}

impl HostSlot {
    pub fn paired(&self) -> bool {
        self.status == 1
    }
}

/// 0x1815 fn0 getFeatureInfo payload: (capabilities, host count, current
/// host). The count is byte 2: byte 1 is the descriptor capability mask,
/// which older code read as the count (its "e.g. 8" slots).
pub fn parse_hosts_info(payload: &[u8]) -> Option<(u8, u8, u8)> {
    Some((*payload.first()?, *payload.get(2)?, *payload.get(3)?))
}

/// 0x1815 fn1 getHostInfo payload: (status, bus type, name length).
pub fn parse_host_descriptor(payload: &[u8]) -> Option<(u8, u8, usize)> {
    Some((*payload.get(1)?, *payload.get(2)?, *payload.get(4)? as usize))
}

/// What getSensorDpiList (0x2201 fn 1) reports for sensor 0: the settable
/// range and its step, or the discrete values of a list-form device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpiCaps {
    pub min: u16,
    pub max: u16,
    /// DPI between settable values; 0 when the device lists discrete values.
    pub step: u16,
    /// The settable values of a list-form device (empty for a range).
    pub values: Vec<u16>,
    /// The sensor's factory DPI (getSensorDpi defaultDpi; 0 = not reported).
    pub default: u16,
}

impl DpiCaps {
    /// Parse the DPI words of a getSensorDpiList reply (the payload after
    /// the sensor index): big-endian values, a hyphen word `0xE000 | step`
    /// between the two ends of a range, `0x0000` ends the list.
    pub fn parse(words: &[u8]) -> Option<Self> {
        let mut values = Vec::new();
        let mut step = 0;
        for w in words.as_chunks::<2>().0 {
            let v = u16::from_be_bytes([w[0], w[1]]);
            if v == 0 {
                break;
            }
            if v >> 13 == 0b111 {
                step = v & 0x1FFF;
                continue;
            }
            values.push(v);
        }
        let (min, max) = (*values.iter().min()?, *values.iter().max()?);
        if step > 0 {
            values.clear();
        }
        Some(Self { min, max, step, values, default: 0 })
    }

    /// The settable DPI nearest to `dpi`.
    pub fn snap(&self, dpi: u16) -> u16 {
        let dpi = dpi.clamp(self.min, self.max);
        if self.step > 0 {
            let (min, step) = (u32::from(self.min), u32::from(self.step));
            let n = (u32::from(dpi) - min + step / 2) / step;
            let on_grid = (min + n * step).min(u32::from(self.max)) as u16;
            // the top of a range need not sit on the grid
            return if self.max - dpi < dpi.abs_diff(on_grid) { self.max } else { on_grid };
        }
        self.values.iter().copied().min_by_key(|v| v.abs_diff(dpi)).unwrap_or(dpi)
    }
}

/// getThumbwheelInfo reply (0x2150 fn 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbwheelInfo {
    /// Counts per revolution in native (HID) mode.
    pub native_resolution: u16,
    /// Counts per revolution while diverted to HID++ notifications.
    pub diverted_resolution: u16,
    pub default_direction: u8,
    pub capabilities: u8,
}

impl ThumbwheelInfo {
    /// From the reply params: nativeResolution (u16 BE), divertedResolution
    /// (u16 BE), defaultDirection, capabilities.
    pub fn parse(params: &[u8]) -> Option<Self> {
        let p = params.get(..6)?;
        Some(Self {
            native_resolution: u16::from_be_bytes([p[0], p[1]]),
            diverted_resolution: u16::from_be_bytes([p[2], p[3]]),
            default_direction: p[4],
            capabilities: p[5],
        })
    }
}

/// The Haptic Sense Panel's press force (0x19C0 button 0): raw sensor units,
/// higher = firmer. `changeable` is capability bit 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForceSense {
    pub changeable: bool,
    pub min: u16,
    pub max: u16,
    pub default: u16,
    pub current: u16,
}

impl ForceSense {
    /// From the getButtonInfo payload (caps, default, max, min) and the
    /// getButtonConfig payload (current), all big-endian u16.
    pub fn parse(info: &[u8], current: &[u8]) -> Option<Self> {
        let word = |b: &[u8], i: usize| Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]));
        let (min, max) = (word(info, 6)?, word(info, 4)?);
        if max <= min {
            return None;
        }
        Some(Self {
            changeable: word(info, 0)? & 0x0001 != 0,
            default: word(info, 2)?,
            max,
            min,
            current: word(current, 0)?,
        })
    }

    /// The raw value `pct` percent of the way from min to max.
    pub fn at_percent(&self, pct: u8) -> u16 {
        let span = u32::from(self.max - self.min);
        (u32::from(self.min) + span * u32::from(pct.min(100)) / 100) as u16
    }

    /// Where `raw` sits in the range, in percent.
    pub fn percent_of(&self, raw: u16) -> u8 {
        let span = u32::from(self.max - self.min);
        ((u32::from(raw.clamp(self.min, self.max) - self.min) * 100 + span / 2) / span) as u8
    }
}

/// Receiver error "connection request failed": the device is paired but not
/// linked right now (radio parked after idling, or switched to another host).
pub const RECEIVER_ERR_CONNECT_FAIL: u8 = 0x04;

/// HID++ 1.0 receiver error (`0x8F`) answering one of our requests. The
/// receiver speaks for a paired device that cannot answer; the code sits at
/// byte 5 (0x04 connection failed, 0x09 resource error, ...).
/// The software id for our next request, from [`ROTATING_SOFTWARE_IDS`] in
/// turn. Requests in flight at the same time on the same device (the battery
/// poll and a reconnect's feature discovery on another handle, the kernel's
/// own, or another tool's) then never take each other's replies: a ROOT
/// getFeature reply does not say which feature it answers.
fn next_software_id() -> u8 {
    static NEXT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    software_id_for(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// 2..=13. Never used: 0 marks device notifications, 1 is the wake ping's
/// (and the kernel's hid-logitech-hidpp driver's), 0x0E our haptic play's,
/// 0x0F firmware's. A getFeature reply does not say which request it
/// answers, so a reply that arrives late, or one meant for another program
/// on the same hidraw node, is taken by the next request with the same id:
/// the longer the rotation, the smaller that window.
const ROTATING_SOFTWARE_IDS: [u8; 12] = [0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D];

fn software_id_for(counter: u8) -> u8 {
    ROTATING_SOFTWARE_IDS[usize::from(counter) % ROTATING_SOFTWARE_IDS.len()]
}

/// Whether `response` is the reply to our request: a HID++ report from our
/// device index echoing the feature index and the function/software-id byte.
fn is_reply_to(response: &[u8], device_index: u8, feature_index: u8, fn_sw: u8) -> bool {
    response.len() >= 4
        && (response[0] == report_type::SHORT || response[0] == report_type::LONG)
        && response[1] == device_index
        && response[2] == feature_index
        && response[3] == fn_sw
}

/// HID++ 2.0 error code "busy": the device could not take the request now.
const HIDPP_ERR_BUSY: u8 = 0x08;

/// Pause before the one retry of a request the device answered Busy.
const BUSY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(20);

/// Run `attempt` once more after `delay` when it failed with HID++ error Busy.
/// `attempt` yields the reply, or the HID++ 2.0 error code it got (`None` for
/// a timeout or any other failure).
fn retry_once_if_busy(
    delay: std::time::Duration,
    mut attempt: impl FnMut() -> Result<Vec<u8>, Option<u8>>,
) -> Option<Vec<u8>> {
    match attempt() {
        Err(Some(HIDPP_ERR_BUSY)) => {
            tracing::debug!("HID++ device busy; retrying the request once");
            std::thread::sleep(delay);
            attempt().ok()
        }
        result => result.ok(),
    }
}

/// Extra tries for a write that fails with EPIPE, which a hidraw write can do
/// right after a receiver or device wake before the link is fully up.
const EPIPE_RETRIES: u32 = 3;
const EPIPE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// Write one HID++ report, trying again up to [`EPIPE_RETRIES`] times with
/// `delay` in between when the write fails with EPIPE. Other errors, and the
/// last EPIPE, are returned as they are.
fn write_report(device: &mut impl Write, report: &[u8], delay: std::time::Duration) -> std::io::Result<()> {
    let mut retries = 0;
    loop {
        match device.write_all(report) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe && retries < EPIPE_RETRIES => {
                retries += 1;
                tracing::debug!(retries, "HID++ write hit EPIPE; trying again");
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
}

/// Whether an error report (HID++ 2.0 `0xFF` or receiver `0x8F`) answers the
/// request with this feature index and function/software-id byte: both echo
/// them. Every hidraw fd sees every report, so another program's failed
/// request to the same device must not end ours.
fn answers_request(response: &[u8], feature_index: u8, fn_sw: u8) -> bool {
    response.len() >= 5 && response[3] == feature_index && response[4] == fn_sw
}

fn receiver_error_code(response: &[u8], device_index: u8) -> Option<u8> {
    if response.len() >= 6
        && (response[0] == report_type::SHORT || response[0] == report_type::LONG)
        && response[1] == device_index
        && response[2] == 0x8F
    {
        Some(response[5])
    } else {
        None
    }
}

/// UNIFIED_BATTERY (0x1004) percent: the reported state of charge, or an
/// estimate from the level flags (critical 0x01, low 0x02, good 0x04, full
/// 0x08) for firmware that reports levels only.
fn unified_battery_percent(state_of_charge: u8, level_flags: u8) -> u8 {
    if state_of_charge > 0 {
        return state_of_charge;
    }
    if level_flags & 0x08 != 0 {
        90
    } else if level_flags & 0x04 != 0 {
        55
    } else if level_flags & 0x02 != 0 {
        20
    } else if level_flags & 0x01 != 0 {
        5
    } else {
        0
    }
}

/// UNIFIED_BATTERY (0x1004) getStatus payload `[soc, level, status,
/// external power]` (HID++ byte 4 on): (percent, charging). The charging
/// status is payload[2], the byte the battery event carries too; payload[3]
/// only says whether a cable is in (captured MX Keys S: `64 08 03 01` =
/// 100 %, full, on USB power, not charging).
pub fn decode_unified_status(payload: &[u8]) -> Option<(u8, bool)> {
    let (soc, level, status) = (*payload.first()?, *payload.get(1)?, *payload.get(2)?);
    let charging = super::notifications::battery_status_label(status) == "charging";
    Some((unified_battery_percent(soc, level), charging))
}

trait ButtonDivertIo {
    fn short_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>>;
    fn long_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>>;
}

impl ButtonDivertIo for HidppDevice {
    fn short_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>> {
        self.hidpp_request(feature_index, function, params)
    }

    fn long_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>> {
        self.hidpp_long_request(feature_index, function, params)
    }
}

/// Pause before the second getFeatureId of a slot that did not answer.
const FEATURE_ID_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// IFeatureSet getFeatureId (function 1) for slot `index`, asked once more
/// after `retry_delay` when the first request goes unanswered. A reconnect
/// right after the radio wakes (the #102 re-divert path) races the mouse
/// coming up, and one unanswered slot used to leave a hole in the feature
/// table for the whole connection: with 0x19B0 missing the daemon believed
/// the mouse had no haptics until the next reconnect. A slot that stays
/// silent is logged and skipped as before.
fn feature_id_reply_with_io(
    io: &mut impl ButtonDivertIo,
    feature_set_index: u8,
    index: u8,
    retry_delay: std::time::Duration,
) -> Option<Vec<u8>> {
    if let Some(resp) = io.short_request(feature_set_index, 0x01, &[index, 0, 0]) {
        return Some(resp);
    }
    std::thread::sleep(retry_delay);
    let resp = io.short_request(feature_set_index, 0x01, &[index, 0, 0]);
    if resp.is_none() {
        tracing::warn!(index, "getFeatureId unanswered twice; feature slot skipped");
    }
    resp
}

/// The slots of a feature table whose IFeatureSet getCount answered `count`.
/// The count leaves out the root feature in slot 0, so the last feature sits
/// in slot `count` itself.
fn feature_slots(count: u8) -> std::ops::RangeInclusive<u8> {
    0..=count
}

/// One read of the device's feature table: `(slot, getFeatureId reply)` for
/// every slot that answered. `count` is the device's getCount answer.
fn feature_replies_with_io(
    io: &mut impl ButtonDivertIo,
    feature_set_index: u8,
    count: u8,
    retry_delay: std::time::Duration,
) -> Vec<(u8, Vec<u8>)> {
    feature_slots(count)
        .filter_map(|slot| {
            let resp = feature_id_reply_with_io(io, feature_set_index, slot, retry_delay)?;
            (resp.len() >= 6).then_some((slot, resp))
        })
        .collect()
}

/// The first feature a table read lists in two slots: `(feature id, first
/// slot, second slot)`. A device lists each feature once, so a repeat means
/// replies meant for another HID++ client on the same node (Solaar, a second
/// daemon, a test run) were taken for ours: every process on a hidraw node
/// sees every reply. A table built from such a read sends later requests to
/// the wrong feature index.
fn duplicate_feature(replies: &[(u8, Vec<u8>)]) -> Option<(u16, u8, u8)> {
    let mut seen: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
    for (slot, resp) in replies {
        let feature_id = u16::from_be_bytes([resp[4], resp[5]]);
        if let Some(first) = seen.insert(feature_id, *slot) {
            return Some((feature_id, first, *slot));
        }
    }
    None
}

/// The device's feature table, read a second time when the first read lists
/// a feature twice. `None` when the second read lists one twice as well and
/// differs from the first: the caller then leaves this connection attempt,
/// and whatever it held before stays in use.
///
/// Stray replies do not land in the same slots twice, so two reads that agree
/// slot for slot are what the device itself lists, and that table is used as
/// it was before this check existed.
fn consistent_feature_replies_with_io(
    io: &mut impl ButtonDivertIo,
    feature_set_index: u8,
    count: u8,
    retry_delay: std::time::Duration,
) -> Option<Vec<(u8, Vec<u8>)>> {
    let first_read = feature_replies_with_io(io, feature_set_index, count, retry_delay);
    let Some((feature_id, first, second)) = duplicate_feature(&first_read) else {
        return Some(first_read);
    };
    tracing::warn!(
        feature_id = format!("0x{:04X}", feature_id),
        first,
        second,
        "Feature table lists one feature in two slots (another HID++ client on this device?); reading it again"
    );
    let replies = feature_replies_with_io(io, feature_set_index, count, retry_delay);
    let Some((feature_id, first, second)) = duplicate_feature(&replies) else {
        return Some(replies);
    };
    let same_table = replies.len() == first_read.len()
        && replies.iter().zip(&first_read).all(|((slot, resp), (first_slot, first_resp))| {
            slot == first_slot && resp[4..6] == first_resp[4..6]
        });
    if same_table {
        tracing::warn!(
            feature_id = format!("0x{:04X}", feature_id),
            first,
            second,
            "Both reads of the feature table agree; the device lists this feature twice, using its table as read"
        );
        return Some(replies);
    }
    tracing::error!(
        feature_id = format!("0x{:04X}", feature_id),
        first,
        second,
        "Feature table is still inconsistent; not connecting on this attempt, the previous state stays in use"
    );
    None
}

fn set_button_diverts_with_io(
    io: &mut impl ButtonDivertIo,
    feature_index: u8,
    cids: &[u16],
    divert: bool,
) -> Vec<u16> {
    let requested: HashSet<u16> = cids.iter().copied().collect();
    if requested.is_empty() {
        return Vec::new();
    }

    let count = match io.short_request(feature_index, 0x00, &[]) {
        Some(resp) if resp.len() >= 5 => resp[4],
        _ => return Vec::new(),
    };
    let divert_flags: u8 = if divert { 0x03 } else { 0x02 };
    let mut diverted = Vec::new();

    for index in 0..count {
        let resp = match io.short_request(feature_index, 0x01, &[index, 0, 0]) {
            Some(response) if response.len() >= 9 => response,
            _ => continue,
        };
        let cid = ((resp[4] as u16) << 8) | (resp[5] as u16);
        let divertable = (resp[8] & 0x20) != 0;
        if !requested.contains(&cid) || !divertable {
            continue;
        }

        let params = [
            (cid >> 8) as u8,
            (cid & 0xFF) as u8,
            divert_flags,
            0x00,
            0x00,
        ];
        if let Some(resp) = io.long_request(feature_index, 0x03, &params) {
            tracing::info!(
                cid = format!("0x{:04X}", cid),
                divert,
                response = format!("{:02X?}", &resp[4..resp.len().min(9)]),
                "Button divert updated"
            );
            diverted.push(cid);
        }
    }

    diverted
}

/// Enumerate every control with one REPROG_CONTROLS_V4 scan (getCount, then
/// getCidInfo per index). Replies that fail to decode are skipped.
fn list_controls_with_io(io: &mut impl ButtonDivertIo, feature_index: u8) -> Vec<ControlInfo> {
    let count = match io.short_request(feature_index, 0x00, &[]) {
        Some(resp) if resp.len() >= 5 => resp[4],
        _ => return Vec::new(),
    };
    (0..count)
        .filter_map(|index| {
            io.short_request(feature_index, 0x01, &[index, 0, 0])
                .and_then(|resp| ControlInfo::from_report(&resp))
        })
        .collect()
}

impl HidppDevice {
    /// Find a Logitech hidraw device suitable for HID++ communication
    ///
    /// Scans /sys/class/hidraw/ for Logitech devices and returns ALL candidates
    /// for HID++ communication (prefers interface 2).
    fn find_all_devices() -> Vec<(PathBuf, ConnectionType)> {
        let hidraw_dir = super::hidraw_class_dir();
        if !hidraw_dir.exists() {
            tracing::debug!("/sys/class/hidraw not found");
            return Vec::new();
        }

        let mut candidates: Vec<(PathBuf, String, ConnectionType)> = Vec::new();

        let entries = match std::fs::read_dir(&hidraw_dir) {
            Ok(e) => e,
            Err(e) => {
                tracing::debug!(error = %e, "Failed to read /sys/class/hidraw");
                return Vec::new();
            }
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let uevent_path = path.join("device/uevent");

            if let Ok(uevent) = std::fs::read_to_string(&uevent_path) {
                // MX Keypad has its own worker and must not receive mouse writes.
                if mx_keypad::matches_device(&uevent) { continue; }
                // Check for Logitech vendor ID (046D)
                if !uevent.contains("046D") && !uevent.contains("046d") {
                    continue;
                }

                // HID++ lives on the vendor-specific HID interface (input2 on
                // both Bolt and Unifying receivers; sometimes input1 on direct
                // USB / Bluetooth). Receiver hidraw nodes for input0/input1 are
                // boot mouse / consumer interfaces, pinging them never works
                // and just stalls the receiver firmware for the timeout window
                // (200ms × 6 device indices = 1.2s wasted per non-HID++ node).
                let is_input2 = uevent.contains("input2");

                // Determine the HID bus type from the uevent's HID_ID field
                // BEFORE mapping the product ID to a connection type. The MX
                // Master 4 (0xB034) and MX Master 3S share their direct-mode PID
                // across BOTH USB and Bluetooth, so the PID alone cannot
                // disambiguate the transport: only the HID bus id can
                // (0003 = USB, 0005 = Bluetooth). Checking Bluetooth first
                // keeps a 0xB034 mouse on Bluetooth from misclassifying as USB.
                let is_bluetooth = uevent.contains("HID_ID=0005");

                let connection_type = if uevent.contains("C548") || uevent.contains("c548") {
                    if !is_input2 { continue; }
                    ConnectionType::Bolt
                } else if uevent.contains("C52B") || uevent.contains("c52b") {
                    if !is_input2 { continue; }
                    ConnectionType::Unifying
                } else if is_bluetooth {
                    // Direct Bluetooth: the kernel exposes a virtual uhid device
                    // whose uevent has no inputN interface marker. Any direct PID
                    // (B034/3S/B042/...) reports Bluetooth here, never USB.
                    ConnectionType::Bluetooth
                } else if uevent.contains("B034") || uevent.contains("b034") {
                    // Direct USB exposes HID++ on a single interface; accept any.
                    ConnectionType::Usb
                } else if is_input2 {
                    ConnectionType::Bluetooth
                } else {
                    continue;
                };

                let descriptor = crate::device_descriptor::lookup_from_uevent(&uevent);
                if let Some(name) = path.file_name() {
                    let dev_path = PathBuf::from("/dev").join(name);
                    tracing::debug!(
                        path = %dev_path.display(),
                        model = descriptor.model,
                        connection = %connection_type,
                        "Classified Logitech HID++ candidate"
                    );
                    candidates.push((dev_path, uevent, connection_type));
                }
            }
        }

        // Sort: interface 2 devices first (preferred for HID++)
        candidates.sort_by(|a, b| {
            let a_is_input2 = a.1.contains("input2");
            let b_is_input2 = b.1.contains("input2");
            b_is_input2.cmp(&a_is_input2)
        });

        // Log all candidates
        for (dev_path, uevent, conn_type) in &candidates {
            let is_input2 = uevent.contains("input2");
            tracing::debug!(
                path = %dev_path.display(),
                connection = %conn_type,
                is_input2,
                "Found Logitech HID++ candidate"
            );
        }

        candidates.into_iter().map(|(path, _, conn_type)| (path, conn_type)).collect()
    }

    /// Attempt to open and initialize an MX Master 4 device
    ///
    /// Returns None if no compatible device is found.
    /// This is NOT an error - haptics are optional.
    ///
    /// Uses direct hidraw access instead of hidapi for more reliable
    /// device communication (same approach as the battery module).
    ///
    /// Tries ALL candidate devices until one validates HID++ 2.0.
    /// This handles setups with multiple Logitech receivers (e.g., MX Master 4
    /// on one Bolt receiver, Keys S on another).
    pub fn open() -> Option<Self> {
        let candidates = Self::find_all_devices();

        if candidates.is_empty() {
            tracing::debug!("No Logitech HID++ devices found");
            return None;
        }

        tracing::debug!(count = candidates.len(), "Trying HID++ device candidates");

        'candidates: for (device_path, connection_type) in candidates {
            // Determine device indices to try based on connection type
            // Bolt receivers can have the mouse on any slot (1-6), so try them all
            let indices_to_try: Vec<u8> = match connection_type {
                ConnectionType::Usb => vec![0xFF],
                ConnectionType::Bolt => vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06],
                ConnectionType::Unifying => vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06],
                ConnectionType::Bluetooth => vec![0xFF],
            };

            // Open the device with read/write and non-blocking
            let device = match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&device_path)
            {
                Ok(f) => f,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        tracing::warn!(
                            path = %device_path.display(),
                            "Permission denied opening hidraw device. Node should be root:input \
                             mode 0660; this daemon's user must be in the 'input' group. Run \
                             'sudo usermod -aG input $USER' then REBOOT (or log out and back in) \
                             so the systemd --user manager inherits the group, a session that \
                             predates the group change cannot access the device (issue #52)."
                        );
                    } else {
                        tracing::debug!(
                            path = %device_path.display(),
                            error = %e,
                            "Failed to open hidraw device"
                        );
                    }
                    continue; // Try next candidate
                }
            };

            // First pass: short ping per slot. If nothing answers on this
            // candidate, the receiver may be in deep-sleep (post-suspend, or
            // mouse idle on its radio). Send a wake stimulus and retry once
            // before giving up, the previous "replug to make it work"
            // symptom was a sleeping receiver that never got woken.
            let mut woke_attempted = false;
            let mut pass = 0u8;

            'pass_loop: loop {
            for device_index in &indices_to_try {
                // Clone the file handle for each index attempt (reuse same fd)
                let device_clone = match device.try_clone() {
                    Ok(d) => d,
                    Err(_) => continue,
                };

                let mut hidpp = Self {
                    device: device_clone,
                    device_index: *device_index,
                    connection_type,
                    feature_table: std::collections::HashMap::new(),
                    haptic_supported: false,
                    haptic_feature_index: None,
                    mx4_haptic_supported: false,
                    mx4_haptic_feature_index: None,
                    dpi_supported: false,
                    dpi_feature_index: None,
                    dpi_caps: None,
                    smartshift_supported: false,
                    smartshift_feature_index: None,
                    smartshift_is_enhanced: false,
                    battery_supported: false,
                    battery_feature_index: None,
                    is_unified_battery: false,
                    reprog_controls_supported: false,
                    reprog_controls_version: 0,
                    reprog_controls_feature_index: None,
                    thumbwheel_supported: false,
                    thumbwheel_feature_index: None,
                    controls: Vec::new(),
                    last_receiver_error: None,
                    unit_id: None,
                    firmware: None,
                    gesture_button_seen: false,
            gesture_raw_xy_applied: false,
                    device_path: device_path.clone(),
                };

                // Try HID++ validation, uses fast 200ms timeout per slot.
                // Responsive devices reply within ~20ms; empty slots never reply.
                // No retry/sleep: the first ping already wakes the radio, and a
                // second attempt just adds latency that can stall the receiver.
                let validated = hidpp.validate_hidpp20();

                if !validated {
                    tracing::debug!(
                        path = %device_path.display(),
                        device_index,
                        connection = %connection_type,
                        "Device index does not support HID++ 2.0"
                    );
                    continue; // Try next device index
                }

                // Enumerate features and check for haptic support
                if !hidpp.enumerate_features() {
                    continue;
                }

                // Skip devices that aren't a mouse
                // Use DPI support (0x2201) as the filter - only mice have DPI,
                // keyboards (e.g. Keys MX S) have reprog_controls but never DPI
                if !hidpp.dpi_supported {
                    tracing::debug!(
                        path = %device_path.display(),
                        device_index,
                        "Device is HID++ 2.0 but has no DPI (not a mouse), trying next"
                    );
                    continue;
                }

                hidpp.read_unit_id();
                tracing::info!(
                    path = %device_path.display(),
                    device_index,
                    connection = %connection_type,
                    unit_id = hidpp.unit_id.map(|u| format!("0x{:08X}", u)).unwrap_or_default(),
                    haptic_supported = hidpp.haptic_supported,
                    mx4_haptic_supported = hidpp.mx4_haptic_supported,
                    reprog_controls = hidpp.reprog_controls_supported,
                    pass,
                    "Connected to MX Master 4 via hidraw"
                );

                return Some(hidpp);
            }

            // No slot answered on this pass. If we haven't tried to wake the
            // receiver yet, send a long ping (which the radio firmware tends
            // to use as a wake-up signal) and retry the slot scan once.
            if !woke_attempted && matches!(connection_type, ConnectionType::Bolt | ConnectionType::Unifying) {
                woke_attempted = true;
                pass = 1;
                tracing::debug!(
                    path = %device_path.display(),
                    "No slots responded, sending wake ping and retrying once"
                );
                if let Ok(mut wake_fd) = device.try_clone() {
                    // Broadcast ping on slot 0xFF, receivers route this
                    // to all paired devices and start their radios.
                    let mut wake = [0u8; 7];
                    wake[0] = report_type::SHORT;
                    wake[1] = 0xFF;
                    wake[2] = 0x00; // IRoot
                    wake[3] = (0x01 << 4) | SOFTWARE_ID; // ping
                    wake[6] = 0xAA;
                    let _ = wake_fd.write_all(&wake);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
                continue 'pass_loop;
            }
            break 'pass_loop;
            }
            // Try next candidate device (path).
            let _ = (); // satisfy clippy on empty body when 'pass_loop breaks
            continue 'candidates;
        }

        tracing::debug!("No valid HID++ 2.0 device found among candidates");
        None
    }

    /// Device index of the first KEYBOARD paired to the receiver at
    /// `device_path`, read from the receiver's own pairing table.
    ///
    /// Sends the HID++ 1.0 "fake device arrival" sequence (enable wireless
    /// notifications on register 0x00, re-announce via register 0x02) and
    /// parses the 0x41 connection notifications it triggers. The receiver
    /// answers without a device radio round-trip, so this finds a keyboard
    /// even while it is deep-asleep - the state every ping-based scan misses.
    pub fn find_keyboard_index_on_receiver(device_path: &std::path::Path) -> Option<u8> {
        let mut device = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(device_path)
            .ok()?;

        device
            .write_all(&[0x10, 0xFF, 0x80, 0x00, 0x00, 0x01, 0x00])
            .ok()?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        device
            .write_all(&[0x10, 0xFF, 0x80, 0x02, 0x02, 0x00, 0x00])
            .ok()?;

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let fd = device.as_raw_fd();
        let mut buf = [0u8; 32];
        while wait_readable(fd, deadline) {
            let n = match device.read(&mut buf) {
                Ok(n) => n,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => break,
            };
            // 0x41 connection notification: byte 1 = device index, byte 4 low
            // nibble = device kind (0x01 = keyboard).
            if n >= 5 && buf[0] == 0x10 && buf[2] == 0x41 {
                tracing::debug!(
                    path = %device_path.display(),
                    device_index = buf[1],
                    kind = buf[4] & 0x0F,
                    "Fake-arrival notification"
                );
                if buf[4] & 0x0F == 0x01 {
                    return Some(buf[1]);
                }
            }
        }
        tracing::debug!(path = %device_path.display(), "Fake-arrival: no keyboard announced");
        None
    }

    /// Whether any connected receiver has a keyboard in its pairing table.
    ///
    /// Presence, not reachability: stays true while the keyboard's radio
    /// sleeps, which is exactly when `open_keyboard` cannot validate it.
    /// Direct-Bluetooth keyboards are not covered (they validate normally).
    pub fn any_paired_keyboard() -> bool {
        Self::find_paired_keyboard().is_some()
    }

    /// The receiver hidraw node and slot holding a paired keyboard, from the
    /// receivers' pairing tables (answers while the keyboard sleeps).
    /// Receiver node and slot of a paired keyboard, read PASSIVELY from the
    /// receivers' pairing-information registers (long register 0xB5, see
    /// `parse_pairing_kind`). The receiver answers for sleeping devices too,
    /// and unlike fake-arrival it sends no 0x41 notices, each of which would
    /// flag a divert refresh on the mouse. Verified on two Bolt receivers
    /// (2026-09-24): slot 1 `11 ff 83 b5 51 01 78 b3 ..` = keyboard WPID
    /// B378 (MX Keys S), empty slots answer `10 ff 8f 83 b5 08 00` at once.
    pub fn find_paired_keyboard_passive() -> Option<(PathBuf, u8)> {
        Self::find_all_devices().into_iter().find_map(|(path, ct)| {
            let bolt = match ct {
                ConnectionType::Bolt => true,
                ConnectionType::Unifying => false,
                _ => return None,
            };
            Self::pairing_table_keyboard(&path, bolt).map(|slot| (path, slot))
        })
    }

    fn pairing_table_keyboard(device_path: &std::path::Path, bolt: bool) -> Option<u8> {
        let mut device = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(device_path)
            .ok()?;
        let fd = device.as_raw_fd();
        let mut buf = [0u8; 32];
        for slot in 1..=6u8 {
            let sub = if bolt { 0x50 + slot } else { 0x20 + slot - 1 };
            device.write_all(&[0x10, 0xFF, 0x83, 0xB5, sub, 0x00, 0x00]).ok()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
            let mut answered = false;
            while wait_readable(fd, deadline) {
                let n = match device.read(&mut buf) {
                    Ok(n) => n,
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(_) => return None,
                };
                let reply = &buf[..n];
                if n < 5 || reply[1] != 0xFF {
                    continue;
                }
                if reply[2] == 0x8F && reply[3] == 0x83 {
                    answered = true; // empty slot
                    break;
                }
                if reply[2] == 0x83 && reply[3] == 0xB5 && reply[4] == sub {
                    if parse_pairing_kind(bolt, reply) == Some(0x01) {
                        return Some(slot);
                    }
                    answered = true;
                    break;
                }
            }
            if !answered {
                // This receiver does not answer register reads: callers
                // fall back to fake-arrival.
                return None;
            }
        }
        None
    }

    /// Every Bolt and Unifying receiver with its paired devices, read
    /// passively from the pairing registers (answers for sleeping devices,
    /// sends no connection notices). A receiver that does not answer
    /// register reads is listed without devices.
    pub fn list_receivers() -> Vec<(PathBuf, bool, Vec<PairedDevice>)> {
        Self::find_all_devices()
            .into_iter()
            .filter_map(|(path, ct)| {
                let bolt = match ct {
                    ConnectionType::Bolt => true,
                    ConnectionType::Unifying => false,
                    _ => return None,
                };
                let devices = Self::pairing_table(&path, bolt).unwrap_or_default();
                Some((path, bolt, devices))
            })
            .collect()
    }

    /// One long-register 0xB5 read: the reply for `sub`, `Some(None)` for an
    /// empty slot (error 0x8F), `None` when the receiver does not answer.
    fn read_receiver_info(device: &mut std::fs::File, sub: u8, param: u8) -> Option<Option<Vec<u8>>> {
        let fd = device.as_raw_fd();
        device.write_all(&[0x10, 0xFF, 0x83, 0xB5, sub, param, 0x00]).ok()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        let mut buf = [0u8; 32];
        while wait_readable(fd, deadline) {
            let n = match device.read(&mut buf) {
                Ok(n) => n,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => return None,
            };
            let reply = &buf[..n];
            if n < 5 || reply[1] != 0xFF {
                continue;
            }
            if reply[2] == 0x8F && reply[3] == 0x83 && reply[4] == 0xB5 {
                return Some(None);
            }
            if reply[2] == 0x83 && reply[3] == 0xB5 && reply[4] == sub {
                return Some(Some(reply.to_vec()));
            }
        }
        None
    }

    fn pairing_table(device_path: &std::path::Path, bolt: bool) -> Option<Vec<PairedDevice>> {
        let mut device = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(device_path)
            .ok()?;
        let mut out = Vec::new();
        for slot in 1..=6u8 {
            let info_sub = if bolt { 0x50 + slot } else { 0x20 + slot - 1 };
            let Some(info) = Self::read_receiver_info(&mut device, info_sub, 0x00)? else { continue };
            let Some((kind, wpid)) = parse_pairing_info(bolt, &info) else { continue };
            // Bolt answers the name read only with part 1 asked for (verified
            // on hardware: "MX Master 4", "MX KEYS S"); Unifying takes none.
            let (name_sub, part) = if bolt { (0x60 + slot, 0x01) } else { (0x40 + slot - 1, 0x00) };
            let name = Self::read_receiver_info(&mut device, name_sub, part)
                .flatten()
                .and_then(|r| parse_codename(bolt, &r))
                .unwrap_or_default();
            out.push(PairedDevice { slot, kind, wpid, name });
        }
        Some(out)
    }

    pub fn find_paired_keyboard() -> Option<(PathBuf, u8)> {
        Self::find_all_devices()
            .into_iter()
            .filter(|(_, ct)| matches!(ct, ConnectionType::Bolt | ConnectionType::Unifying))
            .find_map(|(path, _)| Self::find_keyboard_index_on_receiver(&path).map(|idx| (path, idx)))
    }

    /// Open the first HID++ 2.0 KEYBOARD (MX Keys S and friends).
    ///
    /// BETA / additive: this mirrors [`Self::open`] but accepts a keyboard
    /// instead of a mouse, and is the ONLY entry point that does so. The mouse
    /// `open()` path filters on DPI support (0x2201); keyboards never report
    /// DPI, so here a keyboard is a validated HID++ 2.0 device that has NO DPI
    /// but does expose a battery feature (every MX keyboard does). It is a
    /// completely separate function, so the existing mouse path is unchanged.
    ///
    /// Returns `None` when no compatible keyboard is found. Conservative by
    /// construction: it only READS during discovery (ping + feature enumerate).
    ///
    /// LIMITATION: HID++ validation needs the keyboard's radio awake, and an
    /// idle MX Keys parks its radio within seconds and ignores pings until a
    /// key press wakes it. Use [`Self::any_paired_keyboard`] for presence.
    pub fn open_keyboard() -> Option<Self> {
        let candidates = Self::find_all_devices();
        if candidates.is_empty() {
            tracing::debug!("No Logitech HID++ devices found (keyboard scan)");
            return None;
        }

        for (device_path, connection_type) in candidates {
            let mut designated: Option<u8> = None;
            let indices_to_try: Vec<u8> = match connection_type {
                ConnectionType::Usb => vec![0xFF],
                ConnectionType::Bluetooth => vec![0xFF],
                ConnectionType::Bolt | ConnectionType::Unifying => {
                    // Ask the receiver's pairing table which slot holds a
                    // keyboard (answers even while the keyboard sleeps) and
                    // probe that slot first; keep the exhaustive scan as
                    // fallback for receivers that ignore fake-arrival.
                    let mut order: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
                    if let Some(kb) = Self::find_keyboard_index_on_receiver(&device_path) {
                        designated = Some(kb);
                        order.retain(|i| *i != kb);
                        order.insert(0, kb);
                    }
                    order
                }
            };

            let device = match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&device_path)
            {
                Ok(f) => f,
                Err(e) => {
                    tracing::debug!(path = %device_path.display(), error = %e, "Failed to open hidraw (keyboard scan)");
                    continue;
                }
            };

            for device_index in &indices_to_try {
                let device_clone = match device.try_clone() {
                    Ok(d) => d,
                    Err(_) => continue,
                };

                let mut hidpp = Self {
                    device: device_clone,
                    device_index: *device_index,
                    connection_type,
                    feature_table: std::collections::HashMap::new(),
                    haptic_supported: false,
                    haptic_feature_index: None,
                    mx4_haptic_supported: false,
                    mx4_haptic_feature_index: None,
                    dpi_supported: false,
                    dpi_feature_index: None,
                    dpi_caps: None,
                    smartshift_supported: false,
                    smartshift_feature_index: None,
                    smartshift_is_enhanced: false,
                    battery_supported: false,
                    battery_feature_index: None,
                    is_unified_battery: false,
                    reprog_controls_supported: false,
                    reprog_controls_version: 0,
                    reprog_controls_feature_index: None,
                    thumbwheel_supported: false,
                    thumbwheel_feature_index: None,
                    controls: Vec::new(),
                    last_receiver_error: None,
                    unit_id: None,
                    firmware: None,
                    gesture_button_seen: false,
            gesture_raw_xy_applied: false,
                    device_path: device_path.clone(),
                };

                // The pairing-table-designated keyboard slot gets a 1s budget:
                // a dozing keyboard re-establishes its radio link before its
                // first answer (hundreds of ms), and concurrent receiver
                // traffic stretches that further. Speculative slots keep the
                // fast budget so empty receivers stay cheap to scan.
                let attempts = if designated == Some(*device_index) { 100 } else { 20 };
                if !hidpp.validate_hidpp20_with_attempts(attempts) {
                    continue;
                }

                if !hidpp.enumerate_features() {
                    continue;
                }

                // Keyboard signature: HID++ 2.0, battery present, NO DPI sensor.
                // (Mice report DPI 0x2201; keyboards never do, same heuristic the
                // mouse `open()` uses to skip keyboards, inverted here.)
                if hidpp.dpi_supported {
                    tracing::debug!(
                        path = %device_path.display(),
                        device_index,
                        "HID++ device has DPI (a mouse) - not a keyboard, skipping"
                    );
                    continue;
                }
                if !hidpp.battery_supported {
                    continue;
                }

                tracing::info!(
                    path = %device_path.display(),
                    device_index,
                    connection = %connection_type,
                    backlight = hidpp.feature_table.contains_key(&features::BACKLIGHT2),
                    reprog_controls = hidpp.reprog_controls_supported,
                    "Connected to HID++ keyboard (BETA)"
                );

                return Some(hidpp);
            }
        }

        tracing::debug!("No HID++ keyboard found among candidates");
        None
    }

    /// Drain any pending data from the device buffer
    ///
    /// This prevents reading stale responses from previous requests.
    fn drain_buffer(&mut self) {
        let mut drain_buf = [0u8; 64];
        loop {
            match self.device.read(&mut drain_buf) {
                Ok(_) => continue, // Discard stale data
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    /// Send a HID++ request and wait for matching response
    ///
    /// Uses polling with timeout (same approach as battery module).
    fn hidpp_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>> {
        self.hidpp_request_with_timeout(feature_index, function, params, 100)
    }

    /// Send a HID++ request with a custom max attempt count.
    ///
    /// Each attempt is worth 10ms of timeout budget (the fd is waited on with
    /// poll(2), so responses are handled as soon as they arrive). Use a lower
    /// max_attempts for fast-fail scenarios (e.g., device discovery pings) to
    /// avoid hammering receivers with long blocking waits on empty slots.
    fn hidpp_request_with_timeout(&mut self, feature_index: u8, function: u8, params: &[u8], max_attempts: u32) -> Option<Vec<u8>> {
        // Bluetooth-connected devices do not expose the short (0x10) HID++
        // report, their HID descriptor only contains the long (0x11) report.
        // A short write there is dropped and never answered, so route every
        // request through the long path. Makes HID++ validation, feature
        // enumeration and haptics work over Bluetooth.
        if self.connection_type == ConnectionType::Bluetooth {
            return self.hidpp_long_request(feature_index, function, params);
        }
        retry_once_if_busy(BUSY_RETRY_DELAY, || {
            self.short_request_once(feature_index, function, params, max_attempts)
        })
    }

    /// One short request; `Err` carries the HID++ 2.0 error code the device
    /// answered with, if it answered with one.
    fn short_request_once(&mut self, feature_index: u8, function: u8, params: &[u8], max_attempts: u32) -> Result<Vec<u8>, Option<u8>> {
        // Drain any pending data first
        self.drain_buffer();

        // Build HID++ short report (7 bytes)
        let mut request = [0u8; 7];
        request[0] = report_type::SHORT;
        request[1] = self.device_index;
        request[2] = feature_index;
        let sw_id = next_software_id();
        request[3] = (function << 4) | sw_id;

        // Copy params (up to 3 bytes for short report)
        let param_len = params.len().min(3);
        request[4..4 + param_len].copy_from_slice(&params[..param_len]);

        tracing::debug!(
            feature_index,
            function,
            "Sending HID++ request: {:02X?}",
            &request
        );

        // Send request
        if let Err(e) = write_report(&mut self.device, &request, EPIPE_RETRY_DELAY) {
            tracing::debug!(error = %e, "Failed to write HID++ message");
            return Err(None);
        }

        // Read response with timeout: wait on poll(2) instead of sleeping in
        // fixed 10ms steps (same total budget, ~5ms less latency per round
        // trip, and shorter mutex hold windows upstream).
        let mut response = [0u8; 20];
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(max_attempts as u64 * 10);

        loop {
            match self.device.read(&mut response) {
                Ok(len) if len >= 7 => {
                    let resp_function = (response[3] >> 4) & 0x0F;
                    let resp_sw_id = response[3] & 0x0F;

                    tracing::debug!(
                        "HID++ response: {:02X?} (feat={}, fn={}, sw={})",
                        &response[..len],
                        response[2],
                        resp_function,
                        resp_sw_id
                    );

                    // Check if this is a response to our request
                    if response[0] == report_type::SHORT || response[0] == report_type::LONG {
                        // Must match: device index, feature index, function, AND software ID
                        if is_reply_to(&response[..len], self.device_index, feature_index, (function << 4) | sw_id) {
                            tracing::debug!("HID++ request matched! Returning response");
                            self.last_receiver_error = None;
                            return Ok(response[..len].to_vec());
                        }
                        // Check for error response (0xFF feature_index indicates error)
                        // Format: [report_type, device_idx, 0xFF, orig_feature_idx, orig_fn_sw, error_code, ...]
                        // Errors for another device on the same receiver
                        // (a pairing-table read, the keyboard) are not ours.
                        if response[1] == self.device_index
                            && response[2] == 0xFF
                            && answers_request(&response[..len], feature_index, (function << 4) | sw_id)
                        {
                            let error_code = response[5];
                            let error_msg = match error_code {
                                0x00 => "No error",
                                0x01 => "Unknown",
                                0x02 => "Invalid argument",
                                0x03 => "Out of range",
                                0x04 => "Hardware error",
                                0x05 => "Logitech internal (not allowed)",
                                0x06 => "Invalid feature index",
                                0x07 => "Invalid function id",
                                0x08 => "Busy",
                                0x09 => "Unsupported",
                                _ => "Unknown error",
                            };
                            tracing::warn!(
                                error_code,
                                error_msg,
                                feature_index = response[3],
                                "HID++ error response: {:02X?}",
                                &response[..len]
                            );
                            return Err(Some(error_code));
                        }
                        // HID++ 1.0 receiver error (0x8F): the paired device
                        // cannot answer (0x04 = radio parked). Remembered so
                        // callers can tell "asleep" from a real failure.
                        if response[1] == self.device_index
                            && response[2] == 0x8F
                            && answers_request(&response[..len], feature_index, (function << 4) | sw_id)
                        {
                            if let Some(code) = receiver_error_code(&response[..len], self.device_index) {
                                self.last_receiver_error = Some(code);
                            }
                            tracing::debug!("HID++ legacy error response: {:02X?}", &response[..len]);
                            return Err(None);
                        }
                        // Log non-matching responses for debugging
                        tracing::debug!(
                            expected_dev = self.device_index,
                            expected_feat = feature_index,
                            expected_fn = function,
                            expected_sw = sw_id,
                            got_dev = response[1],
                            got_feat = response[2],
                            got_fn = resp_function,
                            got_sw = resp_sw_id,
                            "HID++ response didn't match expected values"
                        );
                    }
                }
                Ok(_) => {
                    // Short read, continue
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // No data yet - block until readable or out of budget
                    if !wait_readable(self.device.as_raw_fd(), deadline) {
                        tracing::debug!(feature_index, function, max_attempts, "HID++ request timeout");
                        return Err(None);
                    }
                    // Data ready: read it before re-checking the deadline
                    continue;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "Error reading HID++ response");
                    return Err(None);
                }
            }

            if std::time::Instant::now() >= deadline {
                tracing::debug!(feature_index, function, max_attempts, "HID++ request timeout");
                return Err(None);
            }
        }
    }

    /// Send a long HID++ message (20 bytes) - fire and forget
    #[allow(dead_code)]
    fn hidpp_send_long(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<(), std::io::Error> {
        // Drain any pending data first
        self.drain_buffer();

        // Build HID++ long report (20 bytes)
        let mut request = [0u8; 20];
        request[0] = report_type::LONG;
        request[1] = self.device_index;
        request[2] = feature_index;
        request[3] = (function << 4) | SOFTWARE_ID;

        // Copy params (up to 16 bytes for long report)
        let param_len = params.len().min(16);
        request[4..4 + param_len].copy_from_slice(&params[..param_len]);

        tracing::trace!(
            feature_index,
            function,
            "Sending HID++ long message: {:02X?}",
            &request
        );

        self.device.write_all(&request)
    }

    /// Send a long HID++ request (20 bytes) and wait for response
    ///
    /// Used for commands that need more than 3 parameter bytes
    /// (e.g. setCidReporting which needs 5 bytes).
    fn hidpp_long_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Option<Vec<u8>> {
        retry_once_if_busy(BUSY_RETRY_DELAY, || self.long_request_once(feature_index, function, params))
    }

    /// One long request; `Err` carries the HID++ 2.0 error code the device
    /// answered with, if it answered with one.
    fn long_request_once(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>, Option<u8>> {
        // Drain any pending data first
        self.drain_buffer();

        // Build HID++ long report (20 bytes)
        let mut request = [0u8; 20];
        request[0] = report_type::LONG;
        request[1] = self.device_index;
        request[2] = feature_index;
        let sw_id = next_software_id();
        request[3] = (function << 4) | sw_id;

        // Copy params (up to 16 bytes for long report)
        let param_len = params.len().min(16);
        request[4..4 + param_len].copy_from_slice(&params[..param_len]);

        tracing::debug!(
            feature_index,
            function,
            "Sending HID++ long request: {:02X?}",
            &request
        );

        // Send request
        if let Err(e) = write_report(&mut self.device, &request, EPIPE_RETRY_DELAY) {
            tracing::debug!(error = %e, "Failed to write HID++ long message");
            return Err(None);
        }

        // Read response with timeout (same poll(2) approach as hidpp_request,
        // 1000ms budget matching the previous 100 x 10ms attempts)
        let mut response = [0u8; 20];
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);

        loop {
            match self.device.read(&mut response) {
                Ok(len) if len >= 7 => {
                    // Check for matching response
                    if is_reply_to(&response[..len], self.device_index, feature_index, (function << 4) | sw_id) {
                        tracing::debug!("HID++ long request matched: {:02X?}", &response[..len]);
                        self.last_receiver_error = None;
                        return Ok(response[..len].to_vec());
                    }

                    // Check for error response. Gate on the report type and
                    // device index first: on Bluetooth the same hidraw fd also
                    // carries 0x02 mouse-motion reports where byte 2 is
                    // coordinate data, an ungated 0xFF check misparses pointer
                    // motion as a HID++ error (feature enumeration then fails
                    // whenever the mouse is moving).
                    if (response[0] == report_type::SHORT || response[0] == report_type::LONG)
                        && response[1] == self.device_index
                        && response[2] == 0xFF
                        && answers_request(&response[..len], feature_index, (function << 4) | sw_id)
                    {
                        let error_code = response[5];
                        tracing::warn!(
                            error_code,
                            "HID++ error response to long request: {:02X?}",
                            &response[..len]
                        );
                        return Err(Some(error_code));
                    }
                    // Receiver error (0x8F) for our device: fail now instead
                    // of waiting out the 1 s deadline (a parked mouse made
                    // every setCidReporting call cost a full second).
                    if let Some(code) = receiver_error_code(&response[..len], self.device_index)
                        .filter(|_| answers_request(&response[..len], feature_index, (function << 4) | sw_id))
                    {
                        self.last_receiver_error = Some(code);
                        tracing::debug!(code, "HID++ receiver error to long request: {:02X?}", &response[..len]);
                        return Err(None);
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // No data yet - block until readable or out of budget
                    if !wait_readable(self.device.as_raw_fd(), deadline) {
                        tracing::debug!(feature_index, function, "HID++ long request timeout");
                        return Err(None);
                    }
                    // Data ready: read it before re-checking the deadline
                    continue;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "Error reading HID++ long response");
                    return Err(None);
                }
            }

            if std::time::Instant::now() >= deadline {
                tracing::debug!(feature_index, function, "HID++ long request timeout");
                return Err(None);
            }
        }
    }

    /// Validate that the device supports HID++ 2.0 protocol
    ///
    /// Uses a short timeout (200ms) since responsive devices reply within
    /// ~20ms. Empty receiver slots and non-HID++ devices won't respond at all,
    /// so waiting longer just hammers the receiver firmware for no benefit.
    fn validate_hidpp20(&mut self) -> bool {
        // Send IRoot ping (feature 0x00, function 0x01)
        // Ping echoes back the data byte and returns protocol version
        let params = [0x00, 0x00, 0xAA]; // 0xAA is ping data to echo

        if let Some(response) = self.hidpp_request_with_timeout(0x00, 0x01, &params, 20) {
            // Check if ping data was echoed (byte 6 should be 0xAA)
            if response.len() >= 7 && response[6] == 0xAA {
                tracing::debug!("HID++ 2.0 validated, ping echoed successfully");
                return true;
            }
        }

        false
    }

    /// [`Self::validate_hidpp20`] with a custom attempt budget (10ms each).
    ///
    /// A dozing wireless device needs its radio link re-established before it
    /// answers the first ping (hundreds of ms on Bolt), which the default
    /// 200ms budget misses; discovery paths that KNOW a slot holds a device
    /// pass a larger budget instead of failing on every scan.
    fn validate_hidpp20_with_attempts(&mut self, max_attempts: u32) -> bool {
        let params = [0x00, 0x00, 0xAA];
        if let Some(response) = self.hidpp_request_with_timeout(0x00, 0x01, &params, max_attempts) {
            if response.len() >= 7 && response[6] == 0xAA {
                return true;
            }
        }
        false
    }

    /// Enumerate device features and build feature table. `false` when the
    /// table could not be read consistently: nothing was built, and the caller
    /// must not use this handle.
    ///
    /// # SAFETY
    ///
    /// This method only READS feature information - it does NOT use
    /// any blocklisted features. Blocklisted features are logged for
    /// audit purposes but never stored for use.
    fn enumerate_features(&mut self) -> bool {
        // First, get the feature index for IFeatureSet (0x0001)
        let feature_set_index = match self.get_feature_index(features::I_FEATURE_SET) {
            Some(idx) => idx,
            None => {
                tracing::debug!("Device does not support IFeatureSet");
                return true;
            }
        };

        // Get feature count (function 0x00 of IFeatureSet)
        let feature_count = match self.hidpp_request(feature_set_index, 0x00, &[]) {
            Some(resp) if resp.len() >= 5 => resp[4],
            _ => return true,
        };

        tracing::debug!(count = feature_count, "Enumerating device features");

        // Read the whole table first (function 0x01 of IFeatureSet, once per
        // slot), so a read that another HID++ client disturbed is noticed
        // before any of it is used.
        let Some(replies) =
            consistent_feature_replies_with_io(self, feature_set_index, feature_count, FEATURE_ID_RETRY_DELAY)
        else {
            return false;
        };
        let mut replies: std::collections::HashMap<u8, Vec<u8>> = replies.into_iter().collect();

        for i in feature_slots(feature_count) {
            if let Some(resp) = replies.remove(&i) {
                if resp.len() < 6 {
                    continue;
                }

                let feature_id = ((resp[4] as u16) << 8) | (resp[5] as u16);
                let feature_index = i; // Feature indices are 0-based (slot = index)

                // SAFETY CHECK: Log blocklisted features but DO NOT store them
                if blocklisted_features::is_blocklisted(feature_id) {
                    let reason = blocklisted_features::blocklist_reason(feature_id)
                        .unwrap_or("Unknown");
                    tracing::debug!(
                        feature_id = format!("0x{:04X}", feature_id),
                        reason = reason,
                        "Device has blocklisted feature (will NOT be used)"
                    );
                    // Explicitly DO NOT add to feature_table
                    continue;
                }

                self.feature_table.insert(feature_id, feature_index);

                // Log all features for debugging
                tracing::debug!(
                    feature_id = format!("0x{:04X}", feature_id),
                    feature_index = feature_index,
                    "Found feature"
                );

                // Check for legacy force feedback feature (0x8123 - for racing wheels)
                if feature_id == features::FORCE_FEEDBACK {
                    self.haptic_supported = true;
                    self.haptic_feature_index = Some(feature_index);
                    tracing::info!(
                        index = feature_index,
                        "Legacy haptic/force feedback feature found (0x8123)"
                    );
                }

                // Check for MX Master 4 haptic feature (0x19B0)
                if feature_id == features::MX_MASTER_4_HAPTIC {
                    self.mx4_haptic_supported = true;
                    self.mx4_haptic_feature_index = Some(feature_index);
                    tracing::info!(
                        index = feature_index,
                        "MX Master 4 haptic feature found (0x19B0)"
                    );
                }

                // Check for alternative haptic feature (0x0B4E from mx4notifications)
                if feature_id == features::MX4_HAPTIC_ALT {
                    self.mx4_haptic_supported = true;
                    self.mx4_haptic_feature_index = Some(feature_index);
                    tracing::info!(
                        index = feature_index,
                        "MX Master 4 haptic feature found (0x0B4E - mx4notifications)"
                    );
                }

                // Check for adjustable DPI feature (0x2201)
                if feature_id == features::ADJUSTABLE_DPI {
                    self.dpi_supported = true;
                    self.dpi_feature_index = Some(feature_index);
                    tracing::info!(
                        index = feature_index,
                        "Adjustable DPI feature found (0x2201)"
                    );
                }

                // Check for SmartShift Enhanced (0x2111) - MX Master 3/4 SmartShift control
                if feature_id == features::HIRES_SCROLL {
                    self.smartshift_supported = true;
                    self.smartshift_feature_index = Some(feature_index);
                    self.smartshift_is_enhanced = true;
                    tracing::info!(
                        index = feature_index,
                        "SmartShift Enhanced feature found (0x2111) - SmartShift control available"
                    );
                }

                // Also check for legacy SmartShift feature (0x2110) for older mice
                if feature_id == features::SMARTSHIFT_LEGACY {
                    // Only set if not already detected via HiResScroll
                    if !self.smartshift_supported {
                        self.smartshift_supported = true;
                        self.smartshift_feature_index = Some(feature_index);
                        tracing::info!(
                            index = feature_index,
                            "Legacy SmartShift feature found (0x2110)"
                        );
                    }
                }

                // Check for UNIFIED_BATTERY feature (0x1004) - preferred for MX Master 4
                if feature_id == features::UNIFIED_BATTERY {
                    self.battery_supported = true;
                    self.battery_feature_index = Some(feature_index);
                    self.is_unified_battery = true;
                    tracing::info!(
                        index = feature_index,
                        "Unified Battery feature found (0x1004)"
                    );
                }

                // Check for BATTERY_STATUS feature (0x1000) - fallback for older devices
                if feature_id == features::BATTERY_STATUS && !self.battery_supported {
                    self.battery_supported = true;
                    self.battery_feature_index = Some(feature_index);
                    self.is_unified_battery = false;
                    tracing::info!(
                        index = feature_index,
                        "Battery Status feature found (0x1000)"
                    );
                }

                // Check for REPROG_CONTROLS_V4 feature (0x1B04) - button divert
                if feature_id == features::REPROG_CONTROLS_V4 {
                    self.reprog_controls_supported = true;
                    self.reprog_controls_feature_index = Some(feature_index);
                    // getFeatureId: [4-5] id, [6] type, [7] version
                    self.reprog_controls_version = resp.get(7).copied().unwrap_or(0);
                    tracing::info!(
                        index = feature_index,
                        version = self.reprog_controls_version,
                        "REPROG_CONTROLS_V4 feature found (0x1B04) - button divert available"
                    );
                }

                // Check for ThumbWheel feature (0x2150) - thumb-wheel divert
                if feature_id == features::THUMB_WHEEL {
                    self.thumbwheel_supported = true;
                    self.thumbwheel_feature_index = Some(feature_index);
                    tracing::info!(
                        index = feature_index,
                        "ThumbWheel feature found (0x2150) - thumb-wheel divert available"
                    );
                }
            }
        }

        tracing::debug!(
            feature_count = self.feature_table.len(),
            legacy_haptic = self.haptic_supported,
            mx4_haptic = self.mx4_haptic_supported,
            dpi = self.dpi_supported,
            smartshift = self.smartshift_supported,
            battery = self.battery_supported,
            reprog_controls = self.reprog_controls_supported,
            "Feature enumeration complete (blocklisted features excluded)"
        );
        true
    }

    /// REPROG_CONTROLS_V4 feature version (0 when unknown).
    pub fn reprog_controls_version(&self) -> u8 {
        self.reprog_controls_version
    }

    /// Whether the mouse currently reports `cid` with raw XY diverted
    /// (getCidReporting, function 2: flags in byte 6, bit 4). `None` when
    /// the request fails.
    fn cid_raw_xy_diverted(&mut self, cid: u16) -> Option<bool> {
        let feature_index = self.reprog_controls_feature_index?;
        let resp = self.hidpp_request(feature_index, 0x02, &[(cid >> 8) as u8, (cid & 0xFF) as u8, 0])?;
        (resp.len() >= 7).then(|| resp[6] & 0x10 != 0)
    }

    /// Get the feature index for a given feature ID using IRoot
    fn get_feature_index(&mut self, feature_id: u16) -> Option<u8> {
        // IRoot function 0x00: getFeatureIndex
        let params = [(feature_id >> 8) as u8, (feature_id & 0xFF) as u8, 0];

        self.hidpp_request(0x00, 0x00, &params).and_then(|resp| {
            if resp.len() >= 5 {
                let index = resp[4];
                if index == 0 {
                    None // Feature not supported
                } else {
                    Some(index)
                }
            } else {
                None
            }
        })
    }

    // =========================================================================
    // Button Divert (REPROG_CONTROLS_V4)
    // =========================================================================

    /// Divert gesture buttons via REPROG_CONTROLS_V4 (0x1B04)
    ///
    /// Tells the mouse to send button presses as HID++ notifications
    /// instead of standard HID reports. This is how we receive the
    /// haptic/gesture thumb button press without logid.
    ///
    /// # SAFETY
    ///
    /// The divert command (setCidReporting function 3) is VOLATILE.
    /// It resets on mouse disconnect or host switch. It does NOT
    /// persist to onboard memory.
    ///
    /// # Target CIDs
    ///
    /// - 0x00C3 (195): Gesture button (thumb button on MX Master 4)
    /// - 0x01A0 (416): Haptic button (if present as separate control)
    ///
    /// With `gesture_raw_xy` the gesture button is also diverted with raw XY
    /// when the control supports it: while it is held the mouse reports its
    /// motion as HID++ `divertedRawMouseXYDataEvent`s instead of moving the
    /// pointer, so a directional gesture leaves the cursor where it was. A
    /// control that reports the capability gets the flag written explicitly
    /// either way, so turning directional gestures off clears it on the next
    /// divert (ReloadConfig, reconnect) too.
    pub fn divert_buttons(&mut self, gesture_raw_xy: bool) -> Result<u8, HapticError> {
        let feature_index = match self.reprog_controls_feature_index {
            Some(idx) => idx,
            None => {
                tracing::debug!("REPROG_CONTROLS_V4 not available, cannot divert buttons");
                return Ok(0);
            }
        };

        tracing::info!(feature_index, gesture_raw_xy, "Diverting gesture buttons via REPROG_CONTROLS_V4");

        // Function 0: getCount() - get number of remappable controls
        let count = match self.hidpp_request(feature_index, 0x00, &[]) {
            Some(resp) if resp.len() >= 5 => resp[4],
            _ => {
                tracing::warn!("Failed to get control count from REPROG_CONTROLS_V4");
                return Ok(0);
            }
        };

        tracing::debug!(count, "Device has remappable controls");

        // Target CIDs to divert
        const GESTURE_BUTTON_CID: u16 = 0x00C3; // 195
        const HAPTIC_BUTTON_CID: u16 = 0x01A0;  // 416

        let mut diverted = 0u8;

        // Function 1: getCidInfo(index) - enumerate controls to find our targets
        for i in 0..count {
            let resp = match self.hidpp_request(feature_index, 0x01, &[i, 0, 0]) {
                Some(r) if r.len() >= 9 => r,
                _ => continue,
            };

            // getCidInfo response format (long report):
            // Byte 4-5: CID (big endian)
            // Byte 6-7: Task ID
            // Byte 8: flags (bit 0 = mouse btn, bit 1 = fKey, bit 2 = hotKey,
            //          bit 3 = fnToggle, bit 4 = reprogrammable, bit 5 = divertable)
            let cid = ((resp[4] as u16) << 8) | (resp[5] as u16);
            let flags = resp[8];
            let divertable = (flags & 0x20) != 0;
            let raw_xy_capable = ControlInfo::from_report(&resp).is_some_and(|c| c.raw_xy());
            if cid == GESTURE_BUTTON_CID {
                self.gesture_button_seen = true;
            }

            tracing::debug!(
                index = i,
                cid = format!("0x{:04X}", cid),
                flags = format!("0x{:02X}", flags),
                divertable,
                "Control info"
            );

            // Check if this is one of our target buttons AND it's divertable
            if (cid == GESTURE_BUTTON_CID || cid == HAPTIC_BUTTON_CID) && divertable {
                tracing::info!(
                    cid = format!("0x{:04X}", cid),
                    "Diverting button"
                );

                // Function 3: setCidReporting - MUST use long report (5 param bytes)
                //
                // Flag byte uses "change gate" pattern from HID++ 2.0 spec:
                //   bit 0: TemporaryDiverted     (0x01) - enable volatile divert
                //   bit 1: ChangeTemporaryDivert (0x02) - MUST set to apply bit 0
                //   bit 2: PersistentlyDiverted  (0x04) - DO NOT USE
                //   bit 3: ChangePersistentDivert(0x08) - DO NOT USE
                //   bit 4: RawXYDiverted         (0x10) - divert raw XY movement
                //   bit 5: ChangeRawXYDivert     (0x20) - MUST set to apply bit 4
                //
                // We set divert + change gate = 0x03. No persist. Raw XY only
                // on the gesture button, only when the control advertises it
                // (getCidInfo additional flags bit 0) and only for directional
                // gestures; its change gate is written to set it, and to clear
                // it when the mouse has it and should not.
                let raw_xy = cid == GESTURE_BUTTON_CID && raw_xy_capable && gesture_raw_xy;
                // Clear raw XY when this daemon set it, and when a previous
                // daemon left it on the mouse (temporary diverts survive a
                // daemon restart, not a reconnect): the read costs one request
                // and only runs for a raw-XY-capable gesture button that must
                // not have it.
                let clear_raw_xy = cid == GESTURE_BUTTON_CID
                    && raw_xy_capable
                    && !raw_xy
                    && (self.gesture_raw_xy_applied
                        || self.cid_raw_xy_diverted(cid).unwrap_or(false));
                let divert_flags: u8 = 0x03 // TemporaryDiverted | ChangeTemporaryDivert
                    | if raw_xy { 0x30 } else if clear_raw_xy { 0x20 } else { 0x00 };
                let params: &[u8] = &[
                    (cid >> 8) as u8,   // CID high byte
                    (cid & 0xFF) as u8, // CID low byte
                    divert_flags,       // divert=true with change gate (+ raw XY)
                    0x00,               // remap target CID high (0 = no remap)
                    0x00,               // remap target CID low  (0 = no remap)
                ];

                match self.hidpp_long_request(feature_index, 0x03, params) {
                    Some(resp) => {
                        tracing::info!(
                            cid = format!("0x{:04X}", cid),
                            raw_xy,
                            flags = format!("0x{:02X}", divert_flags),
                            response = format!("{:02X?}", &resp[4..resp.len().min(9)]),
                            "Button diverted successfully"
                        );
                        if cid == GESTURE_BUTTON_CID {
                            self.gesture_raw_xy_applied = raw_xy;
                        }
                        diverted += 1;
                    }
                    None => {
                        tracing::warn!(
                            cid = format!("0x{:04X}", cid),
                            "Failed to divert button (setCidReporting returned no response)"
                        );
                    }
                }
            }
        }

        if diverted > 0 {
            tracing::info!(count = diverted, "Gesture buttons diverted - HID++ notifications enabled");
        } else {
            tracing::warn!("No gesture buttons found to divert. Button detection may not work.");
        }

        Ok(diverted)
    }

    /// Divert a single button by CID for macro interception.
    ///
    /// This prevents the OS from seeing the button event. Instead, it arrives
    /// as a HID++ notification that the hidraw handler forwards as MacroTriggered.
    pub fn divert_single_button(&mut self, cid: u16) -> Result<bool, HapticError> {
        self.set_button_divert(cid, true)
    }

    /// Enable or disable the volatile HID++ divert for a single control by CID.
    ///
    /// With `divert` true the button's events arrive as HID++ notifications
    /// instead of normal input; with `divert` false the divert is cleared and
    /// the button returns to its native hardware behaviour. The divert is
    /// volatile and is reset by the device on disconnect / Easy-Switch host
    /// change. Returns `Ok(true)` when the control was found and the request
    /// succeeded, `Ok(false)` when the CID is absent or not divertable.
    pub fn set_button_divert(&mut self, cid: u16, divert: bool) -> Result<bool, HapticError> {
        let feature_index = match self.reprog_controls_feature_index {
            Some(idx) => idx,
            None => return Ok(false),
        };

        // Enumerate controls to verify the CID exists and is divertable
        let count = match self.hidpp_request(feature_index, 0x00, &[]) {
            Some(resp) if resp.len() >= 5 => resp[4],
            _ => return Ok(false),
        };

        for i in 0..count {
            let resp = match self.hidpp_request(feature_index, 0x01, &[i, 0, 0]) {
                Some(r) if r.len() >= 9 => r,
                _ => continue,
            };

            let found_cid = ((resp[4] as u16) << 8) | (resp[5] as u16);
            let flags = resp[8];
            let divertable = (flags & 0x20) != 0;

            if found_cid == cid && divertable {
                // ChangeTemporaryDivert (0x02) is the change gate; OR in
                // TemporaryDiverted (0x01) to enable, leave it clear to disable.
                let divert_flags: u8 = if divert { 0x03 } else { 0x02 };
                let params: &[u8] = &[
                    (cid >> 8) as u8,
                    (cid & 0xFF) as u8,
                    divert_flags,
                    0x00,
                    0x00,
                ];

                if let Some(resp) = self.hidpp_long_request(feature_index, 0x03, params) {
                    tracing::info!(
                        cid = format!("0x{:04X}", cid),
                        divert,
                        response = format!("{:02X?}", &resp[4..resp.len().min(9)]),
                        "Button divert updated"
                    );
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Enable or disable volatile diverts for multiple controls after one
    /// REPROG_CONTROLS_V4 control scan.
    ///
    /// This is equivalent to calling [`Self::set_button_divert`] for every CID,
    /// but avoids repeating `getCount` and `getCidInfo` for each macro during
    /// startup. The returned CIDs are exactly those successfully updated.
    pub fn set_button_diverts(
        &mut self,
        cids: &[u16],
        divert: bool,
    ) -> Result<Vec<u16>, HapticError> {
        let feature_index = match self.reprog_controls_feature_index {
            Some(idx) => idx,
            None => return Ok(Vec::new()),
        };
        Ok(set_button_diverts_with_io(
            self,
            feature_index,
            cids,
            divert,
        ))
    }

    /// Scan the REPROG_CONTROLS_V4 inventory and cache it for this connection.
    ///
    /// READ-ONLY on the device (getCount + getCidInfo). Empty when the feature
    /// is absent. `cached_controls()` returns the last result without I/O.
    pub fn list_controls(&mut self) -> Vec<ControlInfo> {
        let feature_index = match self.reprog_controls_feature_index {
            Some(idx) => idx,
            None => return Vec::new(),
        };
        if !self.controls.is_empty() {
            return self.controls.clone();
        }
        self.controls = list_controls_with_io(self, feature_index);
        tracing::debug!(count = self.controls.len(), "REPROG_CONTROLS_V4 inventory scanned");
        self.controls.clone()
    }

    /// The inventory from the last `list_controls()` scan (may be empty).
    pub fn cached_controls(&self) -> &[ControlInfo] {
        &self.controls
    }

    // =========================================================================
    // ThumbWheel (0x2150)
    // =========================================================================

    /// Check if the ThumbWheel feature (0x2150) is available.
    pub fn thumbwheel_supported(&self) -> bool {
        self.thumbwheel_supported
    }

    /// Feature index for the ThumbWheel feature, if present.
    ///
    /// The hidraw event reader uses this to disambiguate diverted thumb-wheel
    /// rotation notifications from diverted button events (both arrive as
    /// HID++ reports with function id 0).
    pub fn thumbwheel_feature_index(&self) -> Option<u8> {
        self.thumbwheel_feature_index
    }

    /// Look up the discovered feature index for an arbitrary feature id.
    ///
    /// Reads the table built during enumeration (blocklisted features are never
    /// inserted, so this can only return indices for safe features). Used by the
    /// hidraw reader to route device-originated notifications.
    pub fn feature_index(&self, feature_id: u16) -> Option<u8> {
        self.feature_table.get(&feature_id).copied()
    }

    /// Query ThumbWheel capabilities (function 0: getThumbwheelInfo).
    ///
    /// Returns `None` if the feature is unavailable or the query fails.
    /// READ-ONLY.
    pub fn get_thumbwheel_capabilities(&mut self) -> Option<ThumbwheelInfo> {
        let feature_index = self.thumbwheel_feature_index?;
        let resp = self.hidpp_request(feature_index, 0x00, &[])?;
        let info = ThumbwheelInfo::parse(resp.get(4..)?)?;
        tracing::info!(
            native_resolution = info.native_resolution,
            diverted_resolution = info.diverted_resolution,
            default_direction = info.default_direction,
            capabilities = format!("0x{:02X}", info.capabilities),
            "ThumbWheel capabilities"
        );
        Some(info)
    }

    /// Enable or disable thumb-wheel divert (function 1: setThumbwheelReporting).
    ///
    /// # SAFETY
    ///
    /// This is a VOLATILE runtime command. It resets on mouse disconnect or host
    /// switch and does NOT persist to onboard memory.
    ///
    /// # Arguments
    ///
    /// * `divert` - true to route rotation to HID++ notifications, false for
    ///   native behaviour.
    /// * `invert` - request the device to invert reported direction.
    pub fn set_thumbwheel_reporting(&mut self, divert: bool, invert: bool) -> Result<(), HapticError> {
        let feature_index = match self.thumbwheel_feature_index {
            Some(idx) => idx,
            None => {
                tracing::debug!("ThumbWheel not supported, cannot set reporting");
                return Err(HapticError::NotSupported);
            }
        };

        // Function 2: setThumbwheelReporting(reporting, invertDirection)
        //   reporting:       0 = native, 1 = diverted (HID++ notifications)
        //   invertDirection: 0 = normal, 1 = inverted
        // (Function 1 is getThumbwheelStatus: calling it never diverted the
        // wheel, and its status response got misread as a phantom rotation.)
        let params = [if divert { 0x01 } else { 0x00 }, if invert { 0x01 } else { 0x00 }];

        tracing::info!(feature_index, divert, invert, "Setting ThumbWheel reporting");

        match self.hidpp_request(feature_index, 0x02, &params) {
            Some(_) => {
                tracing::info!(divert, invert, "ThumbWheel reporting set");
                Ok(())
            }
            None => {
                tracing::warn!("Failed to set ThumbWheel reporting (no response)");
                Err(HapticError::CommunicationError)
            }
        }
    }

    // =========================================================================
    // Public Accessors
    // =========================================================================

    /// Check if REPROG_CONTROLS_V4 is available for button divert
    pub fn reprog_controls_supported(&self) -> bool {
        self.reprog_controls_supported
    }

    /// Get the hidraw device path this device is connected to
    pub fn device_path(&self) -> &std::path::Path {
        &self.device_path
    }

    /// HID++ device index: the receiver slot, or 0xFF for a direct link.
    pub fn device_index(&self) -> u8 {
        self.device_index
    }

    /// Check if any haptic feedback is supported (MX4 or legacy)
    pub fn haptic_supported(&self) -> bool {
        self.mx4_haptic_supported || self.haptic_supported
    }

    /// Check if MX Master 4 specific haptic is supported (feature 0x19B0)
    pub fn mx4_haptic_supported(&self) -> bool {
        self.mx4_haptic_supported
    }

    /// Check if legacy force feedback haptic is supported (feature 0x8123)
    pub fn legacy_haptic_supported(&self) -> bool {
        self.haptic_supported
    }

    /// Get connection type
    /// Read the unit id from DEVICE_INFORMATION (0x0003, function 0). READ-ONLY.
    fn read_unit_id(&mut self) {
        if let Some(idx) = self.get_feature_index(features::DEVICE_INFORMATION) {
            if let Some(resp) = self.hidpp_request(idx, 0x00, &[]) {
                self.unit_id = parse_unit_id(&resp);
            }
        }
    }

    /// The device's unit id, when DEVICE_INFORMATION reported one.
    pub fn unit_id(&self) -> Option<u32> {
        self.unit_id
    }

    /// Main firmware versions from DEVICE_INFORMATION (0x0003): entity count
    /// from getDeviceInfo, then getFwInfo per entity. READ-ONLY, cached for
    /// the connection; empty without the feature or an answer.
    pub fn firmware(&mut self) -> Vec<String> {
        if let Some(fw) = &self.firmware {
            return fw.clone();
        }
        let Some(idx) = self.get_feature_index(features::DEVICE_INFORMATION) else {
            return Vec::new();
        };
        let Some(count) = self.hidpp_request(idx, 0x00, &[]).and_then(|r| r.get(4).copied()) else {
            return Vec::new();
        };
        let fw: Vec<String> = (0..count.min(8))
            .filter_map(|e| self.hidpp_request(idx, 0x01, &[e]))
            .filter_map(|r| r.get(4..).and_then(parse_firmware_entity))
            .collect();
        self.firmware = Some(fw.clone());
        fw
    }

    /// True when the receiver last answered "connection request failed" for
    /// this device: paired, but its radio is parked (idle or on another
    /// Easy-Switch host). Callers should wait rather than rescan.
    pub fn link_parked(&self) -> bool {
        self.last_receiver_error == Some(RECEIVER_ERR_CONNECT_FAIL)
    }

    /// True when the hidraw node behind this handle no longer exists: the
    /// receiver was unplugged, or the Bluetooth node was removed. No I/O.
    /// Once the kernel has removed a node, poll(2) reports POLLERR and
    /// POLLHUP on every fd still open on it, and that fd never reads or
    /// writes again. A device that is asleep, or away on another Easy-Switch
    /// host, keeps its node and reports neither.
    pub fn node_gone(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.device.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
        ready > 0 && pfd.revents & (libc::POLLERR | libc::POLLHUP) != 0
    }

    /// True when the last `divert_buttons` scan found the gesture button
    /// (CID 0x00C3). No I/O.
    pub fn gesture_button_seen(&self) -> bool {
        self.gesture_button_seen
    }

    /// Capability flags from the cached feature table (no I/O).
    pub fn capabilities(&self) -> std::collections::HashMap<String, bool> {
        crate::hidpp::capabilities::capability_map(
            |id| self.feature_table.contains_key(&id),
            self.gesture_button_seen,
        )
    }

    pub fn connection_type(&self) -> ConnectionType {
        self.connection_type
    }

    /// Get the device name via HID++ DEVICE_NAME feature (0x0005)
    ///
    /// Queries the device for its actual name string (e.g. "MX Master 4",
    /// "MX Master 4 for Business", "MX Master 3S"). Returns None if
    /// the feature is not available or the query fails.
    pub fn get_device_name(&mut self) -> Option<String> {
        let feat_idx = *self.feature_table.get(&features::DEVICE_NAME)?;

        // Function 0: getDeviceNameCount - returns name length
        let resp = self.hidpp_request(feat_idx, 0x00, &[])?;
        if resp.len() < 5 {
            return None;
        }
        let name_len = resp[4] as usize;
        if name_len == 0 || name_len > 64 {
            return None;
        }

        // Function 1: getDeviceName - read name in chunks
        let mut name_bytes = Vec::with_capacity(name_len);
        let mut offset = 0usize;
        while offset < name_len {
            let resp = self.hidpp_request(feat_idx, 0x01, &[offset as u8])?;
            // Payload starts at byte 4
            let available = resp.len().saturating_sub(4);
            let needed = name_len - offset;
            let chunk_len = available.min(needed);
            if chunk_len == 0 {
                break;
            }
            name_bytes.extend_from_slice(&resp[4..4 + chunk_len]);
            offset += chunk_len;
        }

        // Convert to string, trimming null bytes
        let name = String::from_utf8_lossy(&name_bytes)
            .trim_end_matches('\0')
            .trim()
            .to_string();

        if name.is_empty() {
            None
        } else {
            tracing::info!(name = %name, "Device name from HID++");
            Some(name)
        }
    }

    // =========================================================================
    // Haptic Methods
    // =========================================================================

    /// The motor as the mouse has it (0x19B0 getConfig): enabled, and the
    /// strength in percent.
    pub fn get_haptic_level(&mut self) -> Option<(bool, u8)> {
        let idx = self.mx4_haptic_feature_index?;
        let r = self.hidpp_request(idx, 0x01, &[0x00, 0x00, 0x00])?;
        (r.len() >= 6).then(|| (r[4] & 0x01 != 0, r[5]))
    }

    /// Motor strength in percent (0x19B0 setConfig `[enabled, pct, 0]`,
    /// hardware-verified). The play command has no amplitude byte, so this
    /// device-wide value is the only strength there is.
    pub fn set_haptic_level(&mut self, pct: u8) -> Result<(), HapticError> {
        let idx = self.mx4_haptic_feature_index.ok_or(HapticError::NotSupported)?;
        self.hidpp_request(idx, 0x02, &[0x01, pct.clamp(1, 100), 0x00])
            .map(|_| ())
            .ok_or(HapticError::CommunicationError)
    }

    /// The Haptic Sense Panel press force (0x19C0 button 0).
    pub fn force_sense(&mut self) -> Option<ForceSense> {
        let idx = *self.feature_table.get(&features::FORCE_SENSING_BUTTON)?;
        let info = self.hidpp_request(idx, 0x01, &[0x00, 0x00, 0x00])?;
        let current = self.hidpp_request(idx, 0x02, &[0x00, 0x00, 0x00])?;
        ForceSense::parse(info.get(4..)?, current.get(4..)?)
    }

    /// Set the Haptic Sense Panel press force (raw, within the reported range).
    pub fn set_force_sense(&mut self, raw: u16) -> Result<(), HapticError> {
        let idx = *self
            .feature_table
            .get(&features::FORCE_SENSING_BUTTON)
            .ok_or(HapticError::NotSupported)?;
        let [hi, lo] = raw.to_be_bytes();
        self.hidpp_request(idx, 0x03, &[0x00, hi, lo])
            .map(|_| ())
            .ok_or(HapticError::CommunicationError)
    }

    /// Send an MX Master 4 haptic pattern
    ///
    /// # SAFETY
    ///
    /// This method ONLY sends volatile/runtime commands.
    /// It does NOT write to onboard memory.
    ///
    /// # Arguments
    ///
    /// * `pattern` - The MX4 haptic pattern to play (0-14)
    pub fn send_haptic_pattern(&mut self, pattern: Mx4HapticPattern) -> Result<(), HapticError> {
        if !self.mx4_haptic_supported {
            tracing::trace!("MX4 haptic not supported, skipping pattern");
            return Ok(());
        }

        tracing::debug!(
            pattern = %pattern,
            waveform_id = pattern.to_id(),
            "Sending MX4 haptic pattern"
        );

        // Use the exact packet format from mx4notifications that we verified works:
        // Packet: [0x10, 0x02, 0x0B, 0x4E, waveform, 0x00, 0x00]
        // - 0x10: SHORT report type
        // - 0x02: device index (Bolt receiver)
        // - 0x0B: feature index 11 (hardcoded, matches mx4notifications)
        // - 0x4E: (function 0x04 << 4) | sw_id 0x0E
        // - waveform: the haptic pattern ID

        const MX4_HAPTIC_FEATURE_INDEX: u8 = 0x0B;  // Feature index 11
        const MX4_HAPTIC_FUNCTION: u8 = 0x04;       // Function ID for haptic play
        const MX4_HAPTIC_SW_ID: u8 = 0x0E;          // Software ID used by mx4notifications

        self.drain_buffer();

        // Bluetooth devices only expose the long (0x11) report, so send the
        // haptic command as a 20-byte long report there. The short-report
        // path below is left untouched for USB/Bolt where it is verified.
        // On Bluetooth the haptic feature index can differ from 0x0B, so
        // prefer the index discovered during feature enumeration.
        if self.connection_type == ConnectionType::Bluetooth {
            let feature_index = self
                .mx4_haptic_feature_index
                .unwrap_or(MX4_HAPTIC_FEATURE_INDEX);

            let mut request = [0u8; 20];
            request[0] = report_type::LONG;
            request[1] = self.device_index;
            request[2] = feature_index;
            request[3] = (MX4_HAPTIC_FUNCTION << 4) | MX4_HAPTIC_SW_ID;
            request[4] = pattern.to_id();

            tracing::debug!("Sending MX4 haptic packet (long/BT): {:02X?}", &request);

            self.device
                .write_all(&request)
                .map_err(HapticError::IoError)?;

            return Ok(());
        }

        let mut request = [0u8; 7];
        request[0] = report_type::SHORT;
        request[1] = self.device_index;
        request[2] = MX4_HAPTIC_FEATURE_INDEX;
        request[3] = (MX4_HAPTIC_FUNCTION << 4) | MX4_HAPTIC_SW_ID;
        request[4] = pattern.to_id();
        // request[5] and request[6] remain 0

        tracing::debug!(
            "Sending MX4 haptic packet: {:02X?}",
            &request
        );

        self.device.write_all(&request).map_err(HapticError::IoError)?;

        Ok(())
    }

    /// Send a haptic pulse command (legacy method for force feedback devices)
    ///
    /// # SAFETY
    ///
    /// This method ONLY sends volatile/runtime commands.
    /// It does NOT write to onboard memory.
    pub fn send_haptic_pulse(&mut self, intensity: u8, duration_ms: u16) -> Result<(), HapticError> {
        let feature_index = match self.haptic_feature_index {
            Some(idx) => idx,
            None => {
                // Legacy haptics not supported, succeed silently
                return Ok(());
            }
        };

        // Construct haptic pulse command for legacy force feedback
        // Note: This is for racing wheels and similar devices with 0x8123 feature
        let params = [
            intensity,
            (duration_ms >> 8) as u8,
            (duration_ms & 0xFF) as u8,
        ];

        // Use hidpp_request for short messages (will drain buffer and send)
        if self.hidpp_request(feature_index, 0x00, &params).is_none() {
            tracing::debug!("Legacy haptic pulse - no response (may be expected)");
        }

        Ok(())
    }

    // =========================================================================
    // DPI Methods (0x2201 - Adjustable DPI)
    // =========================================================================

    /// Check if DPI adjustment is supported
    pub fn dpi_supported(&self) -> bool {
        self.dpi_supported
    }

    /// Get current sensor DPI
    ///
    /// # Returns
    /// Current DPI value (typically 400-8000) or None if not supported
    pub fn get_dpi(&mut self) -> Option<u16> {
        let feature_index = self.dpi_feature_index?;

        tracing::debug!(feature_index, "Getting DPI from device");

        // Function [2] getSensorDpi(sensorIdx) -> sensorIdx, dpi, defaultDpi
        // sensorIdx = 0 for the primary (and usually only) sensor
        let params = [0x00, 0x00, 0x00]; // sensorIdx = 0

        self.hidpp_request(feature_index, 0x02, &params).and_then(|resp| {
            if resp.len() >= 7 {
                // Response: [report_type, device_idx, feature_idx, fn_sw_id, sensor_idx, dpi_msb, dpi_lsb, default_msb, default_lsb, ...]
                let mut dpi = ((resp[5] as u16) << 8) | (resp[6] as u16);
                if dpi == 0 && resp.len() >= 9 {
                    // Some firmware reads 0 until set: fall back to defaultDpi (Solaar).
                    dpi = ((resp[7] as u16) << 8) | (resp[8] as u16);
                }
                tracing::debug!(dpi, "Got current DPI");
                if dpi != 0 {
                    remember_dpi(dpi);
                }
                (dpi != 0).then_some(dpi)
            } else {
                tracing::warn!("Invalid getSensorDpi response length: {}", resp.len());
                None
            }
        })
    }

    /// Set sensor DPI
    ///
    /// # Arguments
    /// * `dpi` - DPI value to set (typically 400-8000, device-dependent)
    ///
    /// # Returns
    /// Ok(()) on success, error on failure
    pub fn set_dpi(&mut self, dpi: u16) -> Result<(), HapticError> {
        let feature_index = match self.dpi_feature_index {
            Some(idx) => idx,
            None => {
                tracing::debug!("DPI adjustment not supported on this device");
                return Err(HapticError::NotSupported);
            }
        };

        // Every writer (Settings, app profiles, gaming mode, DPI buttons)
        // lands on a value the sensor accepts.
        let requested = dpi;
        let dpi = self.dpi_caps().map_or(dpi, |c| c.snap(dpi));
        tracing::info!(feature_index, requested, dpi, "Setting DPI");

        // Function [3] setSensorDpi(sensorIdx, dpi) -> sensorIdx, dpi
        // sensorIdx = 0 for the primary sensor
        let params = [
            0x00,                    // sensorIdx = 0
            (dpi >> 8) as u8,        // dpi MSB
            (dpi & 0xFF) as u8,      // dpi LSB
        ];

        match self.hidpp_request(feature_index, 0x03, &params) {
            Some(resp) => {
                if resp.len() >= 7 {
                    let confirmed_dpi = ((resp[5] as u16) << 8) | (resp[6] as u16);
                    tracing::info!(requested_dpi = dpi, confirmed_dpi, "DPI set successfully");
                    remember_dpi(if confirmed_dpi != 0 { confirmed_dpi } else { dpi });
                    Ok(())
                } else {
                    tracing::warn!("Short setSensorDpi response, but command may have succeeded");
                    remember_dpi(dpi);
                    Ok(())
                }
            }
            None => {
                tracing::error!("Failed to set DPI - no response from device");
                Err(HapticError::CommunicationError)
            }
        }
    }

    /// The sensor's settable DPI range and step (getSensorDpiList), read once
    /// per connection.
    pub fn dpi_caps(&mut self) -> Option<DpiCaps> {
        if self.dpi_caps.is_none() {
            let feature_index = self.dpi_feature_index?;
            // Function [1] getSensorDpiList(sensorIdx) -> sensorIdx, dpiList
            let resp = self.hidpp_request(feature_index, 0x01, &[0x00, 0x00, 0x00])?;
            // [report_type, device_idx, feature_idx, fn_sw_id, sensor_idx, words...]
            let mut caps = resp.get(5..).and_then(DpiCaps::parse);
            // Function [2] getSensorDpi -> sensorIdx, dpi, defaultDpi
            if let (Some(c), Some(r)) = (caps.as_mut(), self.hidpp_request(feature_index, 0x02, &[0x00, 0x00, 0x00])) {
                if r.len() >= 9 {
                    c.default = u16::from_be_bytes([r[7], r[8]]);
                }
            }
            self.dpi_caps = caps;
            tracing::info!(caps = ?self.dpi_caps, "DPI range");
        }
        self.dpi_caps.clone()
    }

    // =========================================================================
    // SmartShift Methods (0x2110/0x2111)
    // =========================================================================

    /// Check if SmartShift is supported
    pub fn smartshift_supported(&self) -> bool {
        self.smartshift_supported
    }

    /// Get SmartShift configuration
    ///
    /// Returns the current SmartShift wheel mode and auto-disengage threshold.
    ///
    /// # Returns
    /// Some((wheel_mode, auto_disengage, third)) where:
    /// - wheel_mode: 1 = Freespin, 2 = Ratchet
    /// - auto_disengage: Threshold for automatic ratchet disengagement (1-254 = N/4 turns/sec, 255 = always engaged)
    /// - third: autoDisengageDefault on legacy 0x2110, torque % on Enhanced 0x2111
    ///
    /// None if SmartShift is not supported
    pub fn get_smartshift(&mut self) -> Option<(u8, u8, u8)> {
        let feature_index = self.smartshift_feature_index?;

        tracing::debug!(feature_index, "Getting SmartShift config from device");

        // Legacy 0x2110: function [0] getRatchetControlMode.
        // Enhanced 0x2111: function [1] getRatchetControlMode ([0] is getCapabilities).
        let read_fn = if self.smartshift_is_enhanced { 0x01 } else { 0x00 };
        let params = [0x00, 0x00, 0x00];

        self.hidpp_request(feature_index, read_fn, &params).and_then(|resp| {
            if resp.len() >= 7 {
                // Response: [report_type, device_idx, feature_idx, fn_sw_id, wheel_mode, auto_disengage, auto_disengage_default, ...]
                let wheel_mode = resp[4];
                let auto_disengage = resp[5];
                let auto_disengage_default = resp[6];

                tracing::debug!(
                    wheel_mode,
                    auto_disengage,
                    auto_disengage_default,
                    "Got SmartShift config"
                );
                Some((wheel_mode, auto_disengage, auto_disengage_default))
            } else {
                tracing::warn!("Invalid getRatchetControlMode response length: {}", resp.len());
                None
            }
        })
    }

    /// Set SmartShift configuration
    ///
    /// Configures the wheel mode and auto-disengage threshold.
    ///
    /// # Arguments
    /// * `wheel_mode` - 0 = no change, 1 = Freespin, 2 = Ratchet
    /// * `auto_disengage` - 0 = no change, 1-254 = N/4 turns/sec threshold, 255 = always engaged
    /// * `auto_disengage_default` - 0 = no change, 1-254 = default threshold, 255 = always
    ///   engaged. Legacy 0x2110 only: on Enhanced 0x2111 the third byte is torque %, so this
    ///   parameter is ignored and 0 (= leave unchanged) is sent instead.
    ///
    /// # Returns
    /// Ok(()) on success, error on failure
    pub fn set_smartshift(
        &mut self,
        wheel_mode: u8,
        auto_disengage: u8,
        auto_disengage_default: u8,
    ) -> Result<(), HapticError> {
        let feature_index = match self.smartshift_feature_index {
            Some(idx) => idx,
            None => {
                tracing::debug!("SmartShift not supported on this device");
                return Err(HapticError::NotSupported);
            }
        };

        tracing::info!(
            feature_index,
            wheel_mode,
            auto_disengage,
            auto_disengage_default,
            "Setting SmartShift config"
        );

        // Legacy 0x2110: function [1] setRatchetControlMode(wheelMode, autoDisengage,
        // autoDisengageDefault). Enhanced 0x2111: function [2] setRatchetControlMode,
        // whose third byte is torque % - send 0 (= leave unchanged) there.
        let (write_fn, third_byte) = if self.smartshift_is_enhanced {
            (0x02, 0x00)
        } else {
            (0x01, auto_disengage_default)
        };
        let params = [wheel_mode, auto_disengage, third_byte];

        match self.hidpp_request(feature_index, write_fn, &params) {
            Some(resp) if resp.len() >= 7 => {
                // Response echoes the parameters
                let returned_wheel_mode = resp[4];
                let returned_auto_disengage = resp[5];
                let returned_auto_disengage_default = resp[6];

                tracing::debug!(
                    returned_wheel_mode,
                    returned_auto_disengage,
                    returned_auto_disengage_default,
                    "SmartShift config set successfully"
                );
                Ok(())
            }
            Some(resp) => {
                tracing::warn!("Invalid setRatchetControlMode response length: {}", resp.len());
                Err(HapticError::IoError(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid SmartShift response",
                )))
            }
            None => {
                tracing::warn!("Failed to set SmartShift config");
                Err(HapticError::IoError(std::io::Error::other(
                    "Failed to set SmartShift",
                )))
            }
        }
    }

    /// Scroll force (0x2111 tunable torque): `(default %, max gram-force)`
    /// when the wheel supports it (getCapabilities bit 0), else None.
    pub fn scroll_force_caps(&mut self) -> Option<(u8, u8)> {
        let index = self.smartshift_feature_index.filter(|_| self.smartshift_is_enhanced)?;
        let resp = self.hidpp_request(index, 0x00, &[])?;
        (resp.len() >= 8 && resp[4] & 0x01 != 0).then(|| (resp[6], resp[7]))
    }

    /// Set how firmly the ratchet holds, in % of the wheel's maximum (1..100).
    /// The current wheel mode is written with it: MX Master 4 applies a torque
    /// change only then (Solaar). Skipped when the wheel already has that
    /// value, since the device keeps it in its own memory.
    pub fn set_scroll_force(&mut self, percent: u8) -> Result<(), HapticError> {
        let index = self
            .smartshift_feature_index
            .filter(|_| self.smartshift_is_enhanced)
            .ok_or(HapticError::NotSupported)?;
        self.scroll_force_caps().ok_or(HapticError::NotSupported)?;
        let percent = percent.clamp(1, 100);
        let (mode, _, current) = self
            .get_smartshift()
            .ok_or_else(|| HapticError::IoError(std::io::Error::other("Could not read the wheel mode")))?;
        if current == percent {
            return Ok(());
        }
        match self.hidpp_request(index, 0x02, &[mode, 0x00, percent]) {
            Some(resp) if resp.len() >= 7 => {
                tracing::info!(percent, "Scroll force set");
                Ok(())
            }
            _ => Err(HapticError::IoError(std::io::Error::other("Failed to set the scroll force"))),
        }
    }

    /// Get HiResScroll mode configuration (HiRes Wheel 0x2121)
    pub fn get_hiresscroll_mode(&mut self) -> Option<(bool, bool, bool)> {
        let feature_index = self.feature_index(features::HIRES_WHEEL)?;

        tracing::debug!(feature_index, "Getting HiResScroll mode from device");

        // Function [1] getWheelMode() -> mode byte
        let params = [0x00, 0x00, 0x00];

        self.hidpp_request(feature_index, 0x01, &params).and_then(|resp| {
            if resp.len() >= 5 {
                let mode = resp[4];
                let target = (mode & 0x01) != 0;
                let hires = (mode & 0x02) != 0;
                let invert = (mode & 0x04) != 0;

                tracing::debug!(
                    mode,
                    hires,
                    invert,
                    target,
                    "Got HiResScroll mode"
                );
                Some((hires, invert, target))
            } else {
                tracing::warn!("Invalid getMode response length: {}", resp.len());
                None
            }
        })
    }

    /// Set HiResScroll mode configuration (HiRes Wheel 0x2121)
    pub fn set_hiresscroll_mode(
        &mut self,
        hires: bool,
        invert: bool,
        target: bool,
    ) -> Result<(), HapticError> {
        let feature_index = match self.feature_index(features::HIRES_WHEEL) {
            Some(idx) => idx,
            None => {
                tracing::debug!("HiResScroll not supported on this device");
                return Err(HapticError::NotSupported);
            }
        };

        // Build mode byte
        let mut mode: u8 = 0;
        if target {
            mode |= 0x01;
        }
        if hires {
            mode |= 0x02;
        }
        if invert {
            mode |= 0x04;
        }

        tracing::info!(
            feature_index,
            mode,
            hires,
            invert,
            target,
            "Setting HiResScroll mode"
        );

        // Function [2] setWheelMode(mode)
        let params = [mode, 0x00, 0x00];

        match self.hidpp_request(feature_index, 0x02, &params) {
            Some(resp) if resp.len() >= 5 => {
                let returned_mode = resp[4];
                tracing::debug!(
                    returned_mode,
                    "HiResScroll mode set successfully"
                );
                Ok(())
            }
            Some(resp) => {
                tracing::warn!("Invalid setMode response length: {}", resp.len());
                Err(HapticError::IoError(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid HiResScroll response",
                )))
            }
            None => {
                tracing::warn!("Failed to set HiResScroll mode");
                Err(HapticError::IoError(std::io::Error::other(
                    "Failed to set HiResScroll",
                )))
            }
        }
    }

    // =========================================================================
    // Battery Methods
    // =========================================================================

    /// Query battery status from the device
    pub fn query_battery(&mut self) -> Result<(u8, bool), HapticError> {
        let feature_index = match self.battery_feature_index {
            Some(idx) => idx,
            None => {
                tracing::debug!("Battery feature not supported on this device");
                return Err(HapticError::NotSupported);
            }
        };

        // Query battery status
        let function = if self.is_unified_battery { 0x01 } else { 0x00 };

        match self.hidpp_request(feature_index, function, &[]) {
            Some(resp) => {
                tracing::debug!(
                    response_len = resp.len(),
                    is_unified = self.is_unified_battery,
                    "Battery response: {:02X?}",
                    &resp[..resp.len().min(12)]
                );

                let unified = resp.get(4..).filter(|_| self.is_unified_battery);
                if let Some((percentage, charging)) = unified.and_then(decode_unified_status) {
                    tracing::debug!(percentage, charging, "Battery query result (UNIFIED_BATTERY)");
                    Ok((percentage, charging))
                } else if resp.len() >= 7 {
                    let percentage = resp[4];
                    let charging_status = resp[6];
                    let charging = (1..=4).contains(&charging_status);

                    tracing::debug!(
                        percentage,
                        charging_status,
                        charging,
                        "Battery query result (BATTERY_STATUS)"
                    );

                    Ok((percentage, charging))
                } else {
                    Err(HapticError::ProtocolError("Invalid battery response".into()))
                }
            }
            None => {
                tracing::warn!("No response from battery query");
                Err(HapticError::CommunicationError)
            }
        }
    }

    /// Check if battery feature is supported
    pub fn battery_supported(&self) -> bool {
        self.battery_supported
    }

    // =========================================================================
    // Keyboard Backlight (BACKLIGHT2 0x1982) - BETA, verified on an MX Keys S
    //
    // Only reached for keyboards opened via `open_keyboard()`. The feature index
    // is read from the table populated during `enumerate_features` (0x1982 is on
    // the safelist, never blocklisted), so no extra struct field or change to
    // the mouse enumerate path is needed.
    // =========================================================================

    /// Whether the device advertises the BACKLIGHT2 feature (0x1982).
    pub fn backlight_supported(&self) -> bool {
        self.feature_table.contains_key(&features::BACKLIGHT2)
    }

    /// Discovered BACKLIGHT2 feature index, if present.
    pub fn backlight_feature_index(&self) -> Option<u8> {
        self.feature_table.get(&features::BACKLIGHT2).copied()
    }

    /// Read the current backlight configuration (function 0, READ-ONLY).
    ///
    /// Returns the raw payload bytes starting at HID++ byte 4. Per Solaar's
    /// BACKLIGHT2 V3 decoder the layout is:
    ///   `[enabled, options, supported, effects(2B), level, dho(2B), dhi(2B), dpow(2B)]`
    /// Layout from Solaar; the write path that preserves these fields is
    /// verified on an MX Keys S over Bolt (2026-09-23).
    pub fn query_backlight_config(&mut self) -> Option<Vec<u8>> {
        let feature_index = self.backlight_feature_index()?;
        let resp = self.hidpp_request(feature_index, 0x00, &[])?;
        if resp.len() < 6 {
            return None;
        }
        Some(resp[4..].to_vec())
    }

    /// Raw getBacklightInfo payload (fn 2): `[numberOfLevel, currentLevel, ..]`.
    ///
    /// `None` when the feature version lacks the function (older BACKLIGHT2
    /// revisions only implement get/set config).
    pub fn query_backlight_info(&mut self) -> Option<Vec<u8>> {
        let feature_index = self.backlight_feature_index()?;
        let resp = self.hidpp_long_request(feature_index, 0x02, &[])?;
        if resp.len() < 6 {
            return None;
        }
        Some(resp[4..].to_vec())
    }

    /// Current backlight state: getBacklightConfig plus getBacklightInfo when
    /// the feature version has it. READ-ONLY. `None` without the feature or
    /// an answer (a parked keyboard ignores requests until a key press).
    pub fn query_backlight_state(&mut self) -> Option<BacklightState> {
        let config = self.query_backlight_config()?;
        let info = self.query_backlight_info();
        parse_backlight(&config, info.as_deref())
    }

    /// Read the state, change it, write it back (setBacklightConfig, fn 1,
    /// long report). The read is required: writing without it would send
    /// zero durations, below the 5 s minimum, into the keyboard's stored
    /// settings. Solaar hit INVALID_ARGUMENT on some MX Keys firmware
    /// (pwr-Solaar/Solaar PR #2230), hence preserving every field it reported.
    ///
    /// Unlike the mouse HID++ paths, this WRITES a stored keyboard setting
    /// (like DPI). It only runs when a caller has opted into MX Keys S support
    /// and issues an explicit request.
    fn write_backlight(&mut self, change: impl FnOnce(&mut BacklightState)) -> Result<(), HapticError> {
        let Some(feature_index) = self.backlight_feature_index() else {
            tracing::debug!("BACKLIGHT2 not available");
            return Err(HapticError::NotSupported);
        };
        let mut state = self.query_backlight_state().ok_or(HapticError::CommunicationError)?;
        change(&mut state);
        let params = state.config_params();
        tracing::info!(
            feature_index,
            mode = state.mode,
            level = params[3],
            options = format!("0x{:02X}", params[1]),
            "Setting keyboard backlight"
        );
        match self.hidpp_long_request(feature_index, 0x01, &params) {
            Some(_) => Ok(()),
            None => {
                tracing::warn!("Backlight set returned no response (firmware may reject this layout)");
                Err(HapticError::CommunicationError)
            }
        }
    }

    /// Set keyboard backlight brightness in Manual mode. BETA.
    ///
    /// Verified on an MX Keys S over Bolt (2026-09-23: levels 0..7 set from
    /// Settings, acknowledged and visibly applied). `brightness` is a percent
    /// (clamped `0..=100`) mapped onto the device's discrete levels (8 on MX
    /// Keys S; a raw percent as the level is rejected with INVALID_ARGUMENT).
    /// Always enabled: level 0 in manual mode turns the glow off, while
    /// enabled = 0 disables the whole backlight feature.
    pub fn set_backlight(&mut self, brightness: u8) -> Result<(), HapticError> {
        let pct = brightness.min(100) as u32;
        self.write_backlight(|s| {
            let n = s.levels as u32;
            s.enabled = true;
            s.mode = 3;
            s.stored_level = ((pct * (n - 1) + 50) / 100) as u8;
        })
    }

    /// Automatic (the light sensor sets the level) or Manual (the stored
    /// level, taken from what is lit now so nothing jumps).
    pub fn set_backlight_mode(&mut self, automatic: bool) -> Result<(), HapticError> {
        if automatic
            && !self
                .query_backlight_state()
                .ok_or(HapticError::CommunicationError)?
                .automatic_supported()
        {
            return Err(HapticError::NotSupported);
        }
        self.write_backlight(|s| {
            s.enabled = true;
            if automatic {
                s.mode = 1;
            } else {
                s.mode = 3;
                s.stored_level = s.level.min(s.levels.saturating_sub(1));
            }
        })
    }

    /// How long the backlight stays on, in seconds (0 = keep): with the
    /// hands away, with the hands near the keys, and on a cable.
    pub fn set_backlight_durations(&mut self, away_s: u16, near_s: u16, powered_s: u16) -> Result<(), HapticError> {
        self.write_backlight(|s| {
            for (field, secs) in [(&mut s.dho, away_s), (&mut s.dhi, near_s), (&mut s.dpow, powered_s)] {
                if secs > 0 {
                    *field = backlight_duration_units(secs);
                }
            }
        })
    }

    // =========================================================================
    // Easy-Switch Methods
    // =========================================================================

    /// Get host names for Easy-Switch slots using HID++ 0x1815 (HOSTS_INFO)
    ///
    /// This is a READ-ONLY operation that retrieves the friendly names of
    /// paired hosts. It does NOT write to device memory.
    pub fn get_host_names(&mut self) -> Vec<String> {
        self.hosts_table().into_iter().map(|h| h.name).collect()
    }

    /// Every Easy-Switch slot from HOSTS_INFO (0x1815): paired or empty, the
    /// bus, the name. Read-only. Empty when the device lacks the feature.
    pub fn hosts_table(&mut self) -> Vec<HostSlot> {
        let Some(idx) = self.get_feature_index(features::HOSTS_INFO) else {
            tracing::debug!("HOSTS_INFO feature (0x1815) not supported on this device");
            return Vec::new();
        };
        let Some((caps, num_hosts, _current)) = self
            .hidpp_request(idx, 0x00, &[])
            .and_then(|r| parse_hosts_info(r.get(4..)?))
        else {
            return Vec::new();
        };
        let can_name = caps & 0x01 != 0;
        let mut slots = Vec::new();
        for host in 0..num_hosts.min(6) {
            let Some((status, bus, name_len)) = self
                .hidpp_request(idx, 0x01, &[host, 0, 0])
                .and_then(|r| parse_host_descriptor(r.get(4..)?))
            else {
                slots.push(HostSlot { status: 0, bus: 0, name: String::new() });
                continue;
            };
            let mut name = Vec::new();
            let mut offset = 0usize;
            while can_name && status == 1 && offset < name_len.min(64) {
                // fn3 getHostFriendlyName(host, offset): [host, offset, 14 bytes]
                let Some(r) = self.hidpp_request(idx, 0x03, &[host, offset as u8, 0]) else { break };
                let take = 14.min(name_len - offset);
                match r.get(6..6 + take) {
                    Some(chunk) => name.extend_from_slice(chunk),
                    None => break,
                }
                offset += 14;
            }
            let name = String::from_utf8_lossy(&name).trim_end_matches('\0').to_string();
            tracing::debug!(host, status, bus, name = %name, "Host slot");
            slots.push(HostSlot { status, bus, name });
        }
        slots
    }

    /// Get Easy-Switch info: (num_hosts, current_host)
    pub fn get_easy_switch_info(&mut self) -> Option<(u8, u8)> {
        // Query CHANGE_HOST feature (0x1814)
        let change_host_index = self.get_feature_index(features::CHANGE_HOST)?;

        // Function 0: getHostInfo
        let resp = self.hidpp_request(change_host_index, 0x00, &[])?;

        if resp.len() < 6 {
            return None;
        }

        // Response: [4]=numHosts, [5]=currentHost
        let num_hosts = resp[4];
        let current_host = resp[5];

        Some((num_hosts, current_host))
    }

    /// Switch to a different paired host (Easy-Switch). On success the
    /// device answers nothing (it is already leaving); a HID++ error or a
    /// receiver error (asleep, away) means it stayed, and says so.
    /// The CHANGE_HOST (0x1814) feature index, for matching its events.
    pub fn change_host_index(&mut self) -> Option<u8> {
        self.feature_index(features::CHANGE_HOST)
            .or_else(|| self.get_feature_index(features::CHANGE_HOST))
    }

    pub fn set_current_host(&mut self, host_index: u8) -> Result<(), String> {
        let change_host_index = self
            .get_feature_index(features::CHANGE_HOST)
            .ok_or_else(|| "CHANGE_HOST feature (0x1814) not supported".to_string())?;
        let (num_hosts, current) = self.get_easy_switch_info().unwrap_or((3, 0xFF));
        if host_index >= num_hosts.max(1) {
            return Err(format!("There is no computer slot {}", host_index + 1));
        }
        if host_index == current {
            return Ok(());
        }
        tracing::info!(host_index, "Switching to Easy-Switch host slot");
        self.last_receiver_error = None;
        // fn1 setCurrentHost(host): one send, the silence is the success. The
        // single-request functions skip the Busy retry: a switch never goes
        // out twice, and a Busy answer is the device refusing it.
        let sent = if self.connection_type == ConnectionType::Bluetooth {
            self.long_request_once(change_host_index, 0x01, &[host_index])
        } else {
            self.short_request_once(change_host_index, 0x01, &[host_index], 1)
        };
        host_switch_result(sent, self.last_receiver_error)
    }
}

/// What the one setCurrentHost send says: the device answers nothing when it
/// leaves, so only an error answer (HID++ 2.0, or the receiver's for an
/// asleep or away device) means it stayed.
fn host_switch_result(sent: Result<Vec<u8>, Option<u8>>, receiver_error: Option<u8>) -> Result<(), String> {
    if let Err(Some(code)) = sent {
        return Err(format!("The device refused the switch (HID++ error 0x{code:02X})"));
    }
    if receiver_error.is_some() {
        return Err("The device is asleep or away".to_string());
    }
    Ok(())
}

#[cfg(test)]
impl HidppDevice {
    /// A device double on `device` (one end of a socket pair standing in for
    /// the hidraw node), in receiver slot 1. Its only feature is the thumb
    /// wheel, so a test can make it send a request.
    pub(crate) fn for_test(device: File) -> Self {
        Self {
            device,
            device_index: 0x01,
            connection_type: ConnectionType::Bolt,
            feature_table: std::collections::HashMap::new(),
            haptic_supported: false,
            haptic_feature_index: None,
            mx4_haptic_supported: false,
            mx4_haptic_feature_index: None,
            dpi_supported: false,
            dpi_feature_index: None,
            dpi_caps: None,
            smartshift_supported: false,
            smartshift_feature_index: None,
            smartshift_is_enhanced: false,
            battery_supported: false,
            battery_feature_index: None,
            is_unified_battery: false,
            reprog_controls_supported: false,
            reprog_controls_version: 0,
            reprog_controls_feature_index: None,
            thumbwheel_supported: true,
            thumbwheel_feature_index: Some(0x10),
            controls: Vec::new(),
            last_receiver_error: None,
            unit_id: None,
            firmware: None,
            gesture_button_seen: false,
            gesture_raw_xy_applied: false,
            device_path: PathBuf::from("/dev/hidraw-test"),
        }
    }
}

#[cfg(test)]
mod button_divert_tests {
    use std::collections::VecDeque;

    use super::*;

    #[derive(Debug, PartialEq)]
    struct Request {
        feature_index: u8,
        function: u8,
        params: Vec<u8>,
    }

    #[derive(Default)]
    struct MockButtonDivertIo {
        short_responses: VecDeque<Option<Vec<u8>>>,
        long_responses: VecDeque<Option<Vec<u8>>>,
        short_requests: Vec<Request>,
        long_requests: Vec<Request>,
    }

    impl ButtonDivertIo for MockButtonDivertIo {
        fn short_request(
            &mut self,
            feature_index: u8,
            function: u8,
            params: &[u8],
        ) -> Option<Vec<u8>> {
            self.short_requests.push(Request {
                feature_index,
                function,
                params: params.to_vec(),
            });
            self.short_responses.pop_front().flatten()
        }

        fn long_request(
            &mut self,
            feature_index: u8,
            function: u8,
            params: &[u8],
        ) -> Option<Vec<u8>> {
            self.long_requests.push(Request {
                feature_index,
                function,
                params: params.to_vec(),
            });
            self.long_responses.pop_front().flatten()
        }
    }

    // --- feature table read: a feature listed in two slots ---

    fn feature_reply(feature_id: u16) -> Vec<u8> {
        let mut response = vec![0; 7];
        response[4] = (feature_id >> 8) as u8;
        response[5] = (feature_id & 0xFF) as u8;
        response
    }

    /// A short table as a mouse lists it: root, feature set, device info,
    /// device name, battery, haptics, reprogrammable controls, DPI.
    const CLEAN_TABLE: [u16; 8] = [0x0000, 0x0001, 0x0003, 0x0005, 0x1004, 0x19B0, 0x1B04, 0x2201];
    /// The same read with the reply for slot 5 replaced by one meant for
    /// another client that asked for slot 6 at that moment: both processes
    /// on the node see every reply, and they rotate the same software ids.
    const SCRAMBLED_TABLE: [u16; 8] = [0x0000, 0x0001, 0x0003, 0x0005, 0x1004, 0x1B04, 0x1B04, 0x2201];
    /// Another disturbed read: this time the reply for slot 6 is the stray one.
    const SCRAMBLED_ELSEWHERE_TABLE: [u16; 8] = [0x0000, 0x0001, 0x0003, 0x0005, 0x1004, 0x19B0, 0x2201, 0x2201];

    fn table_reads(reads: &[&[u16]]) -> MockButtonDivertIo {
        MockButtonDivertIo {
            short_responses: reads.iter().flat_map(|read| read.iter().map(|&id| Some(feature_reply(id)))).collect(),
            ..Default::default()
        }
    }

    fn ids(replies: &[(u8, Vec<u8>)]) -> Vec<u16> {
        replies.iter().map(|(_, r)| u16::from_be_bytes([r[4], r[5]])).collect()
    }

    #[test]
    fn a_feature_listed_in_two_slots_is_found() {
        let scrambled: Vec<(u8, Vec<u8>)> =
            SCRAMBLED_TABLE.iter().enumerate().map(|(slot, &id)| (slot as u8, feature_reply(id))).collect();
        assert_eq!(duplicate_feature(&scrambled), Some((0x1B04, 5, 6)));
        let clean: Vec<(u8, Vec<u8>)> =
            CLEAN_TABLE.iter().enumerate().map(|(slot, &id)| (slot as u8, feature_reply(id))).collect();
        assert_eq!(duplicate_feature(&clean), None);
    }

    #[test]
    fn a_clean_feature_table_is_read_once() {
        let mut io = table_reads(&[&CLEAN_TABLE]);
        let replies = consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO).unwrap();
        assert_eq!(ids(&replies), CLEAN_TABLE);
        assert_eq!(io.short_requests.len(), 8);
    }

    /// IFeatureSet getCount leaves out the root feature in slot 0: a device
    /// that answers 7 has eight slots, and its last feature sits in slot 7.
    #[test]
    fn the_slot_after_the_count_is_read_too() {
        let mut io = table_reads(&[&CLEAN_TABLE]);
        let replies = consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO).unwrap();
        assert_eq!(replies.last().map(|(slot, _)| *slot), Some(7));
        assert_eq!(ids(&replies).last(), Some(&0x2201), "the last feature of the table");
    }

    #[test]
    fn a_scrambled_feature_table_is_read_again() {
        let mut io = table_reads(&[&SCRAMBLED_TABLE, &CLEAN_TABLE]);
        let replies = consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO).unwrap();
        assert_eq!(ids(&replies), CLEAN_TABLE, "the second read is the one that is used");
        assert_eq!(io.short_requests.len(), 16);
    }

    #[test]
    fn a_feature_table_that_stays_scrambled_is_not_used() {
        let mut io = table_reads(&[&SCRAMBLED_TABLE, &SCRAMBLED_ELSEWHERE_TABLE, &CLEAN_TABLE]);
        assert!(consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO).is_none());
        assert_eq!(io.short_requests.len(), 16, "read again once, not until it works");
    }

    /// Stray replies do not land in the same slots twice. Two reads that agree
    /// slot for slot are what the device itself lists, so a firmware that
    /// really has one feature in two slots connects as it did before the check.
    #[test]
    fn a_table_the_device_lists_the_same_way_twice_is_used() {
        let mut io = table_reads(&[&SCRAMBLED_TABLE, &SCRAMBLED_TABLE]);
        let replies = consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO)
            .expect("the device's own table, repeat included");
        assert_eq!(ids(&replies), SCRAMBLED_TABLE);
        assert_eq!(io.short_requests.len(), 16);
    }

    /// Agreement means every slot: a slot that answered in one read and
    /// stayed silent in the other leaves two different reads.
    #[test]
    fn two_reads_with_a_slot_silent_in_one_do_not_agree() {
        let mut second_read: Vec<Option<Vec<u8>>> = SCRAMBLED_TABLE.iter().map(|&id| Some(feature_reply(id))).collect();
        second_read.splice(2..3, [None, None]); // slot 2: asked twice, never answered
        let mut io = table_reads(&[&SCRAMBLED_TABLE]);
        io.short_responses.extend(second_read);
        assert!(consistent_feature_replies_with_io(&mut io, 1, 7, std::time::Duration::ZERO).is_none());
        assert_eq!(io.short_requests.len(), 17);
    }

    fn count_response(count: u8) -> Vec<u8> {
        let mut response = vec![0; 5];
        response[4] = count;
        response
    }

    fn control_response(cid: u16, flags: u8) -> Vec<u8> {
        let mut response = vec![0; 9];
        response[4] = (cid >> 8) as u8;
        response[5] = (cid & 0xFF) as u8;
        response[8] = flags;
        response
    }

    /// One unanswered getFeatureId is asked again; an answer on either
    /// attempt is used and a slot silent twice is given up, each with exactly
    /// the requests it took and no more.
    #[test]
    fn feature_id_is_asked_twice_before_a_slot_is_skipped() {
        let no_wait = std::time::Duration::ZERO;
        let reply = |id: u16| {
            let mut r = vec![0u8; 20];
            r[0] = 0x11;
            r[2] = 0x01;
            r[4] = (id >> 8) as u8;
            r[5] = id as u8;
            r
        };

        // Answered first time: one request.
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from(vec![Some(reply(0x19B0))]),
            ..Default::default()
        };
        assert_eq!(feature_id_reply_with_io(&mut io, 0x01, 7, no_wait), Some(reply(0x19B0)));
        assert_eq!(io.short_requests.len(), 1);
        assert_eq!((io.short_requests[0].function, &io.short_requests[0].params[..]), (0x01, &[7, 0, 0][..]));

        // Silent once, answered on the retry: two requests, same slot.
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from(vec![None, Some(reply(0x19B0))]),
            ..Default::default()
        };
        assert_eq!(feature_id_reply_with_io(&mut io, 0x01, 7, no_wait), Some(reply(0x19B0)));
        assert_eq!(io.short_requests.len(), 2);
        assert!(io.short_requests.iter().all(|r| r.feature_index == 0x01 && r.params == [7, 0, 0]));

        // Silent twice: skipped after exactly two requests.
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from(vec![None, None]),
            ..Default::default()
        };
        assert_eq!(feature_id_reply_with_io(&mut io, 0x01, 7, no_wait), None);
        assert_eq!(io.short_requests.len(), 2);
    }

    #[test]
    fn list_controls_decodes_every_index_and_skips_bad_replies() {
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from(vec![
                Some(count_response(3)),
                Some(control_response(0x00C3, 0x31)),
                None,
                Some(control_response(0x01A0, 0x20)),
            ]),
            ..Default::default()
        };
        let controls = list_controls_with_io(&mut io, 0x0B);
        assert_eq!(controls.iter().map(|c| c.cid).collect::<Vec<_>>(), vec![0x00C3, 0x01A0]);
        assert!(controls[0].divertable() && controls[0].mouse_button());
        assert_eq!(io.short_requests.len(), 4);
        assert_eq!(io.short_requests[1].params, vec![0, 0, 0]);
        assert_eq!(io.short_requests[3].params, vec![2, 0, 0]);
        assert!(io.long_requests.is_empty(), "the inventory scan must never write");
    }

    #[test]
    fn every_request_gets_its_own_software_id_outside_the_reserved_ones() {
        let ids: Vec<u8> = (0..300).map(|_| next_software_id()).collect();
        assert!(ids.iter().all(|id| (2..=13).contains(id)), "not 0, 1 (kernel) or 0x0E (haptic play)");
        assert!(ids.windows(2).all(|w| w[0] != w[1]), "two requests in a row never share an id");
    }

    #[test]
    fn an_error_is_ours_only_when_it_echoes_our_request() {
        // The owner's MX Master 4 log: another program's request to feature
        // index 0x27 fn 2 (software id 1) failed while ours was pending.
        let foreign = [0x11, 0x02, 0xFF, 0x27, 0x21, 0x05, 0x00];
        assert!(!answers_request(&foreign, 0x13, 0x21));
        assert!(!answers_request(&foreign, 0x27, 0x31));
        assert!(answers_request(&foreign, 0x27, 0x21));
        let parked = [0x10, 0x01, 0x8F, 0x00, 0x0D, 0x04, 0x00];
        assert!(answers_request(&parked, 0x00, 0x0D));
        assert!(!answers_request(&parked, 0x09, 0x0D));
        assert!(!answers_request(&parked[..4], 0x00, 0x0D));
    }

    #[test]
    fn receiver_errors_are_recognised_only_for_our_device() {
        // 10 01 8F 00 0D 04 00: receiver says device 1 is paired but not linked
        let parked = [0x10, 0x01, 0x8F, 0x00, 0x0D, 0x04, 0x00];
        assert_eq!(receiver_error_code(&parked, 1), Some(RECEIVER_ERR_CONNECT_FAIL));
        assert_eq!(receiver_error_code(&parked, 2), None);
        let mouse_motion = [0x02, 0x01, 0x8F, 0x00, 0x0D, 0x04, 0x00];
        assert_eq!(receiver_error_code(&mouse_motion, 1), None);
        assert_eq!(receiver_error_code(&parked[..5], 1), None);
    }

    #[test]
    fn unit_id_is_read_big_endian_and_zero_means_none() {
        let reply = [0x11, 0x02, 0x03, 0x01, 0x03, 0x12, 0x34, 0xAB, 0xCD, 0x00, 0x03];
        assert_eq!(parse_unit_id(&reply), Some(0x1234ABCD));
        assert_eq!(parse_unit_id(&[0x11, 0x02, 0x03, 0x01, 0x03, 0, 0, 0, 0]), None);
        assert_eq!(parse_unit_id(&reply[..8]), None);
    }

    #[test]
    fn firmware_entities_decode_like_solaar() {
        // MX Master 4 getFwInfo payloads (HID++ byte 4 on).
        let main = [0x00, 0x52, 0x42, 0x4D, 0x27, 0x00, 0x00, 0x15, 0x00, 0xB0, 0x42];
        assert_eq!(parse_firmware_entity(&main).as_deref(), Some("RBM 27.00.B0015"));
        let boot = [0x01, 0x4C, 0x44, 0x00, 0x04, 0x00, 0x00, 0x00];
        assert_eq!(parse_firmware_entity(&boot), None);
        let hw = [0x02, 0x48, 0x57, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(parse_firmware_entity(&hw), None);
        assert_eq!(parse_firmware_entity(&[0x00, 0x52, 0x42, 0x4D, 0x12, 0x03, 0x00, 0x00]).as_deref(), Some("RBM 12.03"));
    }

    #[test]
    fn pairing_register_kind() {
        let kb = [0x11, 0xFF, 0x83, 0xB5, 0x51, 0x01, 0x78, 0xB3, 0x58, 0xF0, 0x62, 0x88, 0x01];
        assert_eq!(parse_pairing_kind(true, &kb), Some(1));
        let mouse = [0x11, 0xFF, 0x83, 0xB5, 0x52, 0x02, 0x42, 0xB0, 0x37, 0xFC, 0x2B, 0x99, 0x02];
        assert_eq!(parse_pairing_kind(true, &mouse), Some(2));
        let unifying = [0x11, 0xFF, 0x83, 0xB5, 0x20, 0x07, 0x08, 0x40, 0x82, 0x04, 0x00, 0x01, 0x07];
        assert_eq!(parse_pairing_kind(false, &unifying), Some(1));
        assert_eq!(parse_pairing_kind(true, &[0x10, 0xFF, 0x8F, 0x83, 0xB5, 0x08, 0x00]), None);
        // Captured on the owner's receivers: MX Keys S is WPID B378, the
        // mouse slot B042 (MX Master 4 family).
        assert_eq!(parse_pairing_info(true, &kb), Some((1, 0xB378)));
        assert_eq!(parse_pairing_info(true, &mouse), Some((2, 0xB042)));
        assert_eq!(parse_pairing_info(false, &unifying), Some((1, 0x4082)));
        // Captured: `11 ff 83 b5 61 01 09 4d 58 20 4b 45 59 53 20 53 00..`.
        let name = [0x11, 0xFF, 0x83, 0xB5, 0x61, 0x01, 0x09, b'M', b'X', b' ', b'K', b'E', b'Y', b'S', b' ', b'S', 0, 0, 0, 0];
        assert_eq!(parse_codename(true, &name).as_deref(), Some("MX KEYS S"));
        assert_eq!(parse_codename(true, &name[..6]), None);
    }

    #[test]
    fn backlight_state_decodes_config_and_info() {
        // Solaar capture's fields: options 0x0D (WOW + PWR_SAVE, Automatic),
        // caps 0x38, level 0, 55 s / 55 s / 300 s; info 8 levels, 5 lit, status 2.
        let config = [0x01, 0x0D, 0x38, 0x01, 0x00, 0x00, 0x0B, 0x00, 0x0B, 0x00, 0x3C, 0x00];
        let s = parse_backlight(&config, Some(&[8, 5, 2, 0])).unwrap();
        assert!(s.enabled && s.automatic_supported());
        assert_eq!((s.mode, s.level, s.levels, s.status), (1, 5, 8, Some(2)));
        assert_eq!((s.dho, s.dhi, s.dpow), (11, 11, 60));
        // No fn 2: 8 levels and the stored level.
        let s2 = parse_backlight(&[1, 0x18, 0x20, 1, 0, 4, 1, 0, 1, 0, 1, 0], None).unwrap();
        assert_eq!((s2.mode, s2.level, s2.levels, s2.status), (3, 4, 8, None));
        assert!(!s2.automatic_supported());
        assert!(parse_backlight(&config[..8], None).is_none());
    }

    #[test]
    fn backlight_state_from_an_mx_keys_s() {
        // Captured 2026-09-24 over Bolt: Manual, level 7 of 8, 30 min stay-on.
        let config = [0x01, 0x19, 0x3D, 0x03, 0x00, 0x07, 0x68, 0x01, 0x68, 0x01, 0x68, 0x01];
        let info = [0x08, 0x07, 0x05, 0x00, 0x03, 0x00, 0x06, 0x00, 0x3C, 0x00];
        let s = parse_backlight(&config, Some(&info)).unwrap();
        assert_eq!((s.mode, s.level, s.levels, s.status), (3, 7, 8, Some(5)));
        assert!(s.automatic_supported());
        assert_eq!((s.dho * 5, s.dhi * 5, s.dpow * 5), (1800, 1800, 1800));
        // Re-writing it unchanged sends back what the keyboard reported.
        assert_eq!(s.config_params(), [1, 0x19, 0xFF, 7, 0x68, 0x01, 0x68, 0x01, 0x68, 0x01]);
    }

    #[test]
    fn backlight_write_payload() {
        let config = [0x01, 0x0D, 0x38, 0x01, 0x00, 0x00, 0x0B, 0x00, 0x0B, 0x00, 0x3C, 0x00];
        let mut s = parse_backlight(&config, Some(&[8, 5, 2, 0])).unwrap();
        // Automatic: level goes out as 0, durations preserved.
        assert_eq!(s.config_params(), [1, 0x0D, 0xFF, 0, 11, 0, 11, 0, 60, 0]);
        s.mode = 3;
        s.stored_level = 5;
        assert_eq!(s.config_params(), [1, 0x1D, 0xFF, 5, 11, 0, 11, 0, 60, 0]);
        // Set by the keys (mode 2) cannot be written: goes back as Automatic.
        s.mode = 2;
        assert_eq!(s.config_params()[1], 0x0D);
        s.mode = 3;
        s.dpow = backlight_duration_units(7201);
        assert_eq!(&s.config_params()[8..], &[0xA0, 0x05]);
        assert_eq!(backlight_duration_units(1), 1);
        assert_eq!(backlight_duration_units(0), 1);
        assert_eq!(backlight_duration_units(30), 6);
        assert_eq!(backlight_duration_units(31), 7);
    }

    #[test]
    fn unified_status_reads_the_charging_byte_not_external_power() {
        // Captured MX Keys S on USB power, fully charged.
        assert_eq!(decode_unified_status(&[0x64, 0x08, 0x03, 0x01]), Some((100, false)));
        // Cable in but the status byte says discharging: not charging.
        assert_eq!(decode_unified_status(&[0x50, 0x04, 0x00, 0x01]), Some((80, false)));
        assert_eq!(decode_unified_status(&[0x37, 0x04, 0x01, 0x00]), Some((55, true)));
        assert_eq!(decode_unified_status(&[0x5A, 0x08, 0x02, 0x02]), Some((90, true)));
        assert_eq!(decode_unified_status(&[0x14, 0x02, 0x04, 0x01]), Some((20, false)));
        assert_eq!(decode_unified_status(&[0x00, 0x02]), None);
    }

    #[test]
    fn unified_battery_percent_falls_back_to_level_flags() {
        assert_eq!(unified_battery_percent(73, 0x04), 73);
        assert_eq!(unified_battery_percent(0, 0x08), 90);
        assert_eq!(unified_battery_percent(0, 0x04), 55);
        assert_eq!(unified_battery_percent(0, 0x02), 20);
        assert_eq!(unified_battery_percent(0, 0x01), 5);
        assert_eq!(unified_battery_percent(0, 0x00), 0);
    }

    #[test]
    fn list_controls_without_count_is_empty() {
        let mut io = MockButtonDivertIo::default();
        assert!(list_controls_with_io(&mut io, 0x0B).is_empty());
    }

    #[test]
    fn batch_divert_scans_controls_once_and_returns_only_successful_cids() {
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from([
                Some(count_response(4)),
                Some(control_response(0x0050, 0x20)),
                Some(control_response(0x0051, 0x20)),
                Some(control_response(0x0052, 0x00)),
                None,
            ]),
            long_responses: VecDeque::from([Some(vec![0; 9]), None]),
            ..Default::default()
        };

        let diverted =
            set_button_diverts_with_io(&mut io, 0x0A, &[0x0050, 0x0051, 0x0052, 0x0050], true);

        assert_eq!(diverted, vec![0x0050]);
        assert_eq!(io.short_requests.len(), 5);
        assert_eq!(io.short_requests[0].function, 0x00);
        assert_eq!(
            io.short_requests[1..]
                .iter()
                .map(|request| request.params.clone())
                .collect::<Vec<_>>(),
            vec![vec![0, 0, 0], vec![1, 0, 0], vec![2, 0, 0], vec![3, 0, 0]]
        );
        assert_eq!(
            io.long_requests,
            vec![
                Request {
                    feature_index: 0x0A,
                    function: 0x03,
                    params: vec![0x00, 0x50, 0x03, 0x00, 0x00],
                },
                Request {
                    feature_index: 0x0A,
                    function: 0x03,
                    params: vec![0x00, 0x51, 0x03, 0x00, 0x00],
                },
            ]
        );
    }

    #[test]
    fn batch_divert_stops_when_control_count_is_unavailable() {
        let mut io = MockButtonDivertIo {
            short_responses: VecDeque::from([None]),
            ..Default::default()
        };

        let diverted = set_button_diverts_with_io(&mut io, 0x0A, &[0x0050], true);

        assert!(diverted.is_empty());
        assert_eq!(io.short_requests.len(), 1);
        assert!(io.long_requests.is_empty());
    }

    #[test]
    fn batch_divert_skips_io_for_an_empty_request() {
        let mut io = MockButtonDivertIo::default();

        let diverted = set_button_diverts_with_io(&mut io, 0x0A, &[], true);

        assert!(diverted.is_empty());
        assert!(io.short_requests.is_empty());
        assert!(io.long_requests.is_empty());
    }
}

#[cfg(test)]
mod host_switch_tests {
    use super::*;

    /// "Busy, then silence" read as success once the Busy retry ran: the
    /// first answer of the single send must decide.
    #[test]
    fn a_busy_answer_is_a_refusal_not_a_retried_success() {
        let mut sends = 0;
        let retried = retry_once_if_busy(std::time::Duration::ZERO, || {
            sends += 1;
            if sends == 1 { Err(Some(HIDPP_ERR_BUSY)) } else { Err(None) }
        });
        assert_eq!((retried, sends), (None, 2), "the retry path sends twice and hides the Busy");

        let refused = host_switch_result(Err(Some(HIDPP_ERR_BUSY)), None).unwrap_err();
        assert!(refused.contains("0x08"), "{refused}");
    }

    #[test]
    fn silence_is_the_switch_and_a_receiver_error_means_it_stayed() {
        assert_eq!(host_switch_result(Err(None), None), Ok(()));
        assert_eq!(host_switch_result(Ok(vec![0x10, 0x01, 0x05, 0x12, 0, 0, 0]), None), Ok(()));
        assert!(host_switch_result(Err(None), Some(RECEIVER_ERR_CONNECT_FAIL)).is_err());
        assert!(host_switch_result(Err(Some(0x02)), None).is_err());
    }
}

#[cfg(test)]
mod thumbwheel_info_tests {
    use super::ThumbwheelInfo;

    #[test]
    fn parses_resolutions_as_big_endian_words() {
        let info = ThumbwheelInfo::parse(&[0x00, 0x12, 0x00, 0x78, 0x01, 0x0F, 0xAA]).unwrap();
        assert_eq!(info.native_resolution, 18);
        assert_eq!(info.diverted_resolution, 120);
        assert_eq!(info.default_direction, 1);
        assert_eq!(info.capabilities, 0x0F);
        assert_eq!(ThumbwheelInfo::parse(&[0; 5]), None, "short reply");
    }
}

#[cfg(test)]
mod request_robustness_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rotation_skips_reserved_ids() {
        // 0 notifications, 1 wake ping, 0x0E haptic play, 0x0F firmware.
        let never = [0x00, 0x01, 0x0E, 0x0F];
        for counter in 0..=u8::MAX {
            let id = software_id_for(counter);
            assert!(!never.contains(&id), "counter {counter} gave reserved id {id:#04x}");
        }
        assert!((0..300).map(|_| next_software_id()).all(|id| !never.contains(&id)));
    }

    #[test]
    fn reply_matching_holds_across_the_counter_wrap() {
        let (before, after) = (software_id_for(u8::MAX), software_id_for(0));
        assert_ne!(before, after, "the requests either side of the wrap differ");
        let reply_before = [0x11, 0x02, 0x0B, 0x30 | before, 0x00, 0x50, 0x00];
        assert!(is_reply_to(&reply_before, 0x02, 0x0B, 0x30 | before));
        assert!(!is_reply_to(&reply_before, 0x02, 0x0B, 0x30 | after));
        let reply_after = [0x10, 0x02, 0x0B, 0x30 | after, 0x00, 0x00, 0x00];
        assert!(is_reply_to(&reply_after, 0x02, 0x0B, 0x30 | after));
        // A mouse-motion report (0x02) is never a reply, whatever its bytes.
        assert!(!is_reply_to(&[0x02, 0x02, 0x0B, 0x30 | after, 0, 0, 0], 0x02, 0x0B, 0x30 | after));
    }

    /// Fails its first `broken` writes with `kind`, then accepts everything.
    struct FlakyWriter {
        broken: usize,
        kind: std::io::ErrorKind,
        writes: usize,
    }

    impl Write for FlakyWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            if self.writes <= self.broken {
                return Err(self.kind.into());
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn flaky(broken: usize, kind: std::io::ErrorKind) -> FlakyWriter {
        FlakyWriter { broken, kind, writes: 0 }
    }

    #[test]
    fn broken_pipe_writes_are_retried_three_times() {
        let mut w = flaky(3, std::io::ErrorKind::BrokenPipe);
        assert!(write_report(&mut w, &[0x10; 7], Duration::ZERO).is_ok());
        assert_eq!(w.writes, 4, "the first try and three retries");

        let mut w = flaky(4, std::io::ErrorKind::BrokenPipe);
        let err = write_report(&mut w, &[0x10; 7], Duration::ZERO).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(w.writes, 4, "gives up after three retries");
    }

    #[test]
    fn other_write_errors_fail_at_once() {
        let mut w = flaky(1, std::io::ErrorKind::PermissionDenied);
        assert!(write_report(&mut w, &[0x10; 7], Duration::ZERO).is_err());
        assert_eq!(w.writes, 1);
    }

    #[test]
    fn a_busy_reply_is_retried_once() {
        let mut calls = 0;
        let reply = retry_once_if_busy(Duration::ZERO, || {
            calls += 1;
            if calls == 1 { Err(Some(HIDPP_ERR_BUSY)) } else { Ok(vec![0x10]) }
        });
        assert_eq!((reply, calls), (Some(vec![0x10]), 2));

        let mut calls = 0;
        let reply = retry_once_if_busy(Duration::ZERO, || {
            calls += 1;
            Err::<Vec<u8>, _>(Some(HIDPP_ERR_BUSY))
        });
        assert_eq!((reply, calls), (None, 2), "busy twice: only one retry");
    }

    /// HID++ 2.0 numbers Busy 0x08; 0x06 is "invalid feature index", which a
    /// second send cannot fix.
    #[test]
    fn the_wire_code_for_busy_is_0x08_not_0x06() {
        let mut calls = 0;
        let reply = retry_once_if_busy(Duration::ZERO, || {
            calls += 1;
            if calls == 1 { Err(Some(0x08)) } else { Ok(vec![0x10]) }
        });
        assert_eq!((reply, calls), (Some(vec![0x10]), 2), "0x08 is Busy: retried once");

        let mut calls = 0;
        let reply = retry_once_if_busy(Duration::ZERO, || {
            calls += 1;
            if calls == 1 { Err(Some(0x06)) } else { Ok(vec![0x10]) }
        });
        assert_eq!((reply, calls), (None, 1), "0x06 is invalid feature index: not retried");
    }

    #[test]
    fn other_failures_are_not_retried() {
        for failure in [Some(0x05), Some(0x02), None] {
            let mut calls = 0;
            let reply = retry_once_if_busy(Duration::ZERO, || {
                calls += 1;
                Err::<Vec<u8>, _>(failure)
            });
            assert_eq!((reply, calls), (None, 1), "{failure:?}");
        }
    }
}
