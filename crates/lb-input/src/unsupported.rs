//! Placeholder for operating systems lanbridge does not run on, so the
//! workspace still builds and its tests still run there.

use lb_proto::Edge;

use crate::{Backend, CaptureEvent, Rect};

pub fn init() {}

/// Only Windows stops drawing the pointer for want of a mouse.
pub fn pointer_not_drawn() -> bool {
    false
}

pub struct Capture;

impl Capture {
    pub fn start(_sink: impl Fn(CaptureEvent) + Send + 'static) -> Result<Capture, String> {
        Err("keyboard and mouse sharing is not available on this operating system".into())
    }

    pub fn watch(&self, _edge: Option<Edge>) {}

    pub fn grab(&self) {}

    pub fn release(&self, _at: Option<u16>) {}

    pub fn is_broken(&self) -> bool {
        false
    }

    pub fn heartbeat(&self) {}
}

pub struct Injection;

impl Injection {
    pub fn new() -> Self {
        Injection
    }
}

impl Backend for Injection {
    fn bounds(&self) -> Rect {
        Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 }
    }

    fn scale(&self) -> f64 {
        1.0
    }

    fn pointer_to(&mut self, _x: f64, _y: f64, _dx: f64, _dy: f64) {}

    fn button(&mut self, _button: u8, _down: bool, _x: f64, _y: f64) {}

    fn scroll(&mut self, _dx: i16, _dy: i16) {}

    fn key(&mut self, _usage: u16, _down: bool) {}
}

pub fn emergency_release() {}

pub mod clipboard {
    pub fn change_count() -> u64 {
        0
    }

    pub fn read_text() -> Option<String> {
        None
    }

    pub fn write_text(_text: &str) -> bool {
        false
    }

    pub fn read_image(_max: usize) -> Option<Vec<u8>> {
        None
    }

    pub fn write_image(_png: &[u8]) -> bool {
        false
    }
}
