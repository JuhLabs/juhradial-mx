"""Ensure overlay/ is importable when Flow modules load as a package or script.

Flow files use ``from config_paths import ...``. That module lives next to the
overlay entry points, not on ``sys.path`` when only the project root is listed.
SPDX-License-Identifier: GPL-3.0
"""
import sys
from pathlib import Path

_OVERLAY = Path(__file__).resolve().parents[1]
if str(_OVERLAY) not in sys.path:
    sys.path.insert(0, str(_OVERLAY))

from config_paths import CONFIG_DIR, CONFIG_FILE, DATA_DIR  # noqa: E402

__all__ = ["CONFIG_DIR", "CONFIG_FILE", "DATA_DIR"]
