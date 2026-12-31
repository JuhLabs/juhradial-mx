"""
JuhRadial MX - Settings Constants

Data constants for mouse buttons, navigation, and radial menu actions.

SPDX-License-Identifier: GPL-3.0
"""

# =============================================================================
# MX MASTER 4 BUTTON DEFINITIONS
# Positions for 3/4 angle view (front-top-left perspective)
# Coordinates are normalized (0-1) relative to the drawing area
# line_from: 'top' = line comes from above, 'left' = line comes from left
# =============================================================================
_BASE_MOUSE_BUTTONS = {
    "middle": {
        "name": "Middle Button",
        "action": "Middle Click",
        "pos": (0.58, 0.19),  # Top of MagSpeed scroll wheel
        "line_from": "top",
    },
    "shift_wheel": {
        "name": "Shift Wheel Mode",
        "action": "SmartShift",
        "pos": (0.58, 0.36),  # Square button below scroll wheel
        "line_from": "top",
    },
    "forward": {
        "name": "Forward",
        "action": "Forward",
        "pos": (0.23, 0.40),  # Upper thumb button
        "line_from": "left",
    },
    "horizontal_scroll": {
        "name": "Horizontal Scroll",
        "action": "Scroll Left/Right",
        "pos": (0.24, 0.47),  # Grey thumb wheel
        "line_from": "left",
    },
    "back": {
        "name": "Back",
        "action": "Back",
        "pos": (0.27, 0.54),  # Lower thumb button
        "line_from": "left",
    },
    "gesture": {
        "name": "Gestures",
        "action": "Virtual desktops",
        "pos": (0.26, 0.36),  # Dot on upper thumb area
        "line_from": "l_up",
        "label_y": 0.34,  # Label Y position (above Forward)
    },
    "thumb": {
        "name": "Show Actions Ring",
        "action": "Radial Menu",
        "pos": (0.28, 0.42),  # Dot on lower thumb area
        "line_from": "l_up",
        "label_y": 0.26,  # Label Y position (above Gestures)
    },
}

# =============================================================================
# MX MASTER 3 / 3S BUTTON DEFINITIONS
# Positions for the 3/4 angle product photo in assets/devices/mx_master_3s.png
# (top-left perspective, same body/button layout on both the 3 and 3S).
# Coordinates are normalized (0-1) relative to the drawing area.
# First-pass calibration from visual inspection, not an official diagram or
# physical hardware - expect to nudge these after seeing the live app.
# =============================================================================
_BASE_MOUSE_BUTTONS_MX3 = {
    "middle": {
        "name": "Middle Button",
        "action": "Middle Click",
        "pos": (0.60, 0.11),  # Top of MagSpeed scroll wheel
        "line_from": "top",
    },
    "shift_wheel": {
        "name": "Shift Wheel Mode",
        "action": "SmartShift",
        "pos": (0.59, 0.37),  # Square button below scroll wheel
        "line_from": "top",
    },
    "forward": {
        "name": "Forward",
        "action": "Forward",
        "pos": (0.26, 0.35),  # Upper thumb button, above the thumb wheel
        "line_from": "left",
    },
    "horizontal_scroll": {
        "name": "Horizontal Scroll",
        "action": "Scroll Left/Right",
        "pos": (0.30, 0.55),  # Ridged thumb wheel
        "line_from": "left",
    },
    "back": {
        "name": "Back",
        "action": "Back",
        "pos": (0.24, 0.42),  # Lower thumb button, just above the wheel
        "line_from": "left",
    },
    "gesture": {
        "name": "Gestures",
        "action": "Virtual desktops",
        "pos": (0.27, 0.62),  # Gesture Button, below the thumb wheel
        "line_from": "l_up",
        "label_y": 0.60,
    },
    "thumb": {
        "name": "Show Actions Ring",
        "action": "Radial Menu",
        "pos": (0.28, 0.66),  # Same physical area as Gestures
        "line_from": "l_up",
        "label_y": 0.70,
    },
}

# Generic mouse button definitions (used by GenericMouseVisualization click handler)
_BASE_GENERIC_BUTTONS = {
    "left_click": {"name": "Left Click", "action": "Left Click"},
    "right_click": {"name": "Right Click", "action": "Right Click"},
    "middle_click": {"name": "Middle / Scroll", "action": "Middle Click"},
    "side_btn": {"name": "Side Button", "action": "Back"},
    "extra_btn": {"name": "Extra Button", "action": "Forward"},
}

GENERIC_BUTTONS = {}

# =============================================================================
# SIDEBAR NAVIGATION ITEMS
# =============================================================================
_BASE_NAV_ITEMS = [
    ("buttons", "BUTTONS", "input-mouse-symbolic"),
    ("scroll", "POINT & SCROLL", "view-list-symbolic"),
    ("haptics", "HAPTIC FEEDBACK", "audio-volume-medium-symbolic"),
    ("devices", "DEVICES", "computer-symbolic"),
    ("easy_switch", "EASY-SWITCH", "network-wireless-symbolic"),
    ("flow", "FLOW", "view-dual-symbolic"),
    ("macros", "MACROS", "applications-development-symbolic"),
    ("gaming", "GAMING", "input-gaming-symbolic"),
    ("settings", "SETTINGS", "emblem-system-symbolic"),
]

# Default actions for each button (used for restore)
_BASE_DEFAULT_BUTTON_ACTIONS = {
    "middle": "Middle Click",
    "shift_wheel": "SmartShift",
    "forward": "Forward",
    "horizontal_scroll": "Scroll Left/Right",
    "back": "Back",
    "gesture": "Virtual Desktops",
    "thumb": "Radial Menu",
}

# Available actions for button assignment
_BASE_BUTTON_ACTIONS = [
    ("middle_click", "Middle Click"),
    ("back", "Back"),
    ("forward", "Forward"),
    ("copy", "Copy"),
    ("paste", "Paste"),
    ("undo", "Undo"),
    ("redo", "Redo"),
    ("screenshot", "Screenshot"),
    ("screenshot_portal_clipboard", "Screenshot to Clipboard"),
    ("screenshot_portal_save", "Save Screenshot"),
    ("screenshot_portal_both", "Screenshot to Clipboard and Save"),
    ("smartshift", "SmartShift"),
    ("scroll_left_right", "Scroll Left/Right"),
    ("volume_up", "Volume Up"),
    ("volume_down", "Volume Down"),
    ("play_pause", "Play/Pause"),
    ("mute", "Mute"),
    ("radial_menu", "Radial Menu"),
    ("virtual_desktops", "Virtual Desktops"),
    ("zoom_in", "Zoom In"),
    ("zoom_out", "Zoom Out"),
    ("show_desktop", "Show Desktop"),
    ("switch_desktop_left", "Switch Desktop Left"),
    ("switch_desktop_right", "Switch Desktop Right"),
    ("task_switcher", "Task Switcher"),
    ("close_window", "Close Window"),
    ("maximize_window", "Maximize Window"),
    ("minimize_window", "Minimize Window"),
    ("lock_screen", "Lock Screen"),
    ("calculator", "Calculator"),
    ("none", "Do Nothing"),
    ("custom", "Custom Action..."),
]

# Radial menu action definitions: (action_id, display_name, icon, type, command, color)
_BASE_RADIAL_ACTIONS = [
    (
        "play_pause",
        "Play/Pause",
        "media-playback-start-symbolic",
        "exec",
        "playerctl play-pause",
        "green",
    ),
    (
        "screenshot",
        "Screenshot",
        "camera-photo-symbolic",
        "exec",
        "flameshot gui",
        "purple",
    ),
    (
        "screenshot_portal_clipboard",
        "Screenshot to Clipboard",
        "camera-photo-symbolic",
        "exec",
        "juhradial-portal-screenshot --output clipboard",
        "blue",
    ),
    (
        "screenshot_portal_save",
        "Save Screenshot",
        "camera-photo-symbolic",
        "exec",
        "juhradial-portal-screenshot --output save",
        "blue",
    ),
    (
        "screenshot_portal_both",
        "Screenshot to Clipboard and Save",
        "camera-photo-symbolic",
        "exec",
        "juhradial-portal-screenshot --output both",
        "blue",
    ),
    (
        "lock",
        "Lock Screen",
        "system-lock-screen-symbolic",
        "exec",
        "loginctl lock-session",
        "red",
    ),
    ("settings", "Settings", "preferences-system-symbolic", "settings", "", "blue"),
    ("files", "Files", "system-file-manager-symbolic", "exec", "dolphin", "orange"),
    ("emoji", "Emoji Picker", "face-smile-symbolic", "exec", "ibus emoji", "yellow"),
    ("new_note", "New Note", "document-new-symbolic", "exec", "kwrite", "yellow"),
    ("ai", "Quick Links", "dialog-information-symbolic", "submenu", "", "teal"),
    ("copy", "Copy", "edit-copy-symbolic", "shortcut", "ctrl+c", "blue"),
    ("paste", "Paste", "edit-paste-symbolic", "shortcut", "ctrl+v", "blue"),
    ("undo", "Undo", "edit-undo-symbolic", "shortcut", "ctrl+z", "blue"),
    ("redo", "Redo", "edit-redo-symbolic", "shortcut", "ctrl+shift+z", "blue"),
    ("cut", "Cut", "edit-cut-symbolic", "shortcut", "ctrl+x", "blue"),
    (
        "select_all",
        "Select All",
        "edit-select-all-symbolic",
        "shortcut",
        "ctrl+a",
        "blue",
    ),
    (
        "close_window",
        "Close Window",
        "window-close-symbolic",
        "shortcut",
        "alt+F4",
        "red",
    ),
    ("minimize", "Minimize", "window-minimize-symbolic", "shortcut", "super+d", "blue"),
    (
        "volume_up",
        "Volume Up",
        "audio-volume-high-symbolic",
        "exec",
        "pactl set-sink-volume @DEFAULT_SINK@ +5%",
        "green",
    ),
    (
        "volume_down",
        "Volume Down",
        "audio-volume-low-symbolic",
        "exec",
        "pactl set-sink-volume @DEFAULT_SINK@ -5%",
        "green",
    ),
    (
        "mute",
        "Mute",
        "audio-volume-muted-symbolic",
        "exec",
        "pactl set-sink-mute @DEFAULT_SINK@ toggle",
        "red",
    ),
    (
        "next_track",
        "Next Track",
        "media-skip-forward-symbolic",
        "exec",
        "playerctl next",
        "green",
    ),
    (
        "prev_track",
        "Previous Track",
        "media-skip-backward-symbolic",
        "exec",
        "playerctl previous",
        "green",
    ),
    ("none", "Do Nothing", "action-unavailable-symbolic", "none", "", "gray"),
]


# =============================================================================
# DESKTOP ENVIRONMENT COMMAND MAPPINGS
# Maps action_id -> command for each supported DE
# =============================================================================
SUPPORTED_DES = [
    ("auto", "Auto-detect"),
    ("kde", "KDE Plasma"),
    ("gnome", "GNOME"),
    ("cosmic", "COSMIC"),
    ("generic", "Generic / Other"),
]

DE_COMMAND_MAP = {
    "kde": {
        "screenshot": ("exec", "spectacle"),
        "files": ("exec", "dolphin"),
        "new_note": ("exec", "kwrite"),
        "emoji": ("emoji", ""),
        "lock": ("exec", "loginctl lock-session"),
    },
    "gnome": {
        "screenshot": ("exec", "gnome-screenshot --interactive"),
        "files": ("exec", "nautilus"),
        "new_note": ("exec", "gnome-text-editor"),
        "emoji": ("exec", "gnome-characters"),
        "lock": ("exec", "loginctl lock-session"),
    },
    "cosmic": {
        "screenshot": ("exec", "cosmic-screenshot"),
        "files": ("exec", "cosmic-files"),
        "new_note": ("exec", "cosmic-edit"),
        "emoji": ("exec", "gnome-characters"),
        "lock": ("exec", "loginctl lock-session"),
    },
    "generic": {
        "screenshot": ("exec", "flameshot gui"),
        "files": ("exec", "xdg-open ~"),
        "new_note": ("exec", "xdg-open"),
        "emoji": ("exec", "ibus emoji"),
        "lock": ("exec", "loginctl lock-session"),
    },
}


def apply_de_defaults_to_slices(slices, de_key):
    """Update slice commands based on the detected desktop environment.

    Modifies slices in-place. Only updates action_ids that have an entry
    in DE_COMMAND_MAP for the given de_key.
    """
    commands = DE_COMMAND_MAP.get(de_key, DE_COMMAND_MAP.get("generic", {}))
    for slice_data in slices:
        action_id = slice_data.get("action_id", "")
        if action_id in commands:
            new_type, new_cmd = commands[action_id]
            slice_data["type"] = new_type
            slice_data["command"] = new_cmd


def detect_desktop_environment():
    """Auto-detect current desktop environment from XDG_CURRENT_DESKTOP."""
    import os
    desktop = os.environ.get("XDG_CURRENT_DESKTOP", "").upper()
    if "COSMIC" in desktop:
        return "cosmic"
    if "KDE" in desktop or "PLASMA" in desktop:
        return "kde"
    if "GNOME" in desktop:
        return "gnome"
    return "generic"


def get_de_key(configured_de):
    """Resolve 'auto' to actual DE, or return configured value."""
    if configured_de == "auto":
        return detect_desktop_environment()
    return configured_de


# =============================================================================
# GENERIC MOUSE MODE - TABS TO HIDE
# =============================================================================
# Sidebar tabs hidden when a non-Logitech (generic) mouse is connected.
# These features require HID++ or Logitech-specific protocols.
GENERIC_HIDDEN_TABS = {"haptics", "easy_switch", "flow"}


def get_nav_items_for_mode(mode):
    """Return NAV_ITEMS filtered by device mode.

    In 'generic' mode, Logitech-only tabs (haptics, easy-switch, flow)
    are removed.  In 'logitech' mode all tabs are returned.
    """
    if mode == "generic":
        return [
            (item_id, label, icon)
            for item_id, label, icon in NAV_ITEMS
            if item_id not in GENERIC_HIDDEN_TABS
        ]
    return list(NAV_ITEMS)


MOUSE_BUTTONS = {}
MOUSE_BUTTONS_MX3 = {}
NAV_ITEMS = []
DEFAULT_BUTTON_ACTIONS = {}
BUTTON_ACTIONS = []
RADIAL_ACTIONS = []
_RADIAL_LABEL_ALIAS_TO_ID = {
    "Play/Pause": "play_pause",
    "New Note": "new_note",
    "Lock": "lock",
    "Settings": "settings",
    "Screenshot": "screenshot",
    "Emoji": "emoji",
    "Files": "files",
    "AI": "ai",
}


def refresh_translations(_=lambda x: x):
    """Refresh translations. Pass _ function from i18n module."""
    base_action_labels = {label for _, label in _BASE_BUTTON_ACTIONS}
    existing_actions = {key: info.get("action") for key, info in MOUSE_BUTTONS.items()}

    MOUSE_BUTTONS.clear()
    for key, info in _BASE_MOUSE_BUTTONS.items():
        action_label = existing_actions.get(key, info["action"])
        if action_label in base_action_labels:
            action_label = _(action_label)
        MOUSE_BUTTONS[key] = {
            **info,
            "name": _(info["name"]),
            "action": action_label,
        }

    existing_actions_mx3 = {key: info.get("action") for key, info in MOUSE_BUTTONS_MX3.items()}
    MOUSE_BUTTONS_MX3.clear()
    for key, info in _BASE_MOUSE_BUTTONS_MX3.items():
        action_label = existing_actions_mx3.get(key, info["action"])
        if action_label in base_action_labels:
            action_label = _(action_label)
        MOUSE_BUTTONS_MX3[key] = {
            **info,
            "name": _(info["name"]),
            "action": action_label,
        }

    existing_generic = {key: info.get("action") for key, info in GENERIC_BUTTONS.items()}
    GENERIC_BUTTONS.clear()
    for key, info in _BASE_GENERIC_BUTTONS.items():
        action_label = existing_generic.get(key, info["action"])
        if action_label in base_action_labels:
            action_label = _(action_label)
        GENERIC_BUTTONS[key] = {
            **info,
            "name": _(info["name"]),
            "action": action_label,
        }

    NAV_ITEMS[:] = [
        (item_id, _(label), icon) for item_id, label, icon in _BASE_NAV_ITEMS
    ]

    DEFAULT_BUTTON_ACTIONS.clear()
    for key, label in _BASE_DEFAULT_BUTTON_ACTIONS.items():
        DEFAULT_BUTTON_ACTIONS[key] = _(label)

    BUTTON_ACTIONS[:] = [
        (action_id, _(label)) for action_id, label in _BASE_BUTTON_ACTIONS
    ]

    RADIAL_ACTIONS[:] = [
        (action_id, _(label), icon, action_type, command, color)
        for action_id, label, icon, action_type, command, color in _BASE_RADIAL_ACTIONS
    ]


def find_radial_action_index(label):
    alias_action_id = _RADIAL_LABEL_ALIAS_TO_ID.get(label)
    if alias_action_id:
        for idx, (action_id, _, _, _, _, _) in enumerate(RADIAL_ACTIONS):
            if action_id == alias_action_id:
                return idx
    for idx, (_, name, _, _, _, _) in enumerate(RADIAL_ACTIONS):
        if name == label:
            return idx
    for idx, (_, name, _, _, _, _) in enumerate(_BASE_RADIAL_ACTIONS):
        if name == label:
            return idx
    return -1


def translate_radial_label(label, action_id=None):
    if action_id:
        for rid, name, _, _, _, _ in RADIAL_ACTIONS:
            if rid == action_id:
                return name

    alias_action_id = _RADIAL_LABEL_ALIAS_TO_ID.get(label)
    if alias_action_id:
        for rid, name, _, _, _, _ in RADIAL_ACTIONS:
            if rid == alias_action_id:
                return name

    for idx, (_, base_name, _, _, _, _) in enumerate(_BASE_RADIAL_ACTIONS):
        if base_name == label:
            return RADIAL_ACTIONS[idx][1]

    for _, name, _, _, _, _ in RADIAL_ACTIONS:
        if name == label:
            return name

    return label


# Initialize translations - use sys.modules to break circular import with i18n
import sys as _sys
_i18n = _sys.modules.get('i18n')
if _i18n and hasattr(_i18n, '_'):
    refresh_translations(_i18n._)
else:
    refresh_translations(lambda x: x)
