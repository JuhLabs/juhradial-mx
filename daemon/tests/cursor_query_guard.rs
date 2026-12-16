//! The input handlers (`src/hidraw.rs`, `src/evdev.rs`) run on the tokio
//! runtime that also forwards the grabbed mouse. `cursor::get_cursor_position`
//! starts helper programs and talks to the X server; called there directly it
//! holds a runtime worker, and the pointer stops for as long as it runs
//! (issue #210). They use `cursor::get_cursor_position_off_runtime`.
//!
//! `src/main.rs` may call the blocking form: its keypad loop has a thread and
//! a runtime of its own.

#[test]
fn input_handlers_do_not_run_the_cursor_query_on_a_runtime_worker() {
    for (file, source) in [
        ("src/hidraw.rs", include_str!("../src/hidraw.rs")),
        ("src/evdev.rs", include_str!("../src/evdev.rs")),
    ] {
        assert!(
            !source.contains("cursor::get_cursor_position()"),
            "{file} calls the blocking cursor query on the runtime; use get_cursor_position_off_runtime"
        );
    }
}
