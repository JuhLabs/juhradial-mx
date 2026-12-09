#!/usr/bin/env python3
"""Button callouts on the MX Master 4 thumb-side picture point at the right
buttons (issue #222: Back and Forward pointed at each other's button).

In settings-qt/assets/devices/mx4_side.png the front of the mouse is at the
lower left and the palm rest at the upper right. The three thumb buttons sit
in a row along the thumb rest: Gesture in front, then Forward, then Back
nearest the palm. So from Gesture to Back the pins go right and up.

Run: python3 -m pytest tests/test_button_callouts.py -q
"""

import re
from pathlib import Path

PAGE = Path(__file__).resolve().parents[1] / "settings-qt" / "qml" / "pages" / "ButtonsPage.qml"


def _side_buttons():
    block = re.search(r"readonly property var sideBtns: \[(.*?)\n    \]", PAGE.read_text(encoding="utf-8"), re.S).group(1)
    buttons = {}
    for entry in re.findall(r"\{(.*?)\}", block, re.S):
        slot = re.search(r'slot: "(\w+)"', entry).group(1)
        buttons[slot] = {k: float(v) for k, v in re.findall(r"\b(nx|ny|cx|cy): (-?[\d.]+)", entry)}
        buttons[slot]["def"] = re.search(r'def: "(\w+)"', entry).group(1)
    return buttons


def test_thumb_buttons_are_pinned_front_to_back():
    b = _side_buttons()
    assert b["gesture"]["nx"] < b["forward"]["nx"] < b["back"]["nx"], "Gesture, Forward, Back from front to palm"
    assert b["gesture"]["ny"] > b["forward"]["ny"] > b["back"]["ny"], "the row rises towards the palm"


def test_back_and_forward_labels_do_not_cross():
    # Both labels sit in the right column; the one for the upper button is the upper label.
    b = _side_buttons()
    assert b["back"]["cx"] == b["forward"]["cx"]
    assert b["back"]["cy"] < b["forward"]["cy"]


def test_each_slot_keeps_its_own_default_action():
    b = _side_buttons()
    assert b["back"]["def"] == "back" and b["forward"]["def"] == "forward"
