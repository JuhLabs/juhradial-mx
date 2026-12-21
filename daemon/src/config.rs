//! Configuration management for JuhRadial MX
//!
//! Handles loading, validation, and hot-reload of JSON configuration files.
//! Configuration is stored at `~/.config/juhradial/config.json`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

// ============================================================================
// Constants
// ============================================================================

/// Default config directory name
const CONFIG_DIR: &str = "juhradial";

/// Default config file name
const CONFIG_FILE: &str = "config.json";

// ============================================================================
// Haptic Configuration
// ============================================================================

/// Per-event haptic pattern overrides
/// Pattern names match MX Master 4 waveform IDs from the HID++ spec
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HapticEventConfig {
    /// Pattern when menu appears (default: damp_state_change)
    #[serde(default = "default_menu_appear")]
    pub menu_appear: String,

    /// Pattern when hovering over different slices (default: subtle_collision)
    #[serde(default = "default_slice_change")]
    pub slice_change: String,

    /// Pattern when selecting an action (default: sharp_state_change)
    #[serde(default = "default_confirm")]
    pub confirm: String,

    /// Pattern for invalid/blocked actions (default: angry_alert)
    #[serde(default = "default_invalid")]
    pub invalid: String,

    /// Pattern when the focused application window changes (default: subtle_collision)
    #[serde(default = "default_window_switch")]
    pub window_switch: String,

    /// Pattern when the cursor moves to a different physical monitor (default: subtle_collision)
    #[serde(default = "default_monitor_switch")]
    pub monitor_switch: String,

    /// Pattern when a directional gesture drag crosses its threshold
    #[serde(default = "default_gesture_tick")]
    pub gesture_tick: String,

    /// Pattern when a DPI button changes the DPI
    #[serde(default = "default_dpi_change")]
    pub dpi_change: String,

    /// Pattern when a macro starts playing
    #[serde(default = "default_macro_start")]
    pub macro_start: String,

    /// Pattern when a macro finishes playing
    #[serde(default = "default_macro_finish")]
    pub macro_finish: String,

    /// Pattern when the battery drops to the low mark
    #[serde(default = "default_low_battery")]
    pub low_battery: String,

    /// Pattern when the mouse comes back to this computer
    #[serde(default = "default_host_arrive")]
    pub host_arrive: String,
}

fn default_menu_appear() -> String { "damp_state_change".to_string() }
fn default_slice_change() -> String { "subtle_collision".to_string() }
fn default_confirm() -> String { "sharp_state_change".to_string() }
fn default_invalid() -> String { "angry_alert".to_string() }
fn default_window_switch() -> String { "subtle_collision".to_string() }
fn default_monitor_switch() -> String { "subtle_collision".to_string() }
fn default_gesture_tick() -> String { "sharp_collision".to_string() }
fn default_dpi_change() -> String { "sharp_state_change".to_string() }
fn default_macro_start() -> String { "damp_collision".to_string() }
fn default_macro_finish() -> String { "completed".to_string() }
fn default_low_battery() -> String { "angry_alert".to_string() }
fn default_host_arrive() -> String { "happy_alert".to_string() }

impl Default for HapticEventConfig {
    fn default() -> Self {
        Self {
            menu_appear: default_menu_appear(),
            slice_change: default_slice_change(),
            confirm: default_confirm(),
            invalid: default_invalid(),
            window_switch: default_window_switch(),
            monitor_switch: default_monitor_switch(),
            gesture_tick: default_gesture_tick(),
            dpi_change: default_dpi_change(),
            macro_start: default_macro_start(),
            macro_finish: default_macro_finish(),
            low_battery: default_low_battery(),
            host_arrive: default_host_arrive(),
        }
    }
}

impl HapticEventConfig {
    /// Validate pattern names (no-op for now, could check against valid patterns)
    pub fn validate(&mut self) {
        // Pattern validation could be added here if needed
    }
}

/// Haptic feedback configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HapticConfig {
    /// Enable haptic feedback
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Master haptic strength, 0-100 (default 70).
    ///
    /// HARDWARE NOTE: the MX Master 4 plays fixed firmware waveforms selected
    /// by ID; its HID++ play command (`send_haptic_pattern`) carries no
    /// amplitude byte, so per-call strength scaling is impossible on that
    /// device. There `intensity` acts as a master gate: 0 silences haptics,
    /// any non-zero value plays the waveform at its native firmware amplitude.
    /// On legacy force-feedback devices (0x8123, `send_haptic_pulse`) the pulse
    /// DOES take an intensity byte, so there `intensity` scales amplitude for
    /// real. Clamped to 0..=100 on load.
    #[serde(default = "default_intensity")]
    pub intensity: u8,

    /// Default haptic pattern (fallback when event-specific not set)
    #[serde(default = "default_pattern")]
    pub default_pattern: String,

    /// Per-event pattern overrides
    #[serde(default)]
    pub per_event: HapticEventConfig,

    /// Minimum time between pulses in milliseconds (general debounce)
    #[serde(default = "default_debounce")]
    pub debounce_ms: u64,

    /// Minimum time between slice change haptics in milliseconds
    /// Used to prevent rapid-fire feedback during fast cursor movement
    #[serde(default = "default_slice_debounce")]
    pub slice_debounce_ms: u64,

    /// Time window for re-entry detection in milliseconds
    /// Prevents duplicate haptic when cursor re-enters the same slice quickly
    #[serde(default = "default_reentry_debounce")]
    pub reentry_debounce_ms: u64,

    /// Enable a haptic pulse when the focused application window changes,
    /// independent of the radial menu
    #[serde(default = "default_true")]
    pub window_switch_enabled: bool,

    /// Enable a haptic pulse when the cursor moves to a different physical
    /// monitor, independent of the radial menu
    #[serde(default = "default_true")]
    pub monitor_switch_enabled: bool,

    /// Per-event on/off by `HapticEvent::config_key` (absent = the event's
    /// default: macro start/finish off, everything else on). Window and
    /// monitor switch keep their own `*_enabled` keys.
    #[serde(default)]
    pub per_event_enabled: std::collections::HashMap<String, bool>,

    /// MX Master 4 motor strength in percent (0x19B0 setConfig), written to
    /// the mouse when it differs. Absent = leave the mouse as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,

    /// Haptic Sense Panel press force, in percent of the range the mouse
    /// reports (0x19C0; 0 = lightest, 100 = firmest). Absent = leave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_force: Option<u8>,

    /// No pulses while gaming mode is on.
    #[serde(default = "default_true")]
    pub mute_in_games: bool,

    /// No pulses while one of these apps (window class, any case) is in front.
    #[serde(default)]
    pub muted_apps: Vec<String>,
}

fn default_true() -> bool { true }
fn default_intensity() -> u8 { 70 }
fn default_pattern() -> String { "subtle_collision".to_string() }
fn default_debounce() -> u64 { 20 }
fn default_slice_debounce() -> u64 { 20 }
fn default_reentry_debounce() -> u64 { 50 }

impl Default for HapticConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            intensity: default_intensity(),
            default_pattern: default_pattern(),
            per_event: HapticEventConfig::default(),
            debounce_ms: 20,
            slice_debounce_ms: 20,
            reentry_debounce_ms: 50,
            window_switch_enabled: true,
            monitor_switch_enabled: true,
            per_event_enabled: std::collections::HashMap::new(),
            level: None,
            panel_force: None,
            mute_in_games: true,
            muted_apps: Vec::new(),
        }
    }
}

impl HapticConfig {
    /// Validate all values
    pub fn validate(&mut self) {
        self.intensity = self.intensity.clamp(0, 100);
        self.level = self.level.map(|l| l.clamp(1, 100));
        self.panel_force = self.panel_force.map(|f| f.min(100));
        self.per_event.validate();
    }

    /// Whether the event with this `config_key` pulses at all.
    pub fn event_enabled(&self, key: &str) -> bool {
        match key {
            "window_switch" => self.window_switch_enabled,
            "monitor_switch" => self.monitor_switch_enabled,
            _ => self
                .per_event_enabled
                .get(key)
                .copied()
                .unwrap_or(!matches!(key, "macro_start" | "macro_finish")),
        }
    }

    /// Whether pulses stay quiet while `app` (a window class) is in front.
    pub fn app_muted(&self, app: &str) -> bool {
        self.muted_apps.iter().any(|a| a.eq_ignore_ascii_case(app))
    }

    /// Check if haptics are effectively disabled
    pub fn is_disabled(&self) -> bool {
        !self.enabled
    }
}

// ============================================================================
// Button Action Configuration
// ============================================================================

/// Actions that can be assigned to mouse buttons.
/// These match the action IDs written by the Python Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonAction {
    RadialMenu,
    VirtualDesktops,
    MiddleClick,
    Back,
    Forward,
    Copy,
    Paste,
    Undo,
    Redo,
    Screenshot,
    /// Interactive Screenshot portal: copy the image to the clipboard.
    ScreenshotPortalClipboard,
    /// Interactive Screenshot portal: write the image through SaveFile.
    ScreenshotPortalSave,
    /// Capture once, copy it, then offer SaveFile. Cancelling the save keeps the copy.
    ScreenshotPortalBoth,
    Smartshift,
    ScrollLeftRight,
    VolumeUp,
    VolumeDown,
    PlayPause,
    Mute,
    ZoomIn,
    ZoomOut,
    ShowDesktop,
    SwitchDesktopLeft,
    SwitchDesktopRight,
    TaskSwitcher,
    CloseWindow,
    LockScreen,
    Calculator,
    None,
    Custom,
    /// Maximize (toggle) and minimize the focused window (presets.rs).
    MaximizeWindow,
    MinimizeWindow,
    // Wider vocabulary (audit P1 #3).
    LeftClick,
    RightClick,
    /// Horizontal scroll one step (X11 buttons 6 and 7).
    ScrollLeft,
    ScrollRight,
    /// Next preset in `pointer.dpi_presets`.
    DpiCycle,
    DpiUp,
    DpiDown,
    /// Hold for `pointer.dpi_shift` (precision), release restores.
    DpiShift,
    TabNext,
    TabPrev,
    TabClose,
    TabReopen,
    PageUp,
    PageDown,
    Home,
    End,
    /// Easy-Switch to host slot 1, 2 or 3, or the next slot.
    Host1,
    Host2,
    Host3,
    HostNext,
    /// Turn gaming mode on or off.
    GamingMode,
}

impl std::fmt::Display for ButtonAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ButtonAction::RadialMenu => write!(f, "radial_menu"),
            ButtonAction::VirtualDesktops => write!(f, "virtual_desktops"),
            ButtonAction::MiddleClick => write!(f, "middle_click"),
            ButtonAction::Back => write!(f, "back"),
            ButtonAction::Forward => write!(f, "forward"),
            ButtonAction::Copy => write!(f, "copy"),
            ButtonAction::Paste => write!(f, "paste"),
            ButtonAction::Undo => write!(f, "undo"),
            ButtonAction::Redo => write!(f, "redo"),
            ButtonAction::Screenshot => write!(f, "screenshot"),
            ButtonAction::ScreenshotPortalClipboard => write!(f, "screenshot_portal_clipboard"),
            ButtonAction::ScreenshotPortalSave => write!(f, "screenshot_portal_save"),
            ButtonAction::ScreenshotPortalBoth => write!(f, "screenshot_portal_both"),
            ButtonAction::Smartshift => write!(f, "smartshift"),
            ButtonAction::ScrollLeftRight => write!(f, "scroll_left_right"),
            ButtonAction::VolumeUp => write!(f, "volume_up"),
            ButtonAction::VolumeDown => write!(f, "volume_down"),
            ButtonAction::PlayPause => write!(f, "play_pause"),
            ButtonAction::Mute => write!(f, "mute"),
            ButtonAction::ZoomIn => write!(f, "zoom_in"),
            ButtonAction::ZoomOut => write!(f, "zoom_out"),
            ButtonAction::ShowDesktop => write!(f, "show_desktop"),
            ButtonAction::SwitchDesktopLeft => write!(f, "switch_desktop_left"),
            ButtonAction::SwitchDesktopRight => write!(f, "switch_desktop_right"),
            ButtonAction::TaskSwitcher => write!(f, "task_switcher"),
            ButtonAction::CloseWindow => write!(f, "close_window"),
            ButtonAction::MaximizeWindow => write!(f, "maximize_window"),
            ButtonAction::MinimizeWindow => write!(f, "minimize_window"),
            ButtonAction::LockScreen => write!(f, "lock_screen"),
            ButtonAction::Calculator => write!(f, "calculator"),
            ButtonAction::None => write!(f, "none"),
            ButtonAction::Custom => write!(f, "custom"),
            ButtonAction::LeftClick => write!(f, "left_click"),
            ButtonAction::RightClick => write!(f, "right_click"),
            ButtonAction::ScrollLeft => write!(f, "scroll_left"),
            ButtonAction::ScrollRight => write!(f, "scroll_right"),
            ButtonAction::DpiCycle => write!(f, "dpi_cycle"),
            ButtonAction::DpiUp => write!(f, "dpi_up"),
            ButtonAction::DpiDown => write!(f, "dpi_down"),
            ButtonAction::DpiShift => write!(f, "dpi_shift"),
            ButtonAction::TabNext => write!(f, "tab_next"),
            ButtonAction::TabPrev => write!(f, "tab_prev"),
            ButtonAction::TabClose => write!(f, "tab_close"),
            ButtonAction::TabReopen => write!(f, "tab_reopen"),
            ButtonAction::PageUp => write!(f, "page_up"),
            ButtonAction::PageDown => write!(f, "page_down"),
            ButtonAction::Home => write!(f, "home"),
            ButtonAction::End => write!(f, "end"),
            ButtonAction::Host1 => write!(f, "host1"),
            ButtonAction::Host2 => write!(f, "host2"),
            ButtonAction::Host3 => write!(f, "host3"),
            ButtonAction::HostNext => write!(f, "host_next"),
            ButtonAction::GamingMode => write!(f, "gaming_mode"),
        }
    }
}

fn default_gesture_action() -> ButtonAction { ButtonAction::VirtualDesktops }
fn default_thumb_action() -> ButtonAction { ButtonAction::RadialMenu }
fn default_middle_action() -> ButtonAction { ButtonAction::MiddleClick }
fn default_shift_wheel_action() -> ButtonAction { ButtonAction::Smartshift }
fn default_forward_action() -> ButtonAction { ButtonAction::Forward }
fn default_back_action() -> ButtonAction { ButtonAction::Back }
fn default_horizontal_scroll_action() -> ButtonAction { ButtonAction::ScrollLeftRight }
fn default_direction_action() -> ButtonAction { ButtonAction::None }
/// Sensor counts at 1000 DPI (15 is about 0.4 mm), scaled to the mouse's
/// current DPI by `gesture::scaled_threshold`: a thumb-held drag is short,
/// especially forward and back.
fn default_gesture_threshold_px() -> u32 { 15 }

/// Directional gestures on the gesture button: hold, drag, and a different
/// action fires per direction. Matches `buttons.gesture_directions` written by
/// Settings. Absent or `enabled: false` keeps the single-action behaviour of
/// `buttons.gesture` exactly as before, so existing configs are unaffected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureDirectionsConfig {
    #[serde(default)]
    pub enabled: bool,

    #[serde(default = "default_direction_action")]
    pub up: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub down: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub left: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub right: ButtonAction,

    /// Optional diagonals. While all four are `none` the drag is classified
    /// four ways as before; once one is set the plane splits into eight
    /// sectors, and a diagonal without an action falls back to its dominant
    /// axis (see `Config::classify_gesture`).
    #[serde(default = "default_direction_action")]
    pub up_left: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub up_right: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub down_left: ButtonAction,

    #[serde(default = "default_direction_action")]
    pub down_right: ButtonAction,

    /// Action for a press with no drag. `None` falls back to `buttons.gesture`,
    /// so the plain click keeps whatever the user already had assigned.
    #[serde(default)]
    pub click: Option<ButtonAction>,

    /// Movement below this many sensor counts, as if the mouse ran at
    /// `gesture::REFERENCE_DPI` (1000), counts as a click. The daemon scales
    /// it by the DPI the mouse runs at, so one value means one physical
    /// distance at any DPI.
    #[serde(default = "default_gesture_threshold_px")]
    pub threshold_px: u32,
}

impl GestureDirectionsConfig {
    /// Any diagonal assigned: the drag is classified into eight sectors.
    pub fn has_diagonals(&self) -> bool {
        [self.up_left, self.up_right, self.down_left, self.down_right]
            .iter()
            .any(|a| *a != ButtonAction::None)
    }
}

impl Default for GestureDirectionsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            up: default_direction_action(),
            down: default_direction_action(),
            left: default_direction_action(),
            right: default_direction_action(),
            up_left: default_direction_action(),
            up_right: default_direction_action(),
            down_left: default_direction_action(),
            down_right: default_direction_action(),
            click: None,
            threshold_px: default_gesture_threshold_px(),
        }
    }
}

/// Per-button action assignments.
/// Matches the "buttons" section in config.json written by Settings UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ButtonsConfig {
    #[serde(default = "default_gesture_action")]
    pub gesture: ButtonAction,

    #[serde(default)]
    pub gesture_directions: GestureDirectionsConfig,

    #[serde(default = "default_thumb_action")]
    pub thumb: ButtonAction,

    #[serde(default = "default_middle_action")]
    pub middle: ButtonAction,

    #[serde(default = "default_shift_wheel_action")]
    pub shift_wheel: ButtonAction,

    #[serde(default = "default_forward_action")]
    pub forward: ButtonAction,

    #[serde(default = "default_back_action")]
    pub back: ButtonAction,

    #[serde(default = "default_horizontal_scroll_action")]
    pub horizontal_scroll: ButtonAction,

    /// Actions for controls beyond the named slots, keyed by HID++ control id
    /// as reported by `ListControls` ("0x00D7", decimal accepted). Lets any
    /// divertable control the mouse exposes (MX Anywhere side buttons, the
    /// MX Vertical DPI switch) carry an action; a `none` entry keeps the
    /// control at its native behaviour and clears its divert on reload.
    #[serde(default)]
    pub controls: std::collections::HashMap<String, ButtonAction>,

    /// What a button set to `custom` does, keyed by slot name (`back`,
    /// `middle`, ...) or control CID (`0x00D7`): a recorded shortcut, a
    /// command, a URL, a saved macro or a plugin action.
    #[serde(default)]
    pub custom: std::collections::HashMap<String, CustomAction>,
}

/// A button's custom action (Settings > Buttons > Custom).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomAction {
    /// shortcut | command | url | macro | plugin | text
    #[serde(default)]
    pub kind: String,
    /// The shortcut ("ctrl+shift+t"), command line, URL, macro id, plugin
    /// reference ("folder/action") or the text to paste.
    #[serde(default)]
    pub value: String,
    /// `text`: press Enter after pasting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enter: bool,
    /// `shortcut`: keep the keys down while the button is held (push-to-talk)
    /// instead of tapping them on press.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// `text`: the paste chord ("" = ctrl+v; terminals use ctrl+shift+v;
    /// "auto" picks by the window in front).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub paste_with: String,
}

impl Default for ButtonsConfig {
    fn default() -> Self {
        Self {
            gesture: default_gesture_action(),
            gesture_directions: GestureDirectionsConfig::default(),
            thumb: default_thumb_action(),
            middle: default_middle_action(),
            shift_wheel: default_shift_wheel_action(),
            forward: default_forward_action(),
            back: default_back_action(),
            horizontal_scroll: default_horizontal_scroll_action(),
            controls: std::collections::HashMap::new(),
            custom: std::collections::HashMap::new(),
        }
    }
}

// ---- MX Keypad ----
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct KeypadConfig {
    pub enabled: bool,
    pub active_page: u8,
    pub pages: Vec<KeypadPage>,
    /// Panel brightness 1..=100; None leaves the device's own level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brightness: Option<u8>,
    /// Blank the keys and ignore presses while the screen is locked.
    pub dim_on_lock: bool,
}

impl Default for KeypadConfig {
    fn default() -> Self {
        Self { enabled: true, active_page: 0, pages: Vec::new(), brightness: None, dim_on_lock: true }
    }
}

impl KeypadConfig {
    pub fn page_count(&self) -> u8 { self.pages.len().min(u8::MAX as usize) as u8 }
    pub fn page_index(&self) -> u8 { self.active_page.min(self.page_count().saturating_sub(1)) }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeypadPage {
    pub name: String,
    pub keys: [KeypadKey; 9],
    /// App classes (lowercased WM class) this page belongs to; empty = the
    /// general pages shown for every app without pages of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
    /// A folder: left out of the page-button rotation and opened by a
    /// "page" key; while it is up, either page button goes back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct KeypadKey {
    pub action: ButtonAction,
    pub label: String,
    pub icon: String,
    pub custom: CustomAction,
    /// A multistate key: the states after the key's own one. Each press runs
    /// the state shown, then the key turns to the next (plate `-s<n>.jpg`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<KeypadKey>,
}

impl Default for KeypadKey {
    fn default() -> Self {
        Self { action: ButtonAction::None, label: String::new(), icon: String::new(), custom: CustomAction::default(), states: Vec::new() }
    }
}
// ---- End MX Keypad ----

/// Parse a `buttons.controls` key: "0x00D7", "00D7"-style hex, or decimal.
pub fn parse_control_cid(key: &str) -> Option<u16> {
    let key = key.trim();
    if let Some(hex) = key.strip_prefix("0x").or_else(|| key.strip_prefix("0X")) {
        return u16::from_str_radix(hex, 16).ok();
    }
    key.parse::<u16>().ok()
}

// ============================================================================
// Thumb-Wheel Configuration
// ============================================================================

/// What a thumb-wheel rotation should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThumbwheelMode {
    /// Thumb wheel keeps its native behaviour (not diverted).
    #[default]
    Off,
    /// Rotation adjusts system volume.
    Volume,
    /// Rotation scrolls horizontally.
    Scroll,
    /// Rotation zooms in/out (Ctrl +/-).
    Zoom,
}

/// Resolved output of a thumb-wheel rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbwheelOutput {
    /// Dispatch a button action (volume/zoom) `repeats` times.
    Button(ButtonAction),
    /// Inject `clicks` horizontal scroll clicks (sign = direction).
    HorizontalScroll(i32),
}

/// Thumb-wheel configuration (HID++ ThumbWheel feature 0x2150).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThumbwheelConfig {
    /// What rotation does.
    #[serde(default)]
    pub mode: ThumbwheelMode,

    /// Invert rotation direction.
    #[serde(default)]
    pub invert: bool,

    /// Repeats per step (1..=8). Higher = faster response.
    #[serde(default = "default_thumbwheel_speed")]
    pub speed: u8,

    /// Rotation counts needed for one step (1..=40). Higher = less sensitive.
    #[serde(default = "default_thumbwheel_threshold")]
    pub threshold: u8,
}

fn default_thumbwheel_speed() -> u8 { 1 }
fn default_thumbwheel_threshold() -> u8 { 10 }

impl Default for ThumbwheelConfig {
    fn default() -> Self {
        Self {
            mode: ThumbwheelMode::default(),
            invert: false,
            speed: default_thumbwheel_speed(),
            threshold: default_thumbwheel_threshold(),
        }
    }
}

impl ThumbwheelConfig {
    /// Whether rotation should be diverted to HID++ notifications.
    ///
    /// Only Volume and Zoom need diverting (their rotations are re-injected as
    /// actions). Horizontal Scroll is the thumb-wheel's native hardware
    /// behaviour, so it is left un-diverted to scroll reliably on every
    /// compositor; Off is native too.
    pub fn is_diverted(&self) -> bool {
        matches!(self.mode, ThumbwheelMode::Volume | ThumbwheelMode::Zoom)
    }

    /// Hardware invert byte for `setThumbwheelReporting` (issue #127).
    ///
    /// Diverted modes (Volume/Zoom) invert in software via `resolve()`, so
    /// their hardware byte stays 0 to avoid inverting twice. Horizontal
    /// Scroll stays un-diverted (native REL_HWHEEL never reaches
    /// `resolve()`), so its inversion must happen in hardware. Off leaves the
    /// device at its native default.
    pub fn hardware_invert(&self) -> bool {
        self.invert && self.mode == ThumbwheelMode::Scroll
    }

    /// Number of times to repeat the action per step.
    pub fn repeats(&self) -> u8 {
        self.speed.clamp(1, 8)
    }

    /// Rotation counts that make one step (issue #204).
    pub fn counts_per_step(&self) -> u8 {
        self.threshold.clamp(1, 40)
    }

    /// This config with a per-app profile's mode on top. Profiles override
    /// only the mode; invert, speed and threshold stay global.
    pub fn with_profile_mode(mut self, mode: Option<ThumbwheelMode>) -> Self {
        if let Some(mode) = mode {
            self.mode = mode;
        }
        self
    }

    /// Resolve a raw signed thumb-wheel delta into a directional output.
    ///
    /// Returns `None` when the wheel is off or the delta is zero. `invert` is
    /// applied here (software direction), so the device divert is enabled with
    /// no hardware inversion.
    pub fn resolve(&self, delta: i16) -> Option<ThumbwheelOutput> {
        if delta == 0 || self.mode == ThumbwheelMode::Off {
            return None;
        }
        let forward = if self.invert { delta < 0 } else { delta > 0 };
        Some(match (self.mode, forward) {
            (ThumbwheelMode::Volume, true) => ThumbwheelOutput::Button(ButtonAction::VolumeUp),
            (ThumbwheelMode::Volume, false) => ThumbwheelOutput::Button(ButtonAction::VolumeDown),
            (ThumbwheelMode::Zoom, true) => ThumbwheelOutput::Button(ButtonAction::ZoomIn),
            (ThumbwheelMode::Zoom, false) => ThumbwheelOutput::Button(ButtonAction::ZoomOut),
            (ThumbwheelMode::Scroll, true) => ThumbwheelOutput::HorizontalScroll(1),
            (ThumbwheelMode::Scroll, false) => ThumbwheelOutput::HorizontalScroll(-1),
            (ThumbwheelMode::Off, _) => unreachable!("guarded above"),
        })
    }
}

// ============================================================================
// Gaming Configuration
// ============================================================================

/// One gaming DPI preset (Settings > Gaming).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamingPreset {
    pub name: String,
    pub dpi: u16,
    #[serde(default)]
    pub color: String,
}

fn default_gaming_presets() -> Vec<GamingPreset> {
    [("Precision", 400, "blue"), ("Normal", 1000, "green"), ("Fast", 3200, "red")]
        .into_iter()
        .map(|(name, dpi, color)| GamingPreset { name: name.into(), dpi, color: color.into() })
        .collect()
}
fn default_active_preset() -> usize { 1 }
fn default_keep() -> String { "keep".to_string() }
fn default_none() -> String { "none".to_string() }

/// Gaming mode (the on/off state itself lives in the daemon; `enabled` in
/// the file is the Settings app's mirror and is not read).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamingConfig {
    /// Hide the radial menu while gaming mode is on.
    #[serde(default = "default_true")]
    pub suppress_overlay: bool,
    /// Index into `dpi_profiles` applied while gaming mode is on.
    #[serde(default = "default_active_preset")]
    pub active_dpi_profile: usize,
    /// DPI presets (1 to 5) the ring button or DPI cycle steps through.
    #[serde(default = "default_gaming_presets")]
    pub dpi_profiles: Vec<GamingPreset>,
    /// Turn on while Feral GameMode is active.
    #[serde(default)]
    pub auto_gamemode: bool,
    /// Turn on while one of these apps (window class, any case) is in front.
    #[serde(default)]
    pub auto_apps: Vec<String>,
    /// The Actions Ring button in games: "none", "dpi_shift" or "dpi_cycle".
    #[serde(default = "default_none")]
    pub ring_button: String,
    /// The scroll wheel in games: "keep", "ratchet" or "freespin".
    #[serde(default = "default_keep")]
    pub wheel: String,
    /// Pulse once per stage (1 to 5) when the preset changes.
    #[serde(default = "default_true")]
    pub dpi_pulse: bool,
}

impl Default for GamingConfig {
    fn default() -> Self {
        Self {
            suppress_overlay: true,
            active_dpi_profile: default_active_preset(),
            dpi_profiles: default_gaming_presets(),
            auto_gamemode: false,
            auto_apps: Vec::new(),
            ring_button: default_none(),
            wheel: default_keep(),
            dpi_pulse: true,
        }
    }
}

impl GamingConfig {
    /// Whether `app` (a window class) turns gaming mode on.
    pub fn auto_app(&self, app: &str) -> bool {
        self.auto_apps.iter().any(|a| a.eq_ignore_ascii_case(app))
    }

    /// What the ring button does in games (None = its normal job).
    pub fn ring_action(&self) -> Option<ButtonAction> {
        match self.ring_button.as_str() {
            "dpi_shift" => Some(ButtonAction::DpiShift),
            "dpi_cycle" => Some(ButtonAction::DpiCycle),
            _ => None,
        }
    }
}

// ============================================================================
// Keyboard Configuration (BETA, opt-in)
// ============================================================================

/// MX Keys S HID++ options (battery readback + backlight). BETA.
///
/// Off by default. While disabled the daemon never opens or talks HID++ to any
/// keyboard, so a normal mouse-only setup is completely unaffected. Even when
/// enabled, the HID++ paths only run in response to an explicit D-Bus call.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MxKeysConfig {
    /// Allow the daemon to talk HID++ to an MX Keys S keyboard for battery
    /// readback and backlight control. Volatile reads are safe; the backlight
    /// SET is UNVERIFIED on hardware (see `hidpp::device::HidppDevice::set_backlight`).
    #[serde(default)]
    pub enabled: bool,
    /// Move the keyboard to the same computer when the mouse switches
    /// (matched by host name). Off by default.
    #[serde(default)]
    pub move_together: bool,
}

/// Generic keyboard remap + MX Keys S support. BETA, opt-in.
///
/// The whole section is inert unless `enabled` is true:
/// - `enabled` false (default): no keyboard is ever grabbed, opened, or remapped.
/// - `enabled` true + non-empty `remap`: the first physical keyboard is grabbed
///   (EVIOCGRAB) and its events forwarded through a virtual keyboard with the
///   listed source evdev key codes rewritten to their targets.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct KeyboardConfig {
    /// Master switch for the generic remap path. Off by default.
    #[serde(default)]
    pub enabled: bool,

    /// Generic remap table: source evdev key code -> target evdev key code.
    /// JSON object with stringified integer keys, e.g. `{"58": 29}`
    /// (CapsLock -> LeftCtrl). Empty by default; an empty table never triggers
    /// a device grab.
    #[serde(default)]
    pub remap: std::collections::HashMap<u16, u16>,

    /// MX Keys S HID++ options (battery + backlight). Independent of the
    /// generic remap switch above.
    #[serde(default)]
    pub mx_keys: MxKeysConfig,
}

impl KeyboardConfig {
    /// Whether the generic remap path should grab a keyboard: only when enabled
    /// AND at least one remap entry exists. Prevents a misconfigured-but-enabled
    /// section from grabbing the keyboard with an empty (identity) table.
    pub fn remap_active(&self) -> bool {
        self.enabled && !self.remap.is_empty()
    }
}

/// `battery` section. The tray and Settings also read `alert_mouse` and
/// `alert_keyboard` (both default true) from the same object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatteryAlertConfig {
    /// Alert when a device on battery drops to this percent (10, 15 or 20).
    #[serde(default = "default_alert_percent")]
    pub alert_percent: u8,
}

fn default_alert_percent() -> u8 {
    15
}

impl Default for BatteryAlertConfig {
    fn default() -> Self {
        Self { alert_percent: default_alert_percent() }
    }
}

// ============================================================================
// Main Configuration
// ============================================================================

/// Main configuration structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    // ---- MX Keypad ----
    #[serde(default)]
    pub keypad: KeypadConfig,

    /// Haptic feedback settings
    #[serde(default)]
    pub haptics: HapticConfig,

    /// Current theme name
    #[serde(default = "default_theme")]
    pub theme: String,

    /// Enable blur effects (may be auto-disabled on slow GPUs)
    #[serde(default = "default_true")]
    pub blur_enabled: bool,

    /// Button action assignments
    #[serde(default)]
    pub buttons: ButtonsConfig,

    /// Thumb-wheel behaviour (HID++ ThumbWheel 0x2150)
    #[serde(default)]
    pub thumbwheel: ThumbwheelConfig,

    /// Gaming mode: DPI presets, the ring in games, automatic mode.
    #[serde(default)]
    pub gaming: GamingConfig,

    /// Low-battery alert level (the tray notice, Settings, the haptic).
    #[serde(default)]
    pub battery: BatteryAlertConfig,

    /// Keyboard support (generic remap + MX Keys S). BETA, opt-in, off by default.
    #[serde(default)]
    pub keyboard: KeyboardConfig,

    /// Per-device overrides keyed by unit id ("0x1234ABCD", as `GetUnitId`
    /// reports it): any subset of this file's keys, deep-merged over the
    /// top-level values when that device connects. Single-mouse users never
    /// need this; two mice on one machine keep separate button maps with it.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub devices: std::collections::HashMap<String, serde_json::Value>,

    /// Unit key whose overrides are currently applied (not serialized).
    #[serde(skip)]
    pub active_unit: Option<String>,

    /// The focused app whose profile carries button overrides, with those
    /// overrides (profiles.json `hardware.<class>.buttons` and `.custom`,
    /// keyed like `buttons.custom`). Set on focus change, not serialized.
    #[serde(skip)]
    pub active_app: Option<String>,
    #[serde(skip)]
    pub app_buttons: std::collections::HashMap<String, ButtonAction>,
    #[serde(skip)]
    pub app_custom: std::collections::HashMap<String, CustomAction>,

    /// Configuration file path (not serialized)
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
}

/// Recursively merge `over` into `base`: objects merge key by key, anything
/// else is replaced.
fn deep_merge(base: &mut serde_json::Value, over: &serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(b), serde_json::Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

fn default_theme() -> String {
    "catppuccin-mocha".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keypad: KeypadConfig::default(),
            haptics: HapticConfig::default(),
            theme: default_theme(),
            blur_enabled: true,
            buttons: ButtonsConfig::default(),
            thumbwheel: ThumbwheelConfig::default(),
            gaming: GamingConfig::default(),
            battery: BatteryAlertConfig::default(),
            keyboard: KeyboardConfig::default(),
            devices: std::collections::HashMap::new(),
            active_unit: None,
            active_app: None,
            app_buttons: std::collections::HashMap::new(),
            app_custom: std::collections::HashMap::new(),
            config_path: None,
        }
    }
}

impl Config {
    /// Get the default config directory path
    pub fn default_config_dir() -> Option<PathBuf> {
        dirs::config_dir().map(|p| p.join(CONFIG_DIR))
    }

    /// Get the default config file path
    pub fn default_config_path() -> Option<PathBuf> {
        Self::default_config_dir().map(|p| p.join(CONFIG_FILE))
    }

    /// Load configuration from the default location
    ///
    /// Returns default config if file doesn't exist.
    pub fn load_default() -> Result<Self, ConfigError> {
        match Self::default_config_path() {
            Some(path) => Self::load(&path),
            None => {
                tracing::warn!("Could not determine config directory, using defaults");
                Ok(Self::default())
            }
        }
    }

    /// Load configuration from file path
    ///
    /// Returns default config if file doesn't exist.
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        let path = path.as_ref();

        // If file doesn't exist, return defaults
        if !path.exists() {
            tracing::info!(path = %path.display(), "Config file not found, using defaults");
            return Ok(Self { config_path: Some(path.to_path_buf()), ..Self::default() });
        }

        // Read and parse the file
        let contents = fs::read_to_string(path).map_err(ConfigError::IoError)?;
        let mut config: Config =
            serde_json::from_str(&contents).map_err(ConfigError::ParseError)?;

        // Validate and clamp values
        config.haptics.validate();
        config.config_path = Some(path.to_path_buf());

        tracing::info!(
            path = %path.display(),
            default_pattern = %config.haptics.default_pattern,
            haptics_enabled = config.haptics.enabled,
            theme = %config.theme,
            gesture_button = %config.buttons.gesture,
            thumb_button = %config.buttons.thumb,
            "Configuration loaded"
        );

        Ok(config)
    }

    /// Save configuration to file
    pub fn save(&self) -> Result<(), ConfigError> {
        let path = match &self.config_path {
            Some(p) => p.clone(),
            None => Self::default_config_path()
                .ok_or_else(|| ConfigError::ValidationError("No config path".to_string()))?,
        };

        // Ensure directory exists
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(ConfigError::IoError)?;
        }

        // Serialize and write
        let contents = serde_json::to_string_pretty(self).map_err(ConfigError::ParseError)?;
        fs::write(&path, contents).map_err(ConfigError::IoError)?;

        tracing::info!(path = %path.display(), "Configuration saved");
        Ok(())
    }

    /// Create default config file if it doesn't exist
    pub fn create_default_if_missing() -> Result<Self, ConfigError> {
        let config = Self::load_default()?;

        // Save defaults if file didn't exist
        if let Some(path) = &config.config_path {
            if !path.exists() {
                config.save()?;
                tracing::info!(path = %path.display(), "Created default configuration file");
            }
        }

        Ok(config)
    }

    /// Config key for a unit id: "0x" plus eight upper-case hex digits.
    pub fn unit_key(unit_id: u32) -> String {
        format!("0x{:08X}", unit_id)
    }

    fn device_override(&self, unit_key: &str) -> Option<&serde_json::Value> {
        let norm = |k: &str| k.trim().trim_start_matches("0x").trim_start_matches("0X").to_uppercase();
        let want = norm(unit_key);
        self.devices.iter().find(|(k, _)| norm(k) == want).map(|(_, v)| v)
    }

    /// Select the connected device: remember its unit key and, when
    /// `devices` has an entry for it, deep-merge that entry over this config.
    /// Returns whether an override was applied. The base file is never
    /// changed; `ReloadConfig` re-applies the same unit.
    pub fn apply_device_overrides(&mut self, unit_key: &str) -> bool {
        self.active_unit = Some(unit_key.to_string());
        let overrides = match self.device_override(unit_key) {
            Some(v) if v.is_object() => v.clone(),
            _ => return false,
        };
        let mut base = match serde_json::to_value(&*self) {
            Ok(v) => v,
            Err(_) => return false,
        };
        deep_merge(&mut base, &overrides);
        match serde_json::from_value::<Config>(base) {
            Ok(mut merged) => {
                merged.haptics.validate();
                merged.config_path = self.config_path.clone();
                merged.devices = std::mem::take(&mut self.devices);
                merged.active_unit = Some(unit_key.to_string());
                merged.active_app = self.active_app.take();
                merged.app_buttons = std::mem::take(&mut self.app_buttons);
                merged.app_custom = std::mem::take(&mut self.app_custom);
                *self = merged;
                true
            }
            Err(e) => {
                tracing::warn!(unit = unit_key, error = %e, "Per-device overrides ignored (not valid config)");
                false
            }
        }
    }

    /// Check if haptics are enabled
    pub fn haptics_enabled(&self) -> bool {
        self.haptics.enabled
    }

    /// Get default haptic pattern name
    pub fn default_haptic_pattern(&self) -> &str {
        &self.haptics.default_pattern
    }

    /// Whether the gesture button resolves to per-direction actions.
    pub fn directional_gestures_enabled(&self) -> bool {
        self.buttons.gesture_directions.enabled
    }

    /// Action for a classified gesture. A click falls back to the plain
    /// `buttons.gesture` assignment when no explicit click action is set.
    pub fn gesture_direction_action(&self, direction: crate::gesture::GestureDirection) -> ButtonAction {
        use crate::gesture::GestureDirection;
        let d = &self.buttons.gesture_directions;
        match direction {
            GestureDirection::Up => d.up,
            GestureDirection::Down => d.down,
            GestureDirection::Left => d.left,
            GestureDirection::Right => d.right,
            GestureDirection::UpLeft => d.up_left,
            GestureDirection::UpRight => d.up_right,
            GestureDirection::DownLeft => d.down_left,
            GestureDirection::DownRight => d.down_right,
            GestureDirection::Click => d.click.unwrap_or(self.buttons.gesture),
        }
    }

    /// Classify a finished drag and resolve its action. Diagonals only take
    /// part once one of them has an action, and a diagonal left at `none`
    /// hands the drag to its dominant axis, so a four-way setup keeps working
    /// unchanged when a single corner is filled in. `dpi` is the DPI the
    /// mouse runs at (the drag distance is defined at 1000 and scaled to it;
    /// unknown = used as is).
    pub fn classify_gesture(&self, dx: i32, dy: i32, dpi: Option<u16>) -> (crate::gesture::GestureDirection, ButtonAction) {
        let d = &self.buttons.gesture_directions;
        let threshold = crate::gesture::scaled_threshold(d.threshold_px, dpi);
        let mut direction = crate::gesture::classify(dx, dy, threshold, d.has_diagonals());
        if direction.is_diagonal() && self.gesture_direction_action(direction) == ButtonAction::None {
            direction = crate::gesture::classify(dx, dy, threshold, false);
        }
        (direction, self.gesture_direction_action(direction))
    }

    /// The `buttons.custom` slot a directional gesture's custom action lives
    /// in: `gesture_up`, `gesture_down_left`, and so on. A plain press uses
    /// `gesture_click` when it has its own action and the gesture button's
    /// own `gesture` slot otherwise.
    pub fn gesture_custom_slot(&self, direction: crate::gesture::GestureDirection) -> String {
        use crate::gesture::GestureDirection;
        let name = match direction {
            GestureDirection::Up => "up",
            GestureDirection::Down => "down",
            GestureDirection::Left => "left",
            GestureDirection::Right => "right",
            GestureDirection::UpLeft => "up_left",
            GestureDirection::UpRight => "up_right",
            GestureDirection::DownLeft => "down_left",
            GestureDirection::DownRight => "down_right",
            GestureDirection::Click if self.buttons.gesture_directions.click.is_some() => "click",
            GestureDirection::Click => return "gesture".to_string(),
        };
        format!("gesture_{name}")
    }

    /// Get the configured action for a HID++ CID (Control ID): the focused
    /// app's override first, then the global assignment.
    pub fn action_for_cid(&self, cid: u16) -> ButtonAction {
        use crate::hidraw::button_cid;
        if let Some(action) = self.app_button(cid) {
            return action;
        }
        match cid {
            button_cid::GESTURE_BUTTON => self.buttons.gesture,
            button_cid::HAPTIC => self.buttons.thumb,
            button_cid::MIDDLE_BUTTON => self.buttons.middle,
            button_cid::BACK_BUTTON => self.buttons.back,
            button_cid::FORWARD_BUTTON => self.buttons.forward,
            button_cid::SMART_SHIFT => self.buttons.shift_wheel,
            _ => self.extra_control_action(cid).unwrap_or(ButtonAction::None),
        }
    }

    /// The config key a CID's button action lives under: the named slot, or
    /// the `buttons.controls` key form "0x00D7" (also the `buttons.custom` key).
    pub fn slot_for_cid(cid: u16) -> String {
        use crate::hidraw::button_cid;
        match cid {
            button_cid::GESTURE_BUTTON => "gesture".into(),
            button_cid::HAPTIC => "thumb".into(),
            button_cid::MIDDLE_BUTTON => "middle".into(),
            button_cid::BACK_BUTTON => "back".into(),
            button_cid::FORWARD_BUTTON => "forward".into(),
            button_cid::SMART_SHIFT => "shift_wheel".into(),
            other => format!("0x{other:04X}"),
        }
    }

    /// The custom action for a slot or control key (case-insensitive hex),
    /// the focused app's own first.
    pub fn custom_action(&self, source: &str) -> Option<&CustomAction> {
        fn find<'a>(
            map: &'a std::collections::HashMap<String, CustomAction>,
            source: &str,
        ) -> Option<&'a CustomAction> {
            map.iter().find(|(k, _)| k.eq_ignore_ascii_case(source)).map(|(_, v)| v)
        }
        if self.app_buttons.keys().any(|k| k.eq_ignore_ascii_case(source)) {
            if let Some(custom) = find(&self.app_custom, source) {
                return Some(custom);
            }
        }
        find(&self.buttons.custom, source)
    }

    /// The focused app's override for a CID, if its profile has one.
    fn app_button(&self, cid: u16) -> Option<ButtonAction> {
        if self.app_buttons.is_empty() {
            return None;
        }
        let slot = Self::slot_for_cid(cid);
        self.app_buttons
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&slot) || parse_control_cid(k) == Some(cid))
            .map(|(_, action)| *action)
    }

    /// Select the focused app's button overrides (None = no profiled app, or
    /// one without button overrides).
    pub fn set_app_overrides(
        &mut self,
        app: Option<String>,
        buttons: std::collections::HashMap<String, ButtonAction>,
        custom: std::collections::HashMap<String, CustomAction>,
    ) {
        self.active_app = app;
        self.app_buttons = buttons;
        self.app_custom = custom;
    }

    /// Action configured under `buttons.controls` for a CID, if any.
    fn extra_control_action(&self, cid: u16) -> Option<ButtonAction> {
        self.buttons
            .controls
            .iter()
            .find(|(key, _)| parse_control_cid(key) == Some(cid))
            .map(|(_, action)| *action)
    }

    /// Every CID named under `buttons.controls` (any action, including `none`),
    /// so a reload can clear the divert of a control returned to native.
    pub fn extra_control_cids(&self) -> Vec<u16> {
        let mut cids: Vec<u16> = self
            .buttons
            .controls
            .keys()
            .chain(self.app_buttons.keys())
            .filter_map(|k| parse_control_cid(k))
            .collect();
        cids.sort_unstable();
        cids.dedup();
        cids
    }

    /// CIDs of the non-gesture buttons (back, forward, middle, shift-wheel) the
    /// user has reassigned away from their native default. Only these are
    /// HID++-diverted so the daemon can apply the chosen action; buttons left at
    /// their native default are not diverted and keep hardware behaviour intact.
    pub fn remapped_button_cids(&self) -> Vec<u16> {
        use crate::hidraw::button_cid;
        let mut cids = Vec::new();
        // Effective actions: a focused app's override counts too.
        for (cid, native) in [
            (button_cid::BACK_BUTTON, ButtonAction::Back),
            (button_cid::FORWARD_BUTTON, ButtonAction::Forward),
            (button_cid::MIDDLE_BUTTON, ButtonAction::MiddleClick),
            (button_cid::SMART_SHIFT, ButtonAction::Smartshift),
        ] {
            if self.action_for_cid(cid) != native {
                cids.push(cid);
            }
        }
        // Extra controls carry an action only when one is configured; the
        // named slots above stay authoritative for their own CIDs.
        for cid in self.extra_control_cids() {
            if Self::managed_button_cids().contains(&cid)
                || cid == button_cid::GESTURE_BUTTON
                || cid == button_cid::HAPTIC
            {
                continue;
            }
            let action = self.app_button(cid).or_else(|| self.extra_control_action(cid));
            if action.is_some_and(|a| a != ButtonAction::None) {
                cids.push(cid);
            }
        }
        cids
    }

    /// The full set of non-gesture button CIDs the daemon may divert. Used on
    /// config reload to clear the divert for any button returned to its native
    /// default so its hardware behaviour comes back without a reconnect.
    pub fn managed_button_cids() -> [u16; 4] {
        use crate::hidraw::button_cid;
        [
            button_cid::BACK_BUTTON,
            button_cid::FORWARD_BUTTON,
            button_cid::MIDDLE_BUTTON,
            button_cid::SMART_SHIFT,
        ]
    }
}

// ============================================================================
// Shared Config (for hot-reload)
// ============================================================================

use std::sync::{Arc, RwLock};

/// Thread-safe shared configuration for hot-reload support
pub type SharedConfig = Arc<RwLock<Config>>;

/// Create a new shared config with defaults
pub fn new_shared_config() -> SharedConfig {
    Arc::new(RwLock::new(Config::default()))
}

/// Create a new shared config from file (or defaults if file doesn't exist)
pub fn load_shared_config() -> Result<SharedConfig, ConfigError> {
    let config = Config::load_default()?;
    Ok(Arc::new(RwLock::new(config)))
}

// ============================================================================
// Error Types
// ============================================================================

/// Configuration error type
#[derive(Debug)]
pub enum ConfigError {
    /// I/O error reading/writing file
    IoError(std::io::Error),
    /// JSON parsing error
    ParseError(serde_json::Error),
    /// Validation error
    ValidationError(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::IoError(e) => write!(f, "I/O error: {}", e),
            ConfigError::ParseError(e) => write!(f, "Parse error: {}", e),
            ConfigError::ValidationError(msg) => write!(f, "Validation error: {}", msg),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::IoError(e) => Some(e),
            ConfigError::ParseError(e) => Some(e),
            ConfigError::ValidationError(_) => None,
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_gesture_config_keeps_directional_gestures_off() {
        let json = r#"{ "buttons": { "gesture": "copy" } }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(!config.directional_gestures_enabled());
        assert_eq!(config.buttons.gesture, ButtonAction::Copy);
        assert_eq!(config.buttons.gesture_directions, GestureDirectionsConfig::default());
        assert_eq!(config.buttons.gesture_directions.threshold_px, 15);
    }

    #[test]
    fn diagonals_only_take_part_once_one_is_assigned() {
        use crate::gesture::GestureDirection;
        let four_way: Config = serde_json::from_str(r#"{
            "buttons": { "gesture_directions": { "enabled": true, "up": "show_desktop", "right": "forward", "threshold_px": 10 } }
        }"#).unwrap();
        assert!(!four_way.buttons.gesture_directions.has_diagonals());
        // Up-right at 45 degrees resolves to the horizontal axis, as before.
        assert_eq!(four_way.classify_gesture(50, -50, None), (GestureDirection::Right, ButtonAction::Forward));

        let with_corner: Config = serde_json::from_str(r#"{
            "buttons": { "gesture_directions": { "enabled": true, "up": "show_desktop", "right": "forward",
                "up_right": "maximize_window", "threshold_px": 10 } }
        }"#).unwrap();
        assert!(with_corner.buttons.gesture_directions.has_diagonals());
        assert_eq!(with_corner.classify_gesture(50, -50, None), (GestureDirection::UpRight, ButtonAction::MaximizeWindow));
        // An unassigned corner hands the drag to its dominant axis.
        assert_eq!(with_corner.classify_gesture(-40, -50, None), (GestureDirection::Up, ButtonAction::ShowDesktop));
        assert_eq!(with_corner.classify_gesture(3, -2, None), (GestureDirection::Click, ButtonAction::VirtualDesktops));
        // The distance is defined at 1000 DPI: at 4000 the same setting is
        // four times the counts, so a 12-count drag is a click there and a
        // 40-count one is not; at 500 it is half.
        assert_eq!(with_corner.classify_gesture(0, -12, Some(4000)).0, GestureDirection::Click);
        assert_eq!(with_corner.classify_gesture(0, -40, Some(4000)).0, GestureDirection::Up);
        assert_eq!(with_corner.classify_gesture(0, -5, Some(500)).0, GestureDirection::Up);
        assert_eq!(with_corner.classify_gesture(0, -12, Some(1000)).0, GestureDirection::Up);
    }

    #[test]
    fn gesture_custom_slots_are_named_by_direction() {
        use crate::gesture::GestureDirection;
        let config: Config = serde_json::from_str(r#"{
            "buttons": { "gesture": "custom", "gesture_directions": { "enabled": true, "up": "custom" },
                "custom": { "gesture_up": { "kind": "shortcut", "value": "super+Up" },
                            "gesture": { "kind": "shortcut", "value": "super+d" } } }
        }"#).unwrap();
        assert_eq!(config.gesture_custom_slot(GestureDirection::Up), "gesture_up");
        assert_eq!(config.gesture_custom_slot(GestureDirection::DownLeft), "gesture_down_left");
        assert_eq!(config.gesture_custom_slot(GestureDirection::Click), "gesture");
        assert_eq!(config.custom_action("gesture_up").map(|c| c.value.as_str()), Some("super+Up"));
        let with_click: Config = serde_json::from_str(r#"{
            "buttons": { "gesture_directions": { "enabled": true, "click": "custom" } }
        }"#).unwrap();
        assert_eq!(with_click.gesture_custom_slot(GestureDirection::Click), "gesture_click");
    }

    #[test]
    fn gesture_directions_parse_partial_section_and_fall_back_for_click() {
        use crate::gesture::GestureDirection;
        let json = r#"{
            "buttons": {
                "gesture": "virtual_desktops",
                "gesture_directions": {
                    "enabled": true,
                    "up": "show_desktop",
                    "left": "switch_desktop_left",
                    "threshold_px": 64
                }
            }
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(config.directional_gestures_enabled());
        assert_eq!(config.gesture_direction_action(GestureDirection::Up), ButtonAction::ShowDesktop);
        assert_eq!(config.gesture_direction_action(GestureDirection::Down), ButtonAction::None);
        assert_eq!(config.gesture_direction_action(GestureDirection::Left), ButtonAction::SwitchDesktopLeft);
        assert_eq!(config.gesture_direction_action(GestureDirection::Right), ButtonAction::None);
        assert_eq!(config.gesture_direction_action(GestureDirection::Click), ButtonAction::VirtualDesktops);
        assert_eq!(config.buttons.gesture_directions.threshold_px, 64);
    }

    #[test]
    fn gesture_directions_explicit_click_overrides_gesture_action() {
        use crate::gesture::GestureDirection;
        let json = r#"{
            "buttons": {
                "gesture": "virtual_desktops",
                "gesture_directions": { "enabled": true, "click": "task_switcher" }
            }
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.gesture_direction_action(GestureDirection::Click), ButtonAction::TaskSwitcher);
    }

    #[test]
    fn gesture_directions_disabled_section_is_inert() {
        let json = r#"{
            "buttons": {
                "gesture_directions": { "enabled": false, "up": "copy" }
            }
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(!config.directional_gestures_enabled());
        assert_eq!(config.action_for_cid(crate::hidraw::button_cid::GESTURE_BUTTON), ButtonAction::VirtualDesktops);
    }

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.haptics.default_pattern, "subtle_collision");
        assert!(config.haptics.enabled);
        assert_eq!(config.theme, "catppuccin-mocha");
    }

    #[test]
    fn test_haptic_config_defaults() {
        let haptic = HapticConfig::default();
        assert!(haptic.enabled);
        assert_eq!(haptic.default_pattern, "subtle_collision");
        assert_eq!(haptic.per_event.menu_appear, "damp_state_change");
        assert_eq!(haptic.per_event.slice_change, "subtle_collision");
        assert_eq!(haptic.per_event.confirm, "sharp_state_change");
        assert_eq!(haptic.per_event.invalid, "angry_alert");
        assert_eq!(haptic.per_event.window_switch, "subtle_collision");
        assert!(haptic.window_switch_enabled);
        assert_eq!(haptic.per_event.monitor_switch, "subtle_collision");
        assert!(haptic.monitor_switch_enabled);
    }

    #[test]
    fn test_haptic_intensity_default() {
        // Field default must match the Settings UI default (70).
        assert_eq!(HapticConfig::default().intensity, 70);
        assert_eq!(default_intensity(), 70);
    }

    #[test]
    fn test_haptic_intensity_serde_roundtrip() {
        // Explicit value survives a serialize/deserialize round-trip.
        let cfg = HapticConfig { intensity: 42, ..HapticConfig::default() };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"intensity\":42"), "serialized: {json}");
        let back: HapticConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.intensity, 42);
    }

    #[test]
    fn test_haptic_intensity_from_partial_json() {
        // The Settings UI writes intensity as part of the haptics block.
        let json = r#"{"haptics": {"intensity": 30}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.haptics.intensity, 30);
    }

    #[test]
    fn test_haptic_intensity_missing_uses_default() {
        // Older configs without the field fall back to the default (no drop).
        let json = r#"{"haptics": {"enabled": true}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.haptics.intensity, 70);
    }

    #[test]
    fn test_haptic_intensity_clamped_on_validate() {
        // Out-of-range values are clamped to 0..=100 on load.
        let mut high: HapticConfig = serde_json::from_str(r#"{"intensity": 250}"#).unwrap();
        high.validate();
        assert_eq!(high.intensity, 100);

        let mut ok: HapticConfig = serde_json::from_str(r#"{"intensity": 55}"#).unwrap();
        ok.validate();
        assert_eq!(ok.intensity, 55);
    }

    #[test]
    fn test_haptic_config_slice_debounce_defaults() {
        let haptic = HapticConfig::default();
        assert_eq!(haptic.slice_debounce_ms, 20);
        assert_eq!(haptic.reentry_debounce_ms, 50);
    }

    #[test]
    fn test_haptic_disabled_check() {
        let mut config = HapticConfig::default();
        assert!(!config.is_disabled());

        config.enabled = false;
        assert!(config.is_disabled());
    }

    #[test]
    fn test_config_json_parsing() {
        let json = r#"{
            "haptics": {
                "enabled": true,
                "default_pattern": "sharp_collision",
                "per_event": {
                    "menu_appear": "happy_alert",
                    "slice_change": "whisper_collision"
                }
            },
            "theme": "vaporwave"
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.haptics.default_pattern, "sharp_collision");
        assert_eq!(config.haptics.per_event.menu_appear, "happy_alert");
        assert_eq!(config.haptics.per_event.slice_change, "whisper_collision");
        // Defaults should fill in missing fields
        assert_eq!(config.haptics.per_event.confirm, "sharp_state_change");
        assert_eq!(config.theme, "vaporwave");
    }

    #[test]
    fn test_config_json_minimal() {
        // Minimal config should use all defaults
        let json = r#"{}"#;
        let config: Config = serde_json::from_str(json).unwrap();

        assert!(config.haptics.enabled);
        assert_eq!(config.haptics.default_pattern, "subtle_collision");
        assert_eq!(config.theme, "catppuccin-mocha");
    }

    #[test]
    fn test_disabled_haptics_via_enabled_field() {
        let json = r#"{"haptics": {"enabled": false}}"#;
        let config: Config = serde_json::from_str(json).unwrap();

        assert!(!config.haptics_enabled());
        assert!(config.haptics.is_disabled());
    }

    #[test]
    fn test_haptics_enabled_getter() {
        let config = Config::default();
        assert!(config.haptics_enabled());
        assert_eq!(config.default_haptic_pattern(), "subtle_collision");
    }

    #[test]
    fn test_config_serialization() {
        let config = Config::default();
        let json = serde_json::to_string_pretty(&config).unwrap();

        // Should contain expected fields
        assert!(json.contains("haptics"));
        assert!(json.contains("default_pattern"));
        assert!(json.contains("catppuccin-mocha"));
        assert!(json.contains("buttons"));
        assert!(json.contains("virtual_desktops"));
        assert!(json.contains("radial_menu"));
    }

    // ========================================================================
    // Button Action Config Tests
    // ========================================================================

    #[test]
    fn test_button_action_serde_all_variants() {
        // Test that all action IDs from Settings UI deserialize correctly
        let actions = vec![
            ("\"radial_menu\"", ButtonAction::RadialMenu),
            ("\"virtual_desktops\"", ButtonAction::VirtualDesktops),
            ("\"middle_click\"", ButtonAction::MiddleClick),
            ("\"back\"", ButtonAction::Back),
            ("\"forward\"", ButtonAction::Forward),
            ("\"copy\"", ButtonAction::Copy),
            ("\"paste\"", ButtonAction::Paste),
            ("\"undo\"", ButtonAction::Undo),
            ("\"redo\"", ButtonAction::Redo),
            ("\"screenshot\"", ButtonAction::Screenshot),
            ("\"screenshot_portal_clipboard\"", ButtonAction::ScreenshotPortalClipboard),
            ("\"screenshot_portal_save\"", ButtonAction::ScreenshotPortalSave),
            ("\"screenshot_portal_both\"", ButtonAction::ScreenshotPortalBoth),
            ("\"smartshift\"", ButtonAction::Smartshift),
            ("\"scroll_left_right\"", ButtonAction::ScrollLeftRight),
            ("\"volume_up\"", ButtonAction::VolumeUp),
            ("\"volume_down\"", ButtonAction::VolumeDown),
            ("\"play_pause\"", ButtonAction::PlayPause),
            ("\"mute\"", ButtonAction::Mute),
            ("\"zoom_in\"", ButtonAction::ZoomIn),
            ("\"zoom_out\"", ButtonAction::ZoomOut),
            ("\"none\"", ButtonAction::None),
            ("\"custom\"", ButtonAction::Custom),
        ];

        for (json, expected) in actions {
            let result: ButtonAction = serde_json::from_str(json).unwrap();
            assert_eq!(result, expected, "Failed for JSON: {}", json);
        }
    }

    #[test]
    fn test_button_action_serialize_roundtrip() {
        let action = ButtonAction::VirtualDesktops;
        let json = serde_json::to_string(&action).unwrap();
        assert_eq!(json, "\"virtual_desktops\"");

        let back: ButtonAction = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ButtonAction::VirtualDesktops);
    }

    #[test]
    fn test_buttons_config_defaults_match_settings_ui() {
        // Default button assignments must match Python Settings UI defaults
        // from settings_constants.py _BASE_DEFAULT_BUTTON_ACTIONS
        let config = ButtonsConfig::default();
        assert_eq!(config.gesture, ButtonAction::VirtualDesktops);
        assert_eq!(config.thumb, ButtonAction::RadialMenu);
        assert_eq!(config.middle, ButtonAction::MiddleClick);
        assert_eq!(config.shift_wheel, ButtonAction::Smartshift);
        assert_eq!(config.forward, ButtonAction::Forward);
        assert_eq!(config.back, ButtonAction::Back);
        assert_eq!(config.horizontal_scroll, ButtonAction::ScrollLeftRight);
    }

    #[test]
    fn test_config_with_buttons_section() {
        // Simulate the JSON that Settings UI writes
        let json = r#"{
            "buttons": {
                "gesture": "virtual_desktops",
                "middle": "middle_click",
                "shift_wheel": "smartshift",
                "thumb": "radial_menu"
            }
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.buttons.gesture, ButtonAction::VirtualDesktops);
        assert_eq!(config.buttons.thumb, ButtonAction::RadialMenu);
        assert_eq!(config.buttons.middle, ButtonAction::MiddleClick);
        assert_eq!(config.buttons.shift_wheel, ButtonAction::Smartshift);
        // Unspecified buttons use defaults
        assert_eq!(config.buttons.forward, ButtonAction::Forward);
        assert_eq!(config.buttons.back, ButtonAction::Back);
    }

    #[test]
    fn test_config_without_buttons_section_backward_compat() {
        // Existing config files without a "buttons" section should still work
        let json = r#"{
            "haptics": {"enabled": true},
            "theme": "catppuccin-mocha"
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();
        // Buttons should have sane defaults
        assert_eq!(config.buttons.gesture, ButtonAction::VirtualDesktops);
        assert_eq!(config.buttons.thumb, ButtonAction::RadialMenu);
    }

    #[test]
    fn test_config_swapped_buttons() {
        // User swaps gesture=radial_menu, thumb=virtual_desktops
        let json = r#"{
            "buttons": {
                "gesture": "radial_menu",
                "thumb": "virtual_desktops"
            }
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.buttons.gesture, ButtonAction::RadialMenu);
        assert_eq!(config.buttons.thumb, ButtonAction::VirtualDesktops);
    }

    #[test]
    fn test_button_action_display() {
        assert_eq!(format!("{}", ButtonAction::RadialMenu), "radial_menu");
        assert_eq!(format!("{}", ButtonAction::VirtualDesktops), "virtual_desktops");
        assert_eq!(format!("{}", ButtonAction::MiddleClick), "middle_click");
        assert_eq!(format!("{}", ButtonAction::None), "none");
    }

    // ========================================================================
    // Thumb-Wheel Config Tests
    // ========================================================================

    #[test]
    fn test_thumbwheel_defaults() {
        let tw = ThumbwheelConfig::default();
        assert_eq!(tw.mode, ThumbwheelMode::Off);
        assert!(!tw.invert);
        assert_eq!(tw.speed, 1);
        assert!(!tw.is_diverted());
    }

    #[test]
    fn test_thumbwheel_off_resolves_none() {
        let tw = ThumbwheelConfig::default();
        assert_eq!(tw.resolve(100), None);
        assert_eq!(tw.resolve(-100), None);
    }

    #[test]
    fn test_thumbwheel_zero_delta_resolves_none() {
        let tw = ThumbwheelConfig { mode: ThumbwheelMode::Volume, ..Default::default() };
        assert_eq!(tw.resolve(0), None);
    }

    #[test]
    fn test_thumbwheel_volume_direction() {
        let tw = ThumbwheelConfig { mode: ThumbwheelMode::Volume, ..Default::default() };
        assert_eq!(tw.resolve(5), Some(ThumbwheelOutput::Button(ButtonAction::VolumeUp)));
        assert_eq!(tw.resolve(-5), Some(ThumbwheelOutput::Button(ButtonAction::VolumeDown)));
        assert!(tw.is_diverted());
    }

    #[test]
    fn test_thumbwheel_invert_flips_direction() {
        let tw = ThumbwheelConfig { mode: ThumbwheelMode::Volume, invert: true, speed: 1, ..Default::default() };
        assert_eq!(tw.resolve(5), Some(ThumbwheelOutput::Button(ButtonAction::VolumeDown)));
        assert_eq!(tw.resolve(-5), Some(ThumbwheelOutput::Button(ButtonAction::VolumeUp)));
    }

    #[test]
    fn test_thumbwheel_hardware_invert_only_for_native_scroll() {
        // Issue #127: Scroll is never diverted, so its inversion must be the
        // hardware byte; diverted modes invert in software (resolve()) and
        // must keep the hardware byte 0, or direction would flip twice.
        let scroll = ThumbwheelConfig { mode: ThumbwheelMode::Scroll, invert: true, speed: 1, ..Default::default() };
        assert!(scroll.hardware_invert());
        assert!(!scroll.is_diverted());

        let volume = ThumbwheelConfig { mode: ThumbwheelMode::Volume, invert: true, speed: 1, ..Default::default() };
        assert!(!volume.hardware_invert());
        let zoom = ThumbwheelConfig { mode: ThumbwheelMode::Zoom, invert: true, speed: 1, ..Default::default() };
        assert!(!zoom.hardware_invert());
        let off = ThumbwheelConfig { mode: ThumbwheelMode::Off, invert: true, speed: 1, ..Default::default() };
        assert!(!off.hardware_invert());

        let not_inverted = ThumbwheelConfig { mode: ThumbwheelMode::Scroll, invert: false, speed: 1, ..Default::default() };
        assert!(!not_inverted.hardware_invert());
    }

    #[test]
    fn test_thumbwheel_zoom_and_scroll() {
        let zoom = ThumbwheelConfig { mode: ThumbwheelMode::Zoom, ..Default::default() };
        assert_eq!(zoom.resolve(1), Some(ThumbwheelOutput::Button(ButtonAction::ZoomIn)));
        assert_eq!(zoom.resolve(-1), Some(ThumbwheelOutput::Button(ButtonAction::ZoomOut)));

        let scroll = ThumbwheelConfig { mode: ThumbwheelMode::Scroll, ..Default::default() };
        assert_eq!(scroll.resolve(1), Some(ThumbwheelOutput::HorizontalScroll(1)));
        assert_eq!(scroll.resolve(-1), Some(ThumbwheelOutput::HorizontalScroll(-1)));
    }

    #[test]
    fn test_thumbwheel_repeats_clamped() {
        assert_eq!(ThumbwheelConfig { speed: 0, ..Default::default() }.repeats(), 1);
        assert_eq!(ThumbwheelConfig { speed: 3, ..Default::default() }.repeats(), 3);
        assert_eq!(ThumbwheelConfig { speed: 99, ..Default::default() }.repeats(), 8);
    }

    #[test]
    fn test_thumbwheel_threshold_default_and_clamp() {
        // Issue #204: a config without the field gets the default, and a
        // value that is in the file stays, the old default of 4 included.
        let config: Config = serde_json::from_str(r#"{"thumbwheel": {"mode": "volume", "speed": 2}}"#).unwrap();
        assert_eq!(config.thumbwheel.threshold, 10);
        assert_eq!(config.thumbwheel.counts_per_step(), 10);
        let config: Config = serde_json::from_str(r#"{"thumbwheel": {"mode": "volume", "threshold": 4}}"#).unwrap();
        assert_eq!(config.thumbwheel.threshold, 4);
        assert_eq!(ThumbwheelConfig::default().threshold, 10);
        assert_eq!(ThumbwheelConfig { threshold: 0, ..Default::default() }.counts_per_step(), 1);
        assert_eq!(ThumbwheelConfig { threshold: 12, ..Default::default() }.counts_per_step(), 12);
        assert_eq!(ThumbwheelConfig { threshold: 200, ..Default::default() }.counts_per_step(), 40);
    }

    #[test]
    fn test_thumbwheel_profile_mode_overrides_only_the_mode() {
        let global = ThumbwheelConfig { mode: ThumbwheelMode::Off, invert: true, speed: 3, threshold: 6 };
        let effective = global.clone().with_profile_mode(Some(ThumbwheelMode::Volume));
        assert_eq!(effective.mode, ThumbwheelMode::Volume);
        assert!(effective.invert);
        assert_eq!((effective.speed, effective.threshold), (3, 6));
        assert_eq!(global.with_profile_mode(None).mode, ThumbwheelMode::Off);
    }

    #[test]
    fn test_config_thumbwheel_json_roundtrip() {
        let json = r#"{"thumbwheel": {"mode": "volume", "invert": true, "speed": 4}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.thumbwheel.mode, ThumbwheelMode::Volume);
        assert!(config.thumbwheel.invert);
        assert_eq!(config.thumbwheel.speed, 4);
    }

    #[test]
    fn test_config_without_thumbwheel_backward_compat() {
        let json = r#"{"theme": "catppuccin-mocha"}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.thumbwheel.mode, ThumbwheelMode::Off);
    }

    #[test]
    fn test_action_for_cid() {
        let config = Config::default();
        use crate::hidraw::button_cid;

        assert_eq!(config.action_for_cid(button_cid::GESTURE_BUTTON), ButtonAction::VirtualDesktops);
        assert_eq!(config.action_for_cid(button_cid::HAPTIC), ButtonAction::RadialMenu);
        assert_eq!(config.action_for_cid(button_cid::MIDDLE_BUTTON), ButtonAction::MiddleClick);
        assert_eq!(config.action_for_cid(button_cid::BACK_BUTTON), ButtonAction::Back);
        assert_eq!(config.action_for_cid(button_cid::FORWARD_BUTTON), ButtonAction::Forward);
        assert_eq!(config.action_for_cid(button_cid::SMART_SHIFT), ButtonAction::Smartshift);
        assert_eq!(config.action_for_cid(9999), ButtonAction::None); // Unknown CID
    }

    #[test]
    fn device_overrides_merge_over_the_base_config() {
        let json = r#"{
            "buttons": {"back": "copy", "forward": "paste"},
            "thumbwheel": {"mode": "volume", "speed": 4},
            "devices": {"0x1234abcd": {"buttons": {"back": "undo"}, "thumbwheel": {"speed": 2, "threshold": 9}}}
        }"#;
        let mut config: Config = serde_json::from_str(json).unwrap();
        assert!(!config.apply_device_overrides("0xDEADBEEF"));
        assert_eq!(config.active_unit.as_deref(), Some("0xDEADBEEF"));
        assert_eq!(config.buttons.back, ButtonAction::Copy);
        assert_eq!(config.thumbwheel.threshold, 10);
        assert!(config.apply_device_overrides(&Config::unit_key(0x1234ABCD)));
        assert_eq!(config.buttons.back, ButtonAction::Undo);
        assert_eq!(config.buttons.forward, ButtonAction::Paste, "untouched keys keep the base value");
        assert_eq!(config.thumbwheel.speed, 2);
        assert_eq!(config.thumbwheel.threshold, 9);
        assert_eq!(config.thumbwheel.mode, ThumbwheelMode::Volume);
        assert_eq!(config.devices.len(), 1, "the overrides map survives the merge");
        assert_eq!(Config::unit_key(0xAB), "0x000000AB");
        // a bad override never poisons the config
        let mut bad: Config = serde_json::from_str(r#"{"devices": {"0x1": {"buttons": {"back": "no_such"}}}}"#).unwrap();
        assert!(!bad.apply_device_overrides("0x00000001"));
        assert_eq!(bad.buttons.back, ButtonAction::Back);
    }

    #[test]
    fn app_button_overrides_win_while_the_app_is_focused() {
        use crate::hidraw::button_cid;
        use std::collections::HashMap;
        let mut config = Config::default();
        config.buttons.custom.insert("back".into(), CustomAction { kind: "url".into(), value: "https://a".into(), ..Default::default() });
        assert!(config.remapped_button_cids().is_empty());

        let buttons = HashMap::from([
            ("back".to_string(), ButtonAction::Custom),
            ("0x00D7".to_string(), ButtonAction::TabClose),
            ("middle".to_string(), ButtonAction::MiddleClick),
        ]);
        let custom = HashMap::from([("back".to_string(), CustomAction { kind: "shortcut".into(), value: "F13".into(), ..Default::default() })]);
        config.set_app_overrides(Some("firefox".into()), buttons, custom);
        assert_eq!(config.action_for_cid(button_cid::BACK_BUTTON), ButtonAction::Custom);
        assert_eq!(config.action_for_cid(0x00D7), ButtonAction::TabClose);
        assert_eq!(config.custom_action("back").map(|c| c.value.as_str()), Some("F13"));
        let remapped = config.remapped_button_cids();
        assert!(remapped.contains(&button_cid::BACK_BUTTON));
        assert!(remapped.contains(&0x00D7));
        assert!(!remapped.contains(&button_cid::MIDDLE_BUTTON), "native middle stays native");

        // Selecting the connected mouse keeps the app's overrides.
        assert!(!config.apply_device_overrides("0x00000001"));
        assert_eq!(config.action_for_cid(button_cid::BACK_BUTTON), ButtonAction::Custom);

        config.set_app_overrides(None, HashMap::new(), HashMap::new());
        assert_eq!(config.action_for_cid(button_cid::BACK_BUTTON), ButtonAction::Back);
        assert_eq!(config.custom_action("back").map(|c| c.value.as_str()), Some("https://a"));
        assert!(config.remapped_button_cids().is_empty());
    }

    #[test]
    fn button_action_display_matches_its_config_id() {
        use ButtonAction as A;
        for a in [A::RadialMenu, A::Custom, A::LeftClick, A::RightClick, A::ScrollLeft, A::ScrollRight,
                  A::DpiCycle, A::DpiUp, A::DpiDown, A::DpiShift, A::TabNext, A::TabPrev, A::TabClose,
                  A::TabReopen, A::PageUp, A::PageDown, A::Home, A::End, A::Host1, A::Host2, A::Host3,
                  A::HostNext, A::GamingMode, A::MaximizeWindow, A::MinimizeWindow] {
            assert_eq!(serde_json::to_value(a).unwrap(), serde_json::Value::String(a.to_string()));
        }
    }

    #[test]
    fn extra_controls_carry_actions_and_diverts() {
        use crate::hidraw::button_cid;
        let json = r#"{"buttons": {"controls": {"0x00D7": "copy", "253": "zoom_in", "0x00FE": "none", "junk": "paste", "0x0053": "undo"}}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.action_for_cid(0x00D7), ButtonAction::Copy);
        assert_eq!(config.action_for_cid(253), ButtonAction::ZoomIn);
        assert_eq!(config.action_for_cid(0x00FE), ButtonAction::None);
        // the named back slot wins over a controls entry for the same CID
        assert_eq!(config.action_for_cid(button_cid::BACK_BUTTON), ButtonAction::Back);
        let remapped = config.remapped_button_cids();
        assert!(remapped.contains(&0x00D7) && remapped.contains(&253));
        assert!(!remapped.contains(&0x00FE), "a none entry is not diverted");
        assert!(!remapped.contains(&button_cid::BACK_BUTTON));
        assert_eq!(config.extra_control_cids(), vec![0x0053, 0x00D7, 0x00FD, 0x00FE]);
        assert_eq!(parse_control_cid(" 0X1a0 "), Some(0x01A0));
        assert_eq!(parse_control_cid("junk"), None);
    }

    #[test]
    fn test_remapped_button_cids() {
        use crate::hidraw::button_cid;

        // Defaults are all native, so nothing is diverted.
        assert!(Config::default().remapped_button_cids().is_empty());

        // Reassigning non-gesture buttons away from their default marks them.
        let mut config = Config::default();
        config.buttons.back = ButtonAction::PlayPause;
        config.buttons.middle = ButtonAction::None;
        let cids = config.remapped_button_cids();
        assert!(cids.contains(&button_cid::BACK_BUTTON));
        assert!(cids.contains(&button_cid::MIDDLE_BUTTON));
        assert!(!cids.contains(&button_cid::FORWARD_BUTTON));
        assert!(!cids.contains(&button_cid::SMART_SHIFT));

        // Returning a button to its native default clears it.
        config.buttons.back = ButtonAction::Back;
        assert!(
            !config
                .remapped_button_cids()
                .contains(&button_cid::BACK_BUTTON)
        );
    }

    // ========================================================================
    // Keyboard Config Tests (BETA)
    // ========================================================================

    #[test]
    fn test_keyboard_defaults_disabled() {
        let kb = KeyboardConfig::default();
        assert!(!kb.enabled);
        assert!(kb.remap.is_empty());
        assert!(!kb.mx_keys.enabled);
        // Nothing should grab the keyboard with defaults.
        assert!(!kb.remap_active());
    }

    #[test]
    fn test_keyboard_remap_active_requires_enabled_and_entries() {
        let mut kb = KeyboardConfig::default();
        kb.remap.insert(58, 29); // CapsLock -> LeftCtrl, but still disabled
        assert!(!kb.remap_active());

        kb.enabled = true;
        assert!(kb.remap_active());

        kb.remap.clear();
        // Enabled but empty table must NOT grab.
        assert!(!kb.remap_active());
    }

    #[test]
    fn test_config_without_keyboard_section_backward_compat() {
        // Existing configs with no "keyboard" section must still parse.
        let json = r#"{"theme": "catppuccin-mocha"}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(!config.keyboard.enabled);
        assert!(config.keyboard.remap.is_empty());
        assert!(!config.keyboard.mx_keys.enabled);
    }

    #[test]
    fn test_config_keyboard_json_roundtrip() {
        let json = r#"{
            "keyboard": {
                "enabled": true,
                "remap": {"58": 29, "1": 14},
                "mx_keys": {"enabled": true}
            }
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(config.keyboard.enabled);
        assert_eq!(config.keyboard.remap.get(&58), Some(&29));
        assert_eq!(config.keyboard.remap.get(&1), Some(&14));
        assert!(config.keyboard.mx_keys.enabled);
        assert!(config.keyboard.remap_active());

        // Round-trips back through serialization (string keys in JSON).
        let out = serde_json::to_string(&config).unwrap();
        let reparsed: Config = serde_json::from_str(&out).unwrap();
        assert_eq!(reparsed.keyboard.remap.get(&58), Some(&29));
    }

    #[test]
    fn haptics_keys_written_by_settings_load() {
        let json = r#"{"haptics": {"level": 50, "panel_force": 66, "mute_in_games": false,
            "muted_apps": ["Steam"], "per_event_enabled": {"slice_change": false, "macro_start": true},
            "per_event": {"dpi_change": "knock"}, "window_switch_enabled": false}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        let h = &config.haptics;
        assert_eq!((h.level, h.panel_force, h.mute_in_games), (Some(50), Some(66), false));
        assert!(h.app_muted("steam"));
        assert!(!h.event_enabled("slice_change"));
        assert!(h.event_enabled("macro_start"));
        assert!(!h.event_enabled("macro_finish"));
        assert!(!h.event_enabled("window_switch"));
        assert!(h.event_enabled("dpi_change"));
        assert_eq!(h.per_event.dpi_change, "knock");
        assert_eq!(h.per_event.host_arrive, "happy_alert");
        // absent keys leave the mouse alone
        let config: Config = serde_json::from_str("{}").unwrap();
        assert_eq!((config.haptics.level, config.haptics.panel_force), (None, None));
    }
}
