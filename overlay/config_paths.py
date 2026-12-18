"""XDG paths shared by overlay, legacy settings and Flow.

Default locations retain existing installations. Invalid relative or empty
XDG values are ignored, as required by the Base Directory specification.
SPDX-License-Identifier: GPL-3.0
"""
import os
from pathlib import Path


def xdg_home(variable, default):
    value = os.environ.get(variable, "")
    return Path(value) if value and Path(value).is_absolute() else Path.home() / default


CONFIG_DIR = xdg_home("XDG_CONFIG_HOME", ".config") / "juhradial"
CONFIG_FILE = CONFIG_DIR / "config.json"
PROFILES_FILE = CONFIG_DIR / "profiles.json"
DATA_DIR = xdg_home("XDG_DATA_HOME", ".local/share") / "juhradialmx"
