"""The Flatpak updates from its repository, so the GitHub release check must
not be on by default there (a saved choice still wins)."""
from pathlib import Path

SOURCE = (Path(__file__).resolve().parents[1] / "settings-qt" / "bridge" / "backend.py").read_text(encoding="utf-8")


def test_default_config_turns_the_update_check_off_in_the_flatpak():
    assert '"check_updates": not bool(os.environ.get("FLATPAK_ID"))' in SOURCE


def test_runtime_fallback_follows_the_same_rule():
    assert 'self.get("app.check_updates", not os.environ.get("FLATPAK_ID"))' in SOURCE
