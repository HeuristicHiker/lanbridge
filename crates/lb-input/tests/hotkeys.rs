//! Presses the real switch and panic hotkeys with synthetic key events, so it
//! only runs when asked for:
//!
//! ```text
//! cargo test -p lb-input --test hotkeys -- --ignored --test-threads 1
//! ```
//!
//! Do not run it while a LanBridge that is acting as controller is open: it
//! would see the same key presses.

#![cfg(target_os = "windows")]

use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use lb_input::{Capture, CaptureEvent, Edge};

#[link(name = "user32")]
extern "system" {
    fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
}

const UP: u32 = 2;
const CTRL: (u8, u8) = (0x11, 0x1D);
const ALT: (u8, u8) = (0x12, 0x38);
const SHIFT: (u8, u8) = (0x10, 0x2A);
const ESC: (u8, u8) = (0x1B, 0x01);
const SPACE: (u8, u8) = (0x20, 0x39);

fn key(which: (u8, u8), flags: u32) {
    // SAFETY: plain values only.
    unsafe { keybd_event(which.0, which.1, flags, 0) };
}

/// Ctrl+Alt+Shift+`which`, pressed and released the way a hand does it.
fn chord(which: (u8, u8)) {
    for modifier in [CTRL, ALT, SHIFT] {
        key(modifier, 0);
    }
    sleep(Duration::from_millis(60));
    key(which, 0);
    sleep(Duration::from_millis(60));
    key(which, UP);
    for modifier in [SHIFT, ALT, CTRL] {
        key(modifier, UP);
    }
}

/// Waits for `wanted`, ignoring forwarded input. Returns how long it took.
fn wait_for(events: &mpsc::Receiver<CaptureEvent>, wanted: CaptureEvent, within: Duration) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < within {
        match events.recv_timeout(within.saturating_sub(start.elapsed())) {
            Ok(event) if event == wanted => return Some(start.elapsed()),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    None
}

#[test]
#[ignore = "presses the real hotkeys"]
fn the_switch_hotkey_works_straight_after_the_panic_hotkey() {
    lb_input::init();
    let (seen, events) = mpsc::channel();
    let capture = Capture::start(move |event| {
        let _ = seen.send(event);
    })
    .expect("the input thread starts");
    capture.watch(Some(Edge::Top));
    sleep(Duration::from_millis(200));

    // While idle, the switch hotkey is reported. Its owner then starts
    // capturing at once, while the keys are still held, as the app does.
    let pressing = std::thread::spawn(|| chord(SPACE));
    let idle_switch = wait_for(&events, CaptureEvent::SwitchHotkey, Duration::from_secs(2));
    capture.grab();
    pressing.join().unwrap();

    // Capturing, the panic hotkey lets go.
    sleep(Duration::from_millis(300));
    chord(ESC);
    let panic = wait_for(&events, CaptureEvent::PanicHotkey, Duration::from_secs(2));

    // And half a second later the switch hotkey is reported again.
    sleep(Duration::from_millis(500));
    chord(SPACE);
    let switch_after_panic = wait_for(&events, CaptureEvent::SwitchHotkey, Duration::from_secs(4));

    capture.release(None);
    drop(capture);
    eprintln!("idle switch: {idle_switch:?}, panic: {panic:?}, switch after panic: {switch_after_panic:?}");
    assert!(idle_switch.is_some(), "the switch hotkey while idle");
    assert!(panic.is_some(), "the panic hotkey while capturing");
    assert!(switch_after_panic.is_some_and(|took| took < Duration::from_millis(500)), "the switch hotkey after a panic: {switch_after_panic:?}");
}
