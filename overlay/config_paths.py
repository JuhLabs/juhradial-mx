"""Configuration paths shared by the live overlay components.

Respect XDG_CONFIG_HOME, including Flatpak's per-application directory.
Native installations retain the standard ~/.config fallback.
"""
import os
from pathlib import Path

CONFIG_DIR = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "juhradial"
CONFIG_FILE = CONFIG_DIR / "config.json"
PROFILES_FILE = CONFIG_DIR / "profiles.json"

DATA_DIR = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share") / "juhradialmx"
