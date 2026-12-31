//! Mouse and keyboard move together (opt-in, `keyboard.mx_keys.move_together`).
//!
//! Logitech Options+ moves an MX Keys along with the mouse on Windows and
//! macOS only. Here: when the mouse leaves for another computer (its own
//! Easy-Switch button, or the ring and Settings through SetHost), the
//! keyboard is sent to the slot that holds the same computer, matched by the
//! host NAME in both devices' HOSTS_INFO tables (slot numbers differ between
//! devices). A device cannot be read once it has left, so both tables are
//! cached while they are here. A keyboard that is asleep gets the switch on
//! its next link-up (within PENDING_TTL). The other way round, the keyboard's
//! own Easy-Switch key (its CHANGE_HOST event, sent to the computer it
//! leaves) takes the mouse along.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::hidpp::device::HostSlot;

/// How long a keyboard switch waits for the keyboard to wake.
pub const PENDING_TTL: Duration = Duration::from_secs(300);
/// After the keyboard took the mouse along, the mouse's own CHANGE_HOST
/// event must not send the keyboard anywhere (it has left already).
const FOLLOW_ECHO: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Cache {
    mouse: Vec<HostSlot>,
    mouse_current: Option<u8>,
    keyboard: Vec<HostSlot>,
    pending: Option<(u8, Instant)>,
    keyboard_led: Option<Instant>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    mouse: Vec::new(),
    mouse_current: None,
    keyboard: Vec::new(),
    pending: None,
    keyboard_led: None,
});

fn keyboard_led_recently(c: &Cache) -> bool {
    c.keyboard_led.is_some_and(|t| t.elapsed() < FOLLOW_ECHO)
}

pub fn remember_mouse(slots: Vec<HostSlot>, current: Option<u8>) {
    if let Ok(mut c) = CACHE.lock() {
        if !slots.is_empty() {
            c.mouse = slots;
        }
        if current.is_some() {
            c.mouse_current = current;
        }
    }
}

pub fn remember_keyboard(slots: Vec<HostSlot>) {
    if let Ok(mut c) = CACHE.lock() {
        if !slots.is_empty() {
            c.keyboard = slots;
        }
    }
}

/// The keyboard slot that holds the computer in mouse slot `to`: the paired
/// keyboard slot with the same (non-empty) host name.
pub fn keyboard_slot_for(mouse: &[HostSlot], keyboard: &[HostSlot], to: u8) -> Option<u8> {
    let name = mouse.get(usize::from(to)).filter(|s| s.paired()).map(|s| s.name.trim())?;
    if name.is_empty() {
        return None;
    }
    keyboard
        .iter()
        .position(|k| k.paired() && k.name.trim().eq_ignore_ascii_case(name))
        .and_then(|i| u8::try_from(i).ok())
}

/// A CHANGE_HOST event from the mouse, `[old, new]`. Trusted only when
/// `old` is this computer's slot (so a one-byte event can never send the
/// keyboard somewhere random). Returns the MOUSE slot the keyboard should
/// follow to; [`follow_mouse`] turns it into the keyboard's slot.
pub fn mouse_left(old: u8, new: u8) -> Option<u8> {
    let c = CACHE.lock().ok()?;
    if c.mouse_current != Some(old) || new == old || keyboard_led_recently(&c) {
        return None;
    }
    Some(new)
}

/// SetHost moved the mouse to `to` (the ring, Settings). Returns the MOUSE
/// slot the keyboard should follow to, as [`mouse_left`].
pub fn mouse_sent(to: u8) -> Option<u8> {
    let c = CACHE.lock().ok()?;
    if c.mouse_current == Some(to) || keyboard_led_recently(&c) {
        return None;
    }
    Some(to)
}

/// Why the keyboard cannot follow the mouse to a computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFollow {
    /// The mouse's slots were never read while it was here.
    MouseSlotsUnknown,
    /// The keyboard's slots are not cached and it could not be read now.
    KeyboardSlotsUnknown,
    /// No paired keyboard slot holds a computer of that name.
    NoMatchingSlot,
}

/// The keyboard slot for mouse slot `to`, from cached slot tables. The
/// keyboard's table is read with `read_keyboard` when none is cached: a
/// keyboard on a direct link (Bluetooth, cable) has no receiver whose link
/// watcher would have cached it, but it is here while the mouse leaves.
pub fn resolve_keyboard_slot(
    mouse: &[HostSlot],
    keyboard: &[HostSlot],
    to: u8,
    read_keyboard: impl FnOnce() -> Vec<HostSlot>,
) -> Result<(u8, Option<Vec<HostSlot>>), NoFollow> {
    if mouse.is_empty() {
        return Err(NoFollow::MouseSlotsUnknown);
    }
    let fresh = keyboard.is_empty().then(read_keyboard);
    let keyboard = fresh.as_deref().unwrap_or(keyboard);
    if keyboard.is_empty() {
        return Err(NoFollow::KeyboardSlotsUnknown);
    }
    let slot = keyboard_slot_for(mouse, keyboard, to).ok_or(NoFollow::NoMatchingSlot)?;
    Ok((slot, fresh))
}

/// The mouse left for mouse slot `to`: send the keyboard to the slot that
/// holds the same computer. Runs off the caller's thread (it may read the
/// keyboard), and says in the log why when the keyboard stays.
pub fn follow_mouse(to: u8) {
    std::thread::spawn(move || {
        let (mouse, keyboard) = match CACHE.lock() {
            Ok(c) => (c.mouse.clone(), c.keyboard.clone()),
            Err(_) => return,
        };
        let read = || crate::keyboard::manager().lock().map(|mut m| m.hosts_table()).unwrap_or_default();
        match resolve_keyboard_slot(&mouse, &keyboard, to, read) {
            Ok((slot, fresh)) => {
                if let Some(slots) = fresh {
                    remember_keyboard(slots);
                }
                switch_keyboard(slot);
            }
            Err(why) => tracing::info!(mouse_slot = to, ?why, "Keyboard does not follow the mouse"),
        }
    });
}

/// The mouse slot to follow a keyboard that switched from keyboard slot
/// `old` to `new`: only when `old` is this computer (the keyboard slot named
/// like the mouse's current one) and the mouse is here, never to where it is.
pub fn follow_slot(mouse: &[HostSlot], mouse_current: Option<u8>, keyboard: &[HostSlot], old: u8, new: u8) -> Option<u8> {
    let here = mouse_current?;
    if new == old || keyboard_slot_for(mouse, keyboard, here) != Some(old) {
        return None;
    }
    keyboard_slot_for(keyboard, mouse, new).filter(|&to| to != here)
}

/// The keyboard's own Easy-Switch key sent it from slot `old` to `new`.
/// Returns the mouse slot to send the mouse to, if it should follow. A
/// keyboard switch still waiting for the keyboard is void either way.
pub fn keyboard_left(old: u8, new: u8) -> Option<u8> {
    let mut c = CACHE.lock().ok()?;
    c.pending = None;
    let to = follow_slot(&c.mouse, c.mouse_current, &c.keyboard, old, new)?;
    c.keyboard_led = Some(Instant::now());
    Some(to)
}

/// Send the mouse to `slot` (the keyboard left for that computer).
pub fn move_mouse(slot: u8) {
    let Some(manager) = crate::actions::device_manager() else { return };
    std::thread::spawn(move || {
        let result = manager.lock().map_err(|_| "mouse lock".to_string()).and_then(|mut m| m.set_current_host(slot));
        match result {
            Ok(()) => {
                tracing::info!(slot, "Mouse followed the keyboard");
                crate::link_state::report(crate::link_state::LinkState::Away, None);
            }
            Err(e) => tracing::info!(slot, error = %e, "Mouse could not follow the keyboard"),
        }
    });
}

pub fn set_pending(slot: u8) {
    if let Ok(mut c) = CACHE.lock() {
        c.pending = Some((slot, Instant::now()));
    }
}

/// A switch still waiting for the keyboard (taken once).
pub fn take_pending() -> Option<u8> {
    let mut c = CACHE.lock().ok()?;
    c.pending.take().filter(|(_, at)| at.elapsed() < PENDING_TTL).map(|(s, _)| s)
}

/// Send the keyboard to `slot`; if it is asleep, keep it for its link-up.
pub fn move_keyboard(slot: u8) {
    std::thread::spawn(move || switch_keyboard(slot));
}

fn switch_keyboard(slot: u8) {
    let result = crate::keyboard::manager()
        .lock()
        .map_err(|_| "keyboard lock".to_string())
        .and_then(|mut m| m.set_current_host(slot));
    match result {
        Ok(()) => tracing::info!(slot, "Keyboard followed the mouse"),
        Err(e) => {
            tracing::info!(slot, error = %e, "Keyboard not reachable; switching when it wakes");
            set_pending(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(status: u8, name: &str) -> HostSlot {
        HostSlot { status, bus: 1, name: name.into() }
    }

    #[test]
    fn slots_match_by_computer_name_not_number() {
        let mouse = [slot(1, "linux-box"), slot(1, "MacBook Pro"), slot(0, "")];
        let keyboard = [slot(1, "macbook pro"), slot(1, "linux-box"), slot(1, "iPad")];
        assert_eq!(keyboard_slot_for(&mouse, &keyboard, 1), Some(0));
        assert_eq!(keyboard_slot_for(&mouse, &keyboard, 0), Some(1));
        assert_eq!(keyboard_slot_for(&mouse, &keyboard, 2), None); // empty slot
        let unpaired = [slot(0, "MacBook Pro")];
        assert_eq!(keyboard_slot_for(&mouse, &unpaired, 1), None);
    }

    #[test]
    fn keyboard_slots_are_read_on_demand_when_none_are_cached() {
        let mouse = [slot(1, "linux-box"), slot(1, "MacBook Pro"), slot(0, "")];
        let keyboard = vec![slot(1, "MacBook Pro"), slot(1, "linux-box")];
        // Cached: the keyboard is not read again.
        let cached = resolve_keyboard_slot(&mouse, &keyboard, 1, || panic!("read with a cache"));
        assert_eq!(cached, Ok((0, None)));
        // Nothing cached (a Bluetooth keyboard has no receiver watcher): read it.
        let read = resolve_keyboard_slot(&mouse, &[], 1, || keyboard.clone());
        assert_eq!(read, Ok((0, Some(keyboard.clone()))));
        // Unreadable keyboard, unknown mouse, or no computer of that name.
        assert_eq!(resolve_keyboard_slot(&mouse, &[], 1, Vec::new), Err(NoFollow::KeyboardSlotsUnknown));
        assert_eq!(resolve_keyboard_slot(&[], &keyboard, 1, Vec::new), Err(NoFollow::MouseSlotsUnknown));
        assert_eq!(resolve_keyboard_slot(&mouse, &keyboard, 2, Vec::new), Err(NoFollow::NoMatchingSlot));
    }

    #[test]
    fn the_mouse_follows_the_keyboard_only_from_this_computer() {
        // Mouse: 0 linux-box (here), 1 MacBook Pro. Keyboard: 0 MacBook Pro, 1 linux-box.
        let mouse = [slot(1, "linux-box"), slot(1, "MacBook Pro"), slot(0, "")];
        let keyboard = [slot(1, "macbook pro"), slot(1, "linux-box"), slot(1, "iPad")];
        // Keyboard key 1 (MacBook) pressed here (keyboard slot 1 -> 0): mouse to 1.
        assert_eq!(follow_slot(&mouse, Some(0), &keyboard, 1, 0), Some(1));
        // An event claiming another computer as "old" is ignored.
        assert_eq!(follow_slot(&mouse, Some(0), &keyboard, 0, 1), None);
        // No mouse slot holds the iPad; the mouse is not here; no switch.
        assert_eq!(follow_slot(&mouse, Some(0), &keyboard, 1, 2), None);
        assert_eq!(follow_slot(&mouse, None, &keyboard, 1, 0), None);
        assert_eq!(follow_slot(&mouse, Some(0), &keyboard, 1, 1), None);
    }
}
