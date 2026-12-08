//! Haptic manager
//!
//! High-level API for haptic feedback, managing device connection,
//! debouncing, reconnection, and delegation to HidppDevice.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::device::HidppDevice;
use super::error::HapticError;
use super::patterns::*;

/// Connection state for graceful fallback handling
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionState {
    /// No connection attempted yet
    #[default]
    NotConnected,
    /// Successfully connected to device
    Connected,
    /// Device was connected but is now disconnected (IO error, sleep, unplug)
    Disconnected,
    /// Waiting for cooldown before attempting reconnection
    Cooldown,
}

/// Reconnection cooldown in milliseconds (5 seconds)
const RECONNECT_COOLDOWN_MS: u64 = 5000;


/// Default slice debounce time (milliseconds)
const DEFAULT_SLICE_DEBOUNCE_MS: u64 = 20;

/// Default re-entry debounce time (milliseconds)
const DEFAULT_REENTRY_DEBOUNCE_MS: u64 = 50;

/// Default master haptic intensity (0-100), matching `HapticConfig`.
const DEFAULT_INTENSITY: u8 = 70;

/// HID++ haptic manager
pub struct HapticManager {
    /// Optional HID++ device connection
    device: Option<HidppDevice>,
    /// Default haptic pattern (fallback)
    default_pattern: Mx4HapticPattern,
    /// Per-event pattern configuration
    pub(crate) per_event: PerEventPattern,
    /// Whether haptics are enabled
    enabled: bool,
    /// Master haptic strength, 0-100. On the MX Master 4 (fixed firmware
    /// waveforms) this is a gate: 0 silences haptics, non-zero plays at native
    /// amplitude. On legacy force-feedback devices it scales pulse amplitude.
    intensity: u8,
    /// Whether the window-switch haptic is enabled (independent of `enabled`,
    /// which gates all haptics)
    window_switch_enabled: bool,
    /// Whether the monitor-switch haptic is enabled (independent of `enabled`)
    monitor_switch_enabled: bool,
    /// Last pulse timestamp for debouncing (milliseconds)
    last_pulse_ms: u64,
    /// Divert the gesture button with raw XY (directional gestures on), so
    /// the reconnect divert applies the same flags as the first one.
    gesture_raw_xy: bool,
    /// Connection state for reconnection logic
    connection_state: ConnectionState,
    /// Timestamp of last disconnect/failure for cooldown
    last_disconnect_ms: u64,
    /// Minimum time between pulses (milliseconds)
    debounce_ms: u64,
    /// Slice-specific debounce time (milliseconds)
    slice_debounce_ms: u64,
    /// Re-entry detection debounce time (milliseconds)
    reentry_debounce_ms: u64,
    /// Last slice change timestamp (milliseconds)
    pub(crate) last_slice_change_ms: u64,
    /// Last slice index for re-entry detection (None = no previous slice)
    pub(crate) last_slice_index: Option<u8>,
    /// Pre-allocated short message buffer for low-latency sends
    pub(crate) _short_msg_buffer: [u8; 7],
    /// Timestamp of last successful host switch (suppresses reconnection)
    last_host_switch_ms: u64,
    /// Events switched off in Settings (`HapticEvent::config_key`).
    events_off: std::collections::HashSet<&'static str>,
    /// Quiet while gaming mode is on (`haptics.mute_in_games`).
    mute_in_games: bool,
    /// Quiet while a muted app is in front (set by the focus loop).
    app_muted: bool,
    /// Gaming mode is on (set by GamingMode).
    gaming_active: bool,
    /// Motor strength and Sense Panel force Settings asks for (None = leave
    /// the mouse as it is).
    level: Option<u8>,
    panel_force: Option<u8>,
    /// Bumped every time `connect()` establishes a device connection, so a
    /// same-node reconnect can be told apart from a connection that never
    /// dropped (issue #192).
    connection_generation: u64,
}

/// Why a Test pulse did not play (TriggerHapticPattern's answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutcome {
    Played,
    /// Haptic feedback is off in Settings.
    Off,
    /// No mouse, or one without a haptic motor.
    NoMotor,
    /// The mouse is asleep or on another computer.
    Unreachable,
}

impl TestOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            TestOutcome::Played => "",
            TestOutcome::Off => "off",
            TestOutcome::NoMotor => "no_motor",
            TestOutcome::Unreachable => "unreachable",
        }
    }
}

/// Events switched off by a config: the explicit `false`s plus the default-off ones.
fn events_off(config: &crate::config::HapticConfig) -> std::collections::HashSet<&'static str> {
    HapticEvent::ALL
        .iter()
        .map(|e| e.config_key())
        .filter(|k| !config.event_enabled(k))
        .collect()
}

impl HapticManager {
    /// Create a new haptic manager without device connection
    pub fn new(enabled: bool) -> Self {
        Self {
            device: None,
            default_pattern: Mx4HapticPattern::SubtleCollision,
            per_event: PerEventPattern::default(),
            enabled,
            intensity: DEFAULT_INTENSITY,
            window_switch_enabled: true,
            monitor_switch_enabled: true,
            last_pulse_ms: 0,
            gesture_raw_xy: false,
            connection_state: ConnectionState::NotConnected,
            last_disconnect_ms: 0,
            debounce_ms: 20,
            slice_debounce_ms: DEFAULT_SLICE_DEBOUNCE_MS,
            reentry_debounce_ms: DEFAULT_REENTRY_DEBOUNCE_MS,
            last_slice_change_ms: 0,
            last_slice_index: None,
            _short_msg_buffer: [0u8; 7],
            last_host_switch_ms: 0,
            events_off: ["macro_start", "macro_finish"].into_iter().collect(),
            mute_in_games: true,
            app_muted: false,
            gaming_active: false,
            level: None,
            panel_force: None,
            connection_generation: 0,
        }
    }

    /// Create a haptic manager from configuration
    ///
    /// This is the preferred way to initialize HapticManager with user settings.
    pub fn from_config(config: &crate::config::HapticConfig) -> Self {
        Self {
            device: None,
            default_pattern: Mx4HapticPattern::from_name(&config.default_pattern),
            per_event: PerEventPattern {
                menu_appear: Mx4HapticPattern::from_name(&config.per_event.menu_appear),
                slice_change: Mx4HapticPattern::from_name(&config.per_event.slice_change),
                confirm: Mx4HapticPattern::from_name(&config.per_event.confirm),
                invalid: Mx4HapticPattern::from_name(&config.per_event.invalid),
                window_switch: Mx4HapticPattern::from_name(&config.per_event.window_switch),
                monitor_switch: Mx4HapticPattern::from_name(&config.per_event.monitor_switch),
                gesture_tick: Mx4HapticPattern::from_name(&config.per_event.gesture_tick),
                dpi_change: Mx4HapticPattern::from_name(&config.per_event.dpi_change),
                macro_start: Mx4HapticPattern::from_name(&config.per_event.macro_start),
                macro_finish: Mx4HapticPattern::from_name(&config.per_event.macro_finish),
                low_battery: Mx4HapticPattern::from_name(&config.per_event.low_battery),
                host_arrive: Mx4HapticPattern::from_name(&config.per_event.host_arrive),
            },
            enabled: config.enabled,
            intensity: config.intensity.clamp(0, 100),
            window_switch_enabled: config.window_switch_enabled,
            monitor_switch_enabled: config.monitor_switch_enabled,
            last_pulse_ms: 0,
            gesture_raw_xy: false,
            connection_state: ConnectionState::NotConnected,
            last_disconnect_ms: 0,
            debounce_ms: config.debounce_ms,
            slice_debounce_ms: config.slice_debounce_ms,
            reentry_debounce_ms: config.reentry_debounce_ms,
            last_slice_change_ms: 0,
            last_slice_index: None,
            _short_msg_buffer: [0u8; 7],
            last_host_switch_ms: 0,
            events_off: events_off(config),
            mute_in_games: config.mute_in_games,
            app_muted: false,
            gaming_active: false,
            level: config.level,
            panel_force: config.panel_force,
            connection_generation: 0,
        }
    }

    /// Update settings from configuration (for hot-reload)
    pub fn update_from_config(&mut self, config: &crate::config::HapticConfig) {
        self.default_pattern = Mx4HapticPattern::from_name(&config.default_pattern);
        self.per_event = PerEventPattern {
            menu_appear: Mx4HapticPattern::from_name(&config.per_event.menu_appear),
            slice_change: Mx4HapticPattern::from_name(&config.per_event.slice_change),
            confirm: Mx4HapticPattern::from_name(&config.per_event.confirm),
            invalid: Mx4HapticPattern::from_name(&config.per_event.invalid),
            window_switch: Mx4HapticPattern::from_name(&config.per_event.window_switch),
            monitor_switch: Mx4HapticPattern::from_name(&config.per_event.monitor_switch),
            gesture_tick: Mx4HapticPattern::from_name(&config.per_event.gesture_tick),
            dpi_change: Mx4HapticPattern::from_name(&config.per_event.dpi_change),
            macro_start: Mx4HapticPattern::from_name(&config.per_event.macro_start),
            macro_finish: Mx4HapticPattern::from_name(&config.per_event.macro_finish),
            low_battery: Mx4HapticPattern::from_name(&config.per_event.low_battery),
            host_arrive: Mx4HapticPattern::from_name(&config.per_event.host_arrive),
        };
        self.enabled = config.enabled;
        self.intensity = config.intensity.clamp(0, 100);
        self.window_switch_enabled = config.window_switch_enabled;
        self.monitor_switch_enabled = config.monitor_switch_enabled;
        self.debounce_ms = config.debounce_ms;
        self.slice_debounce_ms = config.slice_debounce_ms;
        self.reentry_debounce_ms = config.reentry_debounce_ms;
        self.events_off = events_off(config);
        self.mute_in_games = config.mute_in_games;
        self.level = config.level;
        self.panel_force = config.panel_force;
        self.apply_device_haptics();

        tracing::debug!(
            default_pattern = %self.default_pattern,
            enabled = self.enabled,
            intensity = self.intensity,
            debounce_ms = self.debounce_ms,
            slice_debounce_ms = self.slice_debounce_ms,
            reentry_debounce_ms = self.reentry_debounce_ms,
            "Haptic settings updated from config"
        );
    }

    /// Attempt to connect to MX Master 4
    ///
    /// Returns Ok(true) if connected, Ok(false) if no device found.
    /// This is NOT an error - haptics are optional.
    pub fn connect(&mut self) -> Result<bool, HapticError> {
        match HidppDevice::open() {
            Some(device) => {
                let haptic_supported = device.haptic_supported();
                let connection = device.connection_type();
                self.device = Some(device);
                self.connection_state = ConnectionState::Connected;
                self.bump_connection_generation();
                self.apply_device_haptics();

                if haptic_supported {
                    tracing::info!(
                        connection = %connection,
                        "Haptic feedback enabled"
                    );
                } else {
                    tracing::info!(
                        connection = %connection,
                        "Connected but haptic feature not found"
                    );
                }

                Ok(true)
            }
            None => {
                tracing::debug!("No MX Master 4 found, haptics disabled");
                // A device whose hidraw node is gone (receiver unplugged) can
                // never answer again: let go of it, so the link reads offline
                // and nothing writes to the dead node (issue #225). A device
                // that only timed out keeps its node and its handle, which a
                // sleeping mouse wakes up on (issue #102).
                if self.device.as_ref().is_some_and(|d| d.node_gone()) {
                    tracing::info!("HID++ device node is gone, dropping its handle");
                    self.device = None;
                }
                self.connection_state = ConnectionState::NotConnected;
                Ok(false)
            }
        }
    }

    /// Whether the gesture button is diverted with raw XY (directional
    /// gestures on): every divert, including the reconnect one, applies it.
    pub fn set_gesture_raw_xy(&mut self, enabled: bool) {
        self.gesture_raw_xy = enabled;
    }

    /// Divert gesture buttons so HID++ notifications are sent
    pub fn divert_buttons(&mut self) -> Result<u8, HapticError> {
        match &mut self.device {
            Some(device) => device.divert_buttons(self.gesture_raw_xy),
            None => {
                tracing::debug!("No device connected, cannot divert buttons");
                Ok(0)
            }
        }
    }

    /// Divert a single button by CID for macro interception
    pub fn divert_single_button(&mut self, cid: u16) -> Result<bool, HapticError> {
        match &mut self.device {
            Some(device) => device.divert_single_button(cid),
            None => Ok(false),
        }
    }

    /// Divert multiple controls with one REPROG_CONTROLS_V4 control scan.
    ///
    /// Returns the CIDs which were found, divertable, and successfully updated.
    /// The result is connection-scoped: callers must repeat it after reconnect
    /// because button diverts are volatile.
    pub fn divert_buttons_by_cid(&mut self, cids: &[u16]) -> Result<Vec<u16>, HapticError> {
        match &mut self.device {
            Some(device) => device.set_button_diverts(cids, true),
            None => Ok(Vec::new()),
        }
    }

    /// Unit id of the connected device (DEVICE_INFORMATION), if known.
    pub fn unit_id(&self) -> Option<u32> {
        self.device.as_ref().and_then(|d| d.unit_id())
    }

    /// Main firmware versions of the connected device (read once, cached).
    pub fn firmware(&mut self) -> Vec<String> {
        self.device.as_mut().map(|d| d.firmware()).unwrap_or_default()
    }

    /// The device's REPROG_CONTROLS_V4 inventory (a fresh read-only scan);
    /// empty without a connected device or without the feature.
    pub fn list_controls(&mut self) -> Vec<crate::hidpp::controls::ControlInfo> {
        match &mut self.device {
            Some(device) => device.list_controls(),
            None => Vec::new(),
        }
    }

    /// Enable or disable the volatile divert for a single button by CID.
    pub fn set_button_divert(&mut self, cid: u16, divert: bool) -> Result<bool, HapticError> {
        match &mut self.device {
            Some(device) => device.set_button_divert(cid, divert),
            None => Ok(false),
        }
    }

    /// Handle device disconnection gracefully
    fn handle_disconnect(&mut self) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        // Only log once when transitioning to disconnected state
        if self.connection_state == ConnectionState::Connected {
            tracing::warn!("Haptic device disconnected, will attempt reconnection after cooldown");
        }

        self.device = None;
        self.connection_state = ConnectionState::Disconnected;
        self.last_disconnect_ms = now;
    }

    /// Attempt to reconnect if device was disconnected and cooldown has passed
    pub fn reconnect_if_needed(&mut self) -> bool {
        // Only reconnect if we were previously connected but lost connection
        if self.connection_state != ConnectionState::Disconnected
            && self.connection_state != ConnectionState::Cooldown
        {
            return self.connection_state == ConnectionState::Connected;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        // Check if cooldown has passed
        if now.saturating_sub(self.last_disconnect_ms) < RECONNECT_COOLDOWN_MS {
            self.connection_state = ConnectionState::Cooldown;
            return false;
        }

        // Attempt reconnection
        tracing::debug!("Attempting haptic device reconnection");

        match self.connect() {
            Ok(true) => {
                tracing::info!("Haptic device reconnected successfully");
                // Re-divert buttons after reconnect (divert is volatile)
                match self.divert_buttons() {
                    Ok(n) if n > 0 => tracing::info!(count = n, "Re-diverted buttons after reconnect"),
                    Ok(_) => tracing::debug!("No buttons to re-divert after reconnect"),
                    Err(e) => tracing::warn!(error = %e, "Failed to re-divert buttons after reconnect"),
                }
                true
            }
            Ok(false) => {
                // No device found, go back to cooldown
                self.connection_state = ConnectionState::Cooldown;
                self.last_disconnect_ms = now;
                false
            }
            Err(e) => {
                tracing::debug!(error = %e, "Reconnection failed");
                self.connection_state = ConnectionState::Cooldown;
                self.last_disconnect_ms = now;
                false
            }
        }
    }

    /// Get current connection state
    pub fn connection_state(&self) -> ConnectionState {
        self.connection_state
    }

    /// Check if haptic feedback is available
    pub fn is_available(&self) -> bool {
        self.device
            .as_ref()
            .map(|d| d.haptic_supported())
            .unwrap_or(false)
    }

    /// Get the hidraw device path the MX Master 4 is connected to
    pub fn device_path(&self) -> Option<PathBuf> {
        self.device.as_ref().map(|d| d.device_path().to_path_buf())
    }

    /// How many times `connect()` has established a device connection.
    /// Lets a late reader (e.g. `hidraw_listener_mismatch`) recognize a
    /// same-node reconnect that a bare path comparison would miss.
    pub fn connection_generation(&self) -> u64 {
        self.connection_generation
    }

    fn bump_connection_generation(&mut self) {
        self.connection_generation = self.connection_generation.wrapping_add(1);
    }

    /// Get the device name via HID++ DEVICE_NAME feature (0x0005)
    pub fn get_device_name_string(&mut self) -> Option<String> {
        self.device.as_mut().and_then(|d| d.get_device_name())
    }

    /// Send a haptic pulse (runtime only, no memory writes)
    pub fn pulse(&mut self, haptic: HapticPulse) -> Result<(), HapticError> {
        // Silenced when disabled or at zero intensity.
        if self.is_muted() {
            return Ok(());
        }

        // Check if device is available (legacy haptic OR MX4 haptic)
        let device = match &mut self.device {
            Some(d) if d.haptic_supported() || d.mx4_haptic_supported() => d,
            _ => {
                // No device or haptics not supported - succeed silently
                return Ok(());
            }
        };

        // Debounce: minimum time between pulses
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        if now.saturating_sub(self.last_pulse_ms) < self.debounce_ms {
            return Ok(());
        }

        tracing::debug!(
            intensity = haptic.intensity,
            duration_ms = haptic.duration_ms,
            "Sending haptic pulse (legacy)"
        );

        // Send the pulse - handle errors gracefully
        match device.send_haptic_pulse(haptic.intensity, haptic.duration_ms) {
            Ok(()) => {
                self.last_pulse_ms = now;
                Ok(())
            }
            Err(HapticError::IoError(_)) => {
                self.handle_disconnect();
                Ok(()) // Return Ok - haptics are optional
            }
            Err(e) => {
                tracing::debug!(error = %e, "Haptic pulse failed");
                Ok(()) // Still return Ok - haptics are optional
            }
        }
    }

    /// Emit a haptic event using UX-defined profiles
    ///
    /// This is the preferred API for triggering haptic feedback.
    /// For MX Master 4 devices with feature 0x19B0, uses predefined hardware waveforms.
    /// For other devices, uses legacy intensity/duration-based pulses.
    ///
    /// CRITICAL: This method MUST NOT write to onboard mouse memory.
    /// Play a specific MX4 waveform by pattern (settings "Test pulse").
    ///
    /// Unlike `emit()`, which maps a UX event to its configured pattern, this
    /// plays the exact selected waveform so the haptics page can audition one.
    /// MX4-only (named waveforms); respects enabled + debounce. No-op on legacy
    /// or absent devices.
    ///
    /// A test is deliberate, so it skips the debounce and the game/app mute,
    /// and says why it stayed silent.
    pub fn pulse_pattern(&mut self, pattern: Mx4HapticPattern) -> TestOutcome {
        if !self.enabled || self.intensity == 0 {
            return TestOutcome::Off;
        }
        // The device may have been dropped by handle_disconnect(); try to
        // restore it (no-op while connected or during the reconnect cooldown).
        if self.device.is_none() {
            self.reconnect_if_needed();
        }
        let device = match &mut self.device {
            Some(d) if d.mx4_haptic_supported() => d,
            _ => return TestOutcome::NoMotor,
        };
        let parked = device.link_parked();
        match device.send_haptic_pattern(pattern) {
            Ok(()) if parked => TestOutcome::Unreachable,
            Ok(()) => {
                self.last_pulse_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                TestOutcome::Played
            }
            Err(HapticError::IoError(_)) => {
                self.handle_disconnect();
                TestOutcome::Unreachable
            }
            Err(e) => {
                tracing::debug!(error = %e, "MX4 test pattern failed");
                TestOutcome::Unreachable
            }
        }
    }

    /// The motor as the mouse has it: (enabled, strength %).
    pub fn haptic_level(&mut self) -> Option<(bool, u8)> {
        if self.device.is_none() {
            self.reconnect_if_needed();
        }
        self.device.as_mut().and_then(|d| d.get_haptic_level())
    }

    /// The Haptic Sense Panel press force as the mouse has it.
    pub fn force_sense(&mut self) -> Option<super::device::ForceSense> {
        if self.device.is_none() {
            self.reconnect_if_needed();
        }
        self.device.as_mut().and_then(|d| d.force_sense())
    }

    /// Put `haptics.level` and `haptics.panel_force` on the mouse where it
    /// differs. Both may live in the mouse's own memory, so an equal value is
    /// never rewritten; unset keys leave the mouse alone.
    pub fn apply_device_haptics(&mut self) {
        let (level, force) = (self.level, self.panel_force);
        let Some(device) = self.device.as_mut() else { return };
        if let Some(pct) = level.filter(|_| device.mx4_haptic_supported()) {
            if let Some((on, cur)) = device.get_haptic_level() {
                if !on || cur != pct {
                    match device.set_haptic_level(pct) {
                        Ok(()) => tracing::info!(from = cur, to = pct, "Haptic strength set"),
                        Err(e) => tracing::warn!(error = %e, "Setting the haptic strength failed"),
                    }
                }
            }
        }
        if let Some(pct) = force {
            if let Some(fs) = device.force_sense().filter(|f| f.changeable) {
                let want = fs.at_percent(pct);
                if fs.current != want {
                    match device.set_force_sense(want) {
                        Ok(()) => tracing::info!(from = fs.current, to = want, "Sense Panel force set"),
                        Err(e) => tracing::warn!(error = %e, "Setting the Sense Panel force failed"),
                    }
                }
            }
        }
    }

    /// Quiet while a muted app is in front (the focus loop sets this).
    pub fn set_app_muted(&mut self, muted: bool) {
        self.app_muted = muted;
    }

    /// Gaming mode on or off (GamingMode sets this).
    pub fn set_gaming_active(&mut self, on: bool) {
        self.gaming_active = on;
    }

    /// Whether this event pulses at all (Settings per-event switches).
    pub fn event_enabled(&self, event: HapticEvent) -> bool {
        !self.events_off.contains(event.config_key())
    }

    /// Whether the window-switch haptic is enabled (checked separately from
    /// `emit()`'s own master `enabled` gate, since callers decide per-event
    /// whether to emit at all rather than emitting and having it swallowed)
    pub fn is_window_switch_enabled(&self) -> bool {
        self.window_switch_enabled
    }

    /// Whether the monitor-switch haptic is enabled (checked separately from
    /// `emit()`'s own master `enabled` gate, same reasoning as window-switch)
    pub fn is_monitor_switch_enabled(&self) -> bool {
        self.monitor_switch_enabled
    }

    pub fn emit(&mut self, event: HapticEvent) -> Result<(), HapticError> {
        tracing::debug!(event = %event, enabled = self.enabled, intensity = self.intensity, has_device = self.device.is_some(), "HapticManager.emit() called");

        // Silenced when disabled, at zero intensity, in a muted app or game,
        // or when this event is switched off.
        if self.is_muted() || !self.event_enabled(event) {
            tracing::debug!(enabled = self.enabled, intensity = self.intensity, "Haptic silenced - returning early");
            return Ok(());
        }

        // The device may have been dropped by handle_disconnect(); try to
        // restore it (no-op while connected or during the reconnect cooldown).
        if self.device.is_none() {
            self.reconnect_if_needed();
        }

        // Check if device is available (legacy haptic OR MX4 haptic)
        let device = match &mut self.device {
            Some(d) if d.haptic_supported() || d.mx4_haptic_supported() => d,
            Some(d) => {
                tracing::debug!(haptic = d.haptic_supported(), mx4_haptic = d.mx4_haptic_supported(), "Device exists but no haptic support");
                return Ok(());
            }
            None => {
                tracing::debug!("No device available");
                return Ok(());
            }
        };

        // Debounce: minimum time between pulses
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        if now.saturating_sub(self.last_pulse_ms) < self.debounce_ms {
            tracing::debug!(last_pulse_ms = self.last_pulse_ms, now = now, debounce_ms = self.debounce_ms, "Debounce - skipping");
            return Ok(());
        }

        // Use MX Master 4 haptic patterns (configured per-event)
        if device.mx4_haptic_supported() {
            // Get the configured pattern for this event
            let pattern = self.per_event.get(&event);
            tracing::debug!(
                event = %event,
                pattern = %pattern,
                "Emitting MX4 haptic pattern"
            );

            match device.send_haptic_pattern(pattern) {
                Ok(()) => {
                    self.last_pulse_ms = now;
                    return Ok(());
                }
                Err(HapticError::IoError(_)) => {
                    self.handle_disconnect();
                    return Ok(());
                }
                Err(e) => {
                    tracing::debug!(error = %e, "MX4 haptic pattern failed");
                    return Ok(());
                }
            }
        }

        // Fallback to legacy intensity/duration-based pulses (non-MX4 devices)
        let base_profile = event.base_profile();
        let pulse_pattern = event.pattern();
        // Legacy force-feedback pulses DO carry an intensity byte, so scale the
        // base amplitude (50) by the master intensity (0-100). MX4 devices never
        // reach here - they are handled by the fixed-waveform path above, which
        // has no amplitude control.
        let legacy_intensity: u8 = (50u16 * self.intensity as u16 / 100) as u8;

        tracing::debug!(
            event = %event,
            pattern = ?pulse_pattern,
            intensity = legacy_intensity,
            duration_ms = base_profile.duration_ms,
            "Emitting legacy haptic event"
        );

        let pulse = HapticPulse {
            intensity: legacy_intensity,
            duration_ms: base_profile.duration_ms,
        };

        // Execute the pattern using the internal pulse method logic
        match pulse_pattern {
            HapticPattern::Single => {
                self.pulse(pulse)?;
            }
            HapticPattern::Double => {
                self.pulse(pulse)?;
                std::thread::sleep(std::time::Duration::from_millis(pulse_pattern.gap_ms()));
                self.last_pulse_ms = 0; // Reset debounce for pattern continuation
                self.pulse(pulse)?;
            }
            HapticPattern::Triple => {
                self.pulse(pulse)?;
                std::thread::sleep(std::time::Duration::from_millis(pulse_pattern.gap_ms()));
                self.last_pulse_ms = 0;
                self.pulse(pulse)?;
                std::thread::sleep(std::time::Duration::from_millis(pulse_pattern.gap_ms()));
                self.last_pulse_ms = 0;
                self.pulse(pulse)?;
            }
        }

        Ok(())
    }

    /// Emit a haptic event asynchronously (non-blocking)
    pub fn emit_async(&mut self, event: HapticEvent) {
        if self.is_muted() {
            return;
        }

        // For single pulses, execute directly (fast)
        if event.pattern() == HapticPattern::Single {
            let _ = self.emit(event);
            return;
        }

        // For multi-pulse patterns, spawn async
        tracing::debug!(event = %event, "Multi-pulse pattern - executing synchronously (async TBD)");
        let _ = self.emit(event);
    }

    /// Emit a slice change haptic with smart debouncing
    pub fn emit_slice_change(&mut self, slice_index: u8) -> bool {
        if self.is_muted() {
            return false;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        let elapsed_since_last_slice = now.saturating_sub(self.last_slice_change_ms);

        // Check for re-entry: same slice within reentry_debounce_ms
        if let Some(last_slice) = self.last_slice_index {
            if last_slice == slice_index && elapsed_since_last_slice < self.reentry_debounce_ms {
                tracing::trace!(
                    slice = slice_index,
                    elapsed_ms = elapsed_since_last_slice,
                    reentry_debounce_ms = self.reentry_debounce_ms,
                    "Slice re-entry suppressed (debounce)"
                );
                return false;
            }
        }

        // Check slice debounce: different slice but within slice_debounce_ms
        if elapsed_since_last_slice < self.slice_debounce_ms {
            self.last_slice_index = Some(slice_index);
            tracing::trace!(
                slice = slice_index,
                elapsed_ms = elapsed_since_last_slice,
                slice_debounce_ms = self.slice_debounce_ms,
                "Slice change debounced (rapid movement)"
            );
            return false;
        }

        // Emit the slice change haptic
        self.last_slice_change_ms = now;
        self.last_slice_index = Some(slice_index);

        if let Err(e) = self.emit(HapticEvent::SliceChange) {
            tracing::debug!(error = %e, "Slice change haptic failed");
            return false;
        }

        tracing::trace!(
            slice = slice_index,
            "Slice change haptic emitted"
        );
        true
    }

    /// Reset slice tracking state
    pub fn reset_slice_tracking(&mut self) {
        self.last_slice_index = None;
        self.last_slice_change_ms = 0;
    }

    /// Get the current slice debounce time in milliseconds
    pub fn slice_debounce_ms(&self) -> u64 {
        self.slice_debounce_ms
    }

    /// Get the current re-entry debounce time in milliseconds
    pub fn reentry_debounce_ms(&self) -> u64 {
        self.reentry_debounce_ms
    }

    /// Set slice debounce time in milliseconds
    pub fn set_slice_debounce_ms(&mut self, ms: u64) {
        self.slice_debounce_ms = ms;
    }

    /// Set re-entry debounce time in milliseconds
    pub fn set_reentry_debounce_ms(&mut self, ms: u64) {
        self.reentry_debounce_ms = ms;
    }

    /// Set haptics enabled/disabled
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Set debounce time in milliseconds
    pub fn set_debounce_ms(&mut self, ms: u64) {
        self.debounce_ms = ms;
    }

    /// Check if haptics are enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether haptic output is currently silenced (disabled or zero intensity).
    ///
    /// The MX Master 4 plays fixed firmware waveforms with no per-call amplitude
    /// byte, so intensity can only gate playback on that hardware: 0 == off, any
    /// non-zero value plays at native amplitude. Legacy force-feedback devices
    /// additionally scale the pulse amplitude in `emit()`.
    fn is_muted(&self) -> bool {
        !self.enabled
            || self.intensity == 0
            || self.app_muted
            || (self.mute_in_games && self.gaming_active)
    }

    /// Get the default haptic pattern
    pub fn default_pattern(&self) -> Mx4HapticPattern {
        self.default_pattern
    }

    // =========================================================================
    // DPI Methods (delegated to HidppDevice)
    // =========================================================================

    /// Check if DPI adjustment is supported
    pub fn dpi_supported(&mut self) -> bool {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_ref().map(|d| d.dpi_supported()).unwrap_or(false)
    }

    /// Get current DPI value
    pub fn get_dpi(&mut self) -> Option<u16> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().and_then(|d| d.get_dpi())
    }

    /// Set DPI value
    pub fn set_dpi(&mut self, dpi: u16) -> Result<(), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.set_dpi(dpi),
            None => {
                tracing::warn!("Cannot set DPI: device not connected");
                Err(HapticError::DeviceNotFound)
            }
        }
    }

    /// The sensor's settable DPI range and step
    pub fn dpi_caps(&mut self) -> Option<super::device::DpiCaps> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().and_then(|d| d.dpi_caps())
    }

    // =========================================================================
    // SmartShift Methods (delegated to HidppDevice)
    // =========================================================================

    /// Check if SmartShift is supported
    pub fn smartshift_supported(&mut self) -> bool {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_ref().map(|d| d.smartshift_supported()).unwrap_or(false)
    }

    /// Get SmartShift configuration
    pub fn get_smartshift(&mut self) -> Option<(u8, u8, u8)> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().and_then(|d| d.get_smartshift())
    }

    /// Set SmartShift configuration
    pub fn set_smartshift(
        &mut self,
        wheel_mode: u8,
        auto_disengage: u8,
        auto_disengage_default: u8,
    ) -> Result<(), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.set_smartshift(wheel_mode, auto_disengage, auto_disengage_default),
            None => {
                tracing::warn!("Cannot set SmartShift: device not connected");
                Err(HapticError::DeviceNotFound)
            }
        }
    }

    /// Scroll force: (supported, current %, default %).
    pub fn get_scroll_force(&mut self) -> (bool, u8, u8) {
        if self.device.is_none() {
            let _ = self.connect();
        }
        let Some(device) = self.device.as_mut() else { return (false, 0, 0) };
        match device.scroll_force_caps() {
            Some((default, _)) => (true, device.get_smartshift().map_or(0, |(_, _, t)| t), default),
            None => (false, 0, 0),
        }
    }

    /// Set the scroll force in % (1..100).
    pub fn set_scroll_force(&mut self, percent: u8) -> Result<(), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().ok_or(HapticError::DeviceNotFound)?.set_scroll_force(percent)
    }

    /// Get SmartShift configuration (simplified API for DBus and profiles)
    ///
    /// Returns (enabled, threshold), the inverse of [`Self::set_smart_shift`]:
    /// SmartShift auto-disengage -> (true, 1-254), freespin -> (true, 0),
    /// permanent ratchet (autoDisengage 255) -> (false, 0).
    pub fn get_smart_shift(&mut self) -> Option<(bool, u8)> {
        self.get_smartshift().map(|(wheel_mode, auto_disengage, _third)| {
            if wheel_mode == 1 {
                (true, 0)
            } else if auto_disengage == 255 {
                (false, 0)
            } else {
                (true, auto_disengage)
            }
        })
    }

    /// Set SmartShift configuration (simplified API for DBus and profiles)
    ///
    /// (true, 1-254) = ratchet with auto-disengage at the given threshold
    /// (SmartShift), (true, 0) = freespin, (false, _) = permanently ratcheted.
    /// Device semantics: wheelMode 1 = Freespin, 2 = Ratchet; autoDisengage
    /// 255 = never disengage.
    pub fn set_smart_shift(&mut self, enabled: bool, threshold: u8) -> Result<(), HapticError> {
        let (wheel_mode, auto_disengage) = if !enabled {
            (2, 255)
        } else if threshold == 0 {
            // Freespin; auto_disengage 0 = leave the stored threshold unchanged.
            (1, 0)
        } else {
            (2, threshold.min(254))
        };
        self.set_smartshift(wheel_mode, auto_disengage, auto_disengage)
    }

    // =========================================================================
    // HiResScroll Methods (delegated to HidppDevice)
    // =========================================================================

    /// Get HiResScroll mode configuration
    pub fn get_hiresscroll_mode(&mut self) -> Option<(bool, bool, bool)> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().and_then(|d| d.get_hiresscroll_mode())
    }

    /// Set HiResScroll mode configuration
    pub fn set_hiresscroll_mode(
        &mut self,
        hires: bool,
        invert: bool,
        target: bool,
    ) -> Result<(), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.set_hiresscroll_mode(hires, invert, target),
            None => {
                tracing::warn!("Cannot set HiResScroll: device not connected");
                Err(HapticError::DeviceNotFound)
            }
        }
    }

    // =========================================================================
    // ThumbWheel Methods (delegated to HidppDevice)
    // =========================================================================

    /// Check if the ThumbWheel feature (0x2150) is supported.
    pub fn thumbwheel_supported(&mut self) -> bool {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_ref().map(|d| d.thumbwheel_supported()).unwrap_or(false)
    }

    /// Feature index of the ThumbWheel feature, if present.
    pub fn thumbwheel_feature_index(&self) -> Option<u8> {
        self.device.as_ref().and_then(|d| d.thumbwheel_feature_index())
    }

    /// Read (and log) the ThumbWheel resolutions; one HID++ request.
    pub fn thumbwheel_capabilities(&mut self) -> Option<crate::hidpp::device::ThumbwheelInfo> {
        self.device.as_mut().and_then(|d| d.get_thumbwheel_capabilities())
    }

    /// Feature indices for device-originated notification decoding (live
    /// hardware readback). Returns all-`None` when no device is connected.
    pub fn notification_indices(&self) -> crate::hidpp::notifications::NotificationIndices {
        use crate::hidpp::constants::features;
        let device = match self.device.as_ref() {
            Some(d) => d,
            None => return Default::default(),
        };
        crate::hidpp::notifications::NotificationIndices {
            battery: device
                .feature_index(features::UNIFIED_BATTERY)
                .or_else(|| device.feature_index(features::BATTERY_STATUS)),
            change_host: device.feature_index(features::CHANGE_HOST),
            dpi: device.feature_index(features::ADJUSTABLE_DPI),
            hires_wheel: device.feature_index(features::HIRES_WHEEL),
            wireless_status: device.feature_index(features::WIRELESS_DEVICE_STATUS),
            reprog_controls: device.feature_index(features::REPROG_CONTROLS_V4),
            reprog_controls_version: device.reprog_controls_version(),
        }
    }

    /// Enable or disable thumb-wheel divert (volatile, no memory writes).
    pub fn set_thumbwheel_reporting(&mut self, divert: bool, invert: bool) -> Result<(), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.set_thumbwheel_reporting(divert, invert),
            None => {
                tracing::warn!("Cannot set ThumbWheel reporting: device not connected");
                Err(HapticError::DeviceNotFound)
            }
        }
    }

    // =========================================================================
    // Battery Methods (delegated to HidppDevice)
    // =========================================================================

    /// Query battery status from the device
    ///
    /// On IO error (stale fd), forces reconnect and retries once.
    pub fn query_battery(&mut self) -> Result<(u8, bool), HapticError> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => {
                match device.query_battery() {
                    Ok(v) => Ok(v),
                    Err(HapticError::IoError(_)) => {
                        self.handle_disconnect();
                        if let Ok(true) = self.connect() {
                            match self.device.as_mut() {
                                Some(dev) => dev.query_battery(),
                                None => Err(HapticError::DeviceNotFound),
                            }
                        } else {
                            Err(HapticError::DeviceNotFound)
                        }
                    }
                    // CommunicationError is a mere timeout (mouse idle, or away
                    // on another Easy-Switch host and not answering pings yet):
                    // the fd is healthy, so keep the device handle instead of a
                    // multi-second rediscovery that drops a working connection.
                    Err(e) => Err(e),
                }
            }
            None => {
                tracing::debug!("Cannot query battery: device not connected");
                Err(HapticError::DeviceNotFound)
            }
        }
    }

    /// Link facts of the known mouse (no I/O): transport, receiver slot, and
    /// whether the receiver last reported its link as parked.
    pub fn connection_type(&self) -> Option<crate::hidpp::ConnectionType> {
        self.device.as_ref().map(|d| d.connection_type())
    }

    pub fn device_index(&self) -> Option<u8> {
        self.device.as_ref().map(|d| d.device_index())
    }

    pub fn link_parked(&self) -> bool {
        self.device.as_ref().is_some_and(|d| d.link_parked())
    }

    /// Capability flags of the known mouse; empty when none is known yet.
    /// Never connects (answers from the cached feature table).
    pub fn capabilities(&self) -> std::collections::HashMap<String, bool> {
        self.device
            .as_ref()
            .map(|d| d.capabilities())
            .unwrap_or_default()
    }

    /// Check if battery feature is supported
    pub fn battery_supported(&self) -> bool {
        self.device.as_ref().map(|d| d.battery_supported()).unwrap_or(false)
    }

    // =========================================================================
    // Easy-Switch Methods (delegated to HidppDevice)
    // =========================================================================

    /// Get host names for Easy-Switch slots
    pub fn get_host_names(&mut self) -> Vec<String> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.get_host_names(),
            None => Vec::new(),
        }
    }

    /// Every Easy-Switch slot (paired or empty, bus, name).
    pub fn host_slots(&mut self) -> Vec<super::device::HostSlot> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        self.device.as_mut().map(|d| d.hosts_table()).unwrap_or_default()
    }

    /// Get Easy-Switch info: (num_hosts, current_host)
    pub fn get_easy_switch_info(&mut self) -> Option<(u8, u8)> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => device.get_easy_switch_info(),
            None => None,
        }
    }

    /// Switch to a different paired host (Easy-Switch)
    ///
    /// If the first attempt fails (e.g. stale fd after a host switch round-trip),
    /// forces a reconnect with a fresh hidraw fd and retries once.
    pub fn set_current_host(&mut self, host_index: u8) -> Result<(), String> {
        if self.device.is_none() {
            let _ = self.connect();
        }
        match self.device.as_mut() {
            Some(device) => {
                match device.set_current_host(host_index) {
                    Ok(()) => {
                        // Record host switch time - suppress reconnection for a while.
                        // After CHANGE_HOST, the device leaves this receiver (expected).
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_millis() as u64;
                        self.last_host_switch_ms = now;
                        Ok(())
                    }
                    Err(e) => {
                        // Device fd may be stale after a host switch round-trip.
                        // The HidrawHandler reconnects independently but the
                        // manager's HidppDevice still holds the old fd.
                        // Force reconnect and retry once.
                        tracing::info!(
                            error = %e,
                            "SetHost failed, forcing reconnect and retry"
                        );
                        self.handle_disconnect();
                        if let Ok(true) = self.connect() {
                            match self.device.as_mut() {
                                Some(dev) => {
                                    let result = dev.set_current_host(host_index);
                                    if result.is_ok() {
                                        let now = SystemTime::now()
                                            .duration_since(UNIX_EPOCH)
                                            .unwrap()
                                            .as_millis() as u64;
                                        self.last_host_switch_ms = now;
                                    }
                                    result
                                }
                                None => Err("No device after reconnect".to_string()),
                            }
                        } else {
                            Err(e)
                        }
                    }
                }
            }
            None => Err("No device connected".to_string()),
        }
    }
}

impl Default for HapticManager {
    fn default() -> Self {
        Self::new(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_generation_starts_at_zero() {
        let manager = HapticManager::new(true);
        assert_eq!(manager.connection_generation(), 0);
    }

    #[test]
    fn connection_generation_bumps_on_each_call() {
        let mut manager = HapticManager::new(true);
        manager.bump_connection_generation();
        assert_eq!(manager.connection_generation(), 1);
        manager.bump_connection_generation();
        assert_eq!(manager.connection_generation(), 2);
    }

    #[test]
    fn a_connect_that_finds_nothing_leaves_the_generation_alone() {
        // run_hidraw_loop retries at once only when the generation moved
        // during its cycle; a connect that found no device must never look
        // like one, or the loop spins while the receiver is away (issue #225).
        let mut manager = HapticManager::new(true);
        assert!(matches!(manager.connect(), Ok(false)));
        assert_eq!(manager.connection_generation(), 0);
    }

    /// A manager holding a device double, and the test's end of its socket
    /// pair: the "hidraw node", gone once it is dropped.
    fn manager_with_device() -> (HapticManager, std::os::unix::net::UnixStream) {
        let (ours, node) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut manager = HapticManager::new(true);
        manager.device = Some(HidppDevice::for_test(std::fs::File::from(std::os::fd::OwnedFd::from(ours))));
        (manager, node)
    }

    #[test]
    fn a_reconnect_that_finds_nothing_drops_a_device_whose_node_is_gone() {
        // Receiver unplugged: nothing can answer on the held fd again.
        // Keeping it made the link read "asleep" and sent a write to the
        // dead node on every reconnect pass (issue #225).
        let (mut manager, node) = manager_with_device();
        drop(node);
        assert!(matches!(manager.connect(), Ok(false)));
        assert_eq!(manager.device_path(), None);
    }

    #[test]
    fn a_reconnect_that_finds_nothing_keeps_a_device_that_only_timed_out() {
        // A mouse asleep behind its receiver, or away on another Easy-Switch
        // host: the node is there and a request just gets no answer. The
        // handle must be kept for the wake (issue #102).
        let (mut manager, _node) = manager_with_device();
        assert!(manager.set_thumbwheel_reporting(true, false).is_err());
        assert!(matches!(manager.connect(), Ok(false)));
        assert!(manager.device_path().is_some());
    }
}
