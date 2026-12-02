//! Captures the real keyboard and mouse for about half a second and pushes
//! the pointer against the right edge of the desktop, so it only runs when
//! asked for:
//!
//! ```text
//! cargo test -p lb-input --test pointer -- --ignored --test-threads 1
//! ```
//!
//! Checks that the pointer is hidden while input is captured and comes back
//! afterwards. Windows only: it is the one system where the test can ask
//! what the pointer currently looks like. Do not run it while a LanBridge
//! with a machine on its right is open, or that one will cross over too.

#![cfg(target_os = "windows")]

use std::sync::mpsc;
use std::thread::sleep;
use std::time::Duration;

use lb_input::{Capture, CaptureEvent, Edge};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct CursorInfo {
    size: u32,
    flags: u32,
    cursor: isize,
    x: i32,
    y: i32,
}

#[link(name = "user32")]
extern "system" {
    fn GetCursorInfo(info: *mut CursorInfo) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn mouse_event(flags: u32, dx: i32, dy: i32, data: u32, extra: usize);
}

/// The pointer image on screen right now, or 0 if there is none.
fn pointer_image() -> isize {
    let mut info = CursorInfo { size: std::mem::size_of::<CursorInfo>() as u32, flags: 0, cursor: 0, x: 0, y: 0 };
    // SAFETY: the structure is valid for writes and carries its own size.
    assert_ne!(unsafe { GetCursorInfo(&mut info) }, 0, "GetCursorInfo failed");
    info.cursor
}

#[test]
#[ignore = "captures the keyboard and mouse for a moment"]
fn the_pointer_is_hidden_only_while_input_is_captured() {
    lb_input::init();
    let capture = Capture::start(|_| {}).expect("the input thread starts");
    capture.watch(Some(Edge::Right));
    sleep(Duration::from_millis(150));
    let before = pointer_image();
    if before == 0 {
        eprintln!("the pointer is already hidden (a full-screen app?); skipping");
        return;
    }

    capture.grab();
    sleep(Duration::from_millis(400));
    let during = pointer_image();

    capture.release(None);
    sleep(Duration::from_millis(400));
    let after = pointer_image();
    drop(capture);

    assert_eq!(during, 0, "the pointer must be hidden while capturing");
    assert_ne!(after, 0, "the pointer must come back when capturing ends");
}

/// The same, when capturing starts the way it usually does: inside the mouse
/// hook, as the pointer is pushed across the watched edge.
#[test]
#[ignore = "captures the keyboard and mouse for a moment and moves the pointer"]
fn the_pointer_is_hidden_after_crossing_an_edge() {
    const MOVE: u32 = 0x0001;

    lb_input::init();
    let (crossed, crossings) = mpsc::channel();
    let capture = Capture::start(move |event| {
        if matches!(event, CaptureEvent::Crossed { .. }) {
            let _ = crossed.send(());
        }
    })
    .expect("the input thread starts");
    capture.watch(Some(Edge::Right));
    sleep(Duration::from_millis(150));
    if pointer_image() == 0 {
        eprintln!("the pointer is already hidden (a full-screen app?); skipping");
        return;
    }

    let mut start = Point::default();
    // SAFETY: the point is valid for writes.
    unsafe { GetCursorPos(&mut start) };

    // Stand in for a hand pushing the mouse to the right. These events carry
    // no LanBridge marker, so the hook treats them as the user's.
    let mut did_cross = false;
    for _ in 0..200 {
        // SAFETY: plain values only.
        unsafe { mouse_event(MOVE, 200, 0, 0, 0) };
        if crossings.recv_timeout(Duration::from_millis(30)).is_ok() {
            did_cross = true;
            break;
        }
    }
    sleep(Duration::from_millis(400));
    let during = pointer_image();
    let mut parked = Point::default();
    // SAFETY: the point is valid for writes.
    unsafe { GetCursorPos(&mut parked) };

    capture.release(None);
    sleep(Duration::from_millis(200));
    // SAFETY: plain values only.
    unsafe { SetCursorPos(start.x, start.y) };
    sleep(Duration::from_millis(300));
    let after = pointer_image();
    drop(capture);

    assert!(did_cross, "pushing right must cross the edge");
    assert_eq!(during, 0, "the pointer must be hidden while capturing (parked at {},{})", parked.x, parked.y);
    assert_ne!(after, 0, "the pointer must come back when capturing ends");
}

/// Whoever owns the capture must keep saying it is alive. If it stops, the
/// hooks give the keyboard and mouse back by themselves.
#[test]
#[ignore = "captures the keyboard and mouse for about three seconds"]
fn capturing_ends_by_itself_when_its_owner_goes_quiet() {
    const MOVE: u32 = 0x0001;

    lb_input::init();
    let (seen, events) = mpsc::channel();
    let capture = Capture::start(move |event| {
        let _ = seen.send(event);
    })
    .expect("the input thread starts");
    capture.watch(Some(Edge::Top));
    let mut start = Point::default();
    // SAFETY: the point is valid for writes; the rest are plain values.
    unsafe {
        GetCursorPos(&mut start);
        SetCursorPos(400, 400);
    }
    sleep(Duration::from_millis(150));
    capture.grab();

    // Kept alive, it keeps capturing well past the limit.
    for _ in 0..12 {
        sleep(Duration::from_millis(200));
        capture.heartbeat();
    }
    let mut held = Point::default();
    // SAFETY: the point is valid for writes; the rest are plain values.
    unsafe {
        mouse_event(MOVE, 40, 0, 0, 0);
        sleep(Duration::from_millis(200));
        GetCursorPos(&mut held);
    }
    let gave_up_early = events.try_iter().any(|event| event == CaptureEvent::GaveUp);
    // Still capturing: the motion was swallowed, so the pointer stayed put.
    let still_capturing = held.x == 400;

    // Left without a heartbeat, the next thing the hooks see ends it.
    sleep(Duration::from_millis(2300));
    let mut before = Point::default();
    let mut after = Point::default();
    // SAFETY: the points are valid for writes; the rest are plain values.
    unsafe {
        GetCursorPos(&mut before);
        mouse_event(MOVE, 40, 0, 0, 0);
    }
    sleep(Duration::from_millis(300));
    // SAFETY: as above.
    unsafe { GetCursorPos(&mut after) };
    let gave_up = events.try_iter().any(|event| event == CaptureEvent::GaveUp);
    let shown_again = pointer_image() != 0;
    drop(capture);
    // SAFETY: plain values only.
    unsafe { SetCursorPos(start.x, start.y) };
    eprintln!("gave up early: {gave_up_early}, gave up: {gave_up}, pointer {} -> {}", before.x, after.x);

    assert!(!gave_up_early, "a capture that is kept alive is not abandoned");
    assert!(still_capturing, "and is still capturing: the pointer went to {}", held.x);
    assert!(gave_up, "a silent owner makes the hooks let go");
    assert!(shown_again, "the pointer is shown again");
    assert!(after.x > before.x, "and the mouse moves the pointer again: {} -> {}", before.x, after.x);
}
