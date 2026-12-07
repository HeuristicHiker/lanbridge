//! lanbridge input layer: reading the keyboard and mouse on the controlling
//! machine, replaying them on the controlled one, and the text clipboard.
//!
//! There are no dependencies. The operating system calls are declared by
//! hand in [`windows`](self) and `macos` modules, and everything that does
//! not have to touch the OS (key tables, hotkey detection, pointer
//! arithmetic) is plain code here that the tests run on any machine.
//!
//! * [`Capture`] watches for the pointer crossing a screen edge and, while
//!   capturing, swallows local input and hands it over as [`InputEvent`]s.
//!   Nothing is hooked until [`Capture::watch`] is called, and everything is
//!   unhooked when it is dropped or the process ends.
//! * [`Injector`] replays [`InputEvent`]s on this machine and notices when
//!   the pointer is pushed back across the edge it came in through.
//! * [`clipboard`] reads and writes text.

pub mod keys;
pub mod permissions;

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[path = "unsupported.rs"]
mod platform;

use std::collections::BTreeSet;

pub use lb_proto::Edge;
pub use platform::{clipboard, emergency_release, init, pointer_not_drawn, Capture};

/// One piece of keyboard or mouse input, in the units the wire uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// Relative motion in points (1/96 inch at 100% scaling).
    MouseMove { dx: i16, dy: i16 },
    /// `button` is one of `lb_proto::button`.
    MouseButton { button: u8, down: bool },
    /// 1/120ths of a wheel notch; positive is up and right.
    Scroll { dx: i16, dy: i16 },
    /// A physical key by USB HID usage code.
    Key { usage: u16, down: bool },
}

/// What [`Capture`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureEvent {
    /// The pointer was pushed across the watched edge and capturing has
    /// begun. `pos` is how far along the edge, as a fraction of 65535.
    Crossed { pos: u16 },
    /// Input swallowed while capturing.
    Input(InputEvent),
    /// The switch hotkey was pressed. Capture state is unchanged; the
    /// receiver decides whether to [`Capture::grab`] or [`Capture::release`].
    SwitchHotkey,
    /// The panic hotkey was pressed. Capturing has already stopped.
    PanicHotkey,
    /// Capturing stopped by itself, because whoever owns the [`Capture`]
    /// stopped calling [`Capture::heartbeat`]. Input is local again.
    GaveUp,
}

/// Milliseconds since this process first asked.
pub(crate) fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// How long capturing may go on without a heartbeat from its owner.
const HEARTBEAT_WITHIN_MS: u64 = 2000;

/// A dead man's handle for capturing. The keyboard and mouse hooks run on
/// their own thread and would go on swallowing input even if the rest of
/// the app had stopped. So the app must keep saying it is alive; when it
/// stops, the hooks let go by themselves.
#[derive(Clone)]
pub(crate) struct Pulse(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl Pulse {
    pub fn new() -> Self {
        Pulse(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(now_ms())))
    }

    pub fn beat(&self) {
        self.0.store(now_ms(), std::sync::atomic::Ordering::SeqCst);
    }

    pub fn stopped(&self) -> bool {
        now_ms().saturating_sub(self.0.load(std::sync::atomic::Ordering::SeqCst)) > HEARTBEAT_WITHIN_MS
    }
}

/// A rectangle in the operating system's screen units: `right` and `bottom`
/// are one past the last unit inside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Rect {
    /// How far along `edge` the point is, as a fraction of 65535.
    pub fn fraction_along(&self, edge: Edge, x: f64, y: f64) -> u16 {
        let (value, start, end) = match edge {
            Edge::Left | Edge::Right => (y, self.top, self.bottom),
            Edge::Top | Edge::Bottom => (x, self.left, self.right),
        };
        let span = (end - start - 1.0).max(1.0);
        (((value - start) / span).clamp(0.0, 1.0) * 65535.0).round() as u16
    }

    /// The point `inset` units inside `edge`, `pos` (a fraction of 65535)
    /// of the way along it.
    pub fn point_on(&self, edge: Edge, pos: u16, inset: f64) -> (f64, f64) {
        let t = pos as f64 / 65535.0;
        let along_x = self.left + t * (self.right - self.left - 1.0);
        let along_y = self.top + t * (self.bottom - self.top - 1.0);
        match edge {
            Edge::Left => (self.left + inset, along_y),
            Edge::Right => (self.right - 1.0 - inset, along_y),
            Edge::Top => (along_x, self.top + inset),
            Edge::Bottom => (along_x, self.bottom - 1.0 - inset),
        }
    }

    /// True if the point lies beyond `edge`.
    pub fn is_past(&self, edge: Edge, x: f64, y: f64) -> bool {
        match edge {
            Edge::Left => x < self.left,
            Edge::Right => x >= self.right,
            Edge::Top => y < self.top,
            Edge::Bottom => y >= self.bottom,
        }
    }
}

/// What the keyboard hook should do with a key it has just seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyAction {
    /// Leave it for the local machine.
    Pass,
    /// Swallow it locally and send it to the other machine.
    Forward,
    /// Swallow it and do nothing else.
    Swallow,
    /// Swallow it; it completed the switch hotkey.
    Switch,
    /// Swallow it; it completed the panic hotkey.
    Panic,
}

const SPACE: u16 = 0x2C;
const ESCAPE: u16 = 0x29;
/// Bits of the modifier byte: usage `0xE0 + bit`.
const CTRL: u8 = 0b0001_0001;
const SHIFT: u8 = 0b0010_0010;
const ALT: u8 = 0b0100_0100;

/// Decides the fate of each key event: hotkeys, what goes to the other
/// machine, and what stays local.
///
/// The hotkeys are Ctrl+Alt+Shift+Space (switch) and Ctrl+Alt+Shift+Esc
/// (panic); on a Mac keyboard Alt is Option.
///
/// A key release is forwarded only if its press was. That keeps both
/// machines consistent when capturing starts or stops while keys are held:
/// the modifiers of the hotkey itself are released wherever they were
/// pressed, so neither side is left with a stuck key.
#[derive(Debug, Default)]
pub(crate) struct KeyFilter {
    /// Which of the eight modifier keys are physically held.
    mods: u8,
    /// Keys the other machine currently believes are down.
    sent_down: BTreeSet<u16>,
    /// The hotkey key that has fired and not yet been released, so that key
    /// repeat does not fire it again. Only that key is held back: the other
    /// hotkey still works, so nothing left over here can ever stand in the
    /// way of the panic hotkey.
    latched: Option<u16>,
}

impl KeyFilter {
    /// Starts tracking with the given modifiers already held, as when the
    /// keyboard hook is installed mid-keystroke.
    pub fn begin(&mut self, ctrl: bool, alt: bool, shift: bool, hotkey_key_down: bool) {
        self.mods = if ctrl { CTRL & 0x0f } else { 0 } | if alt { ALT & 0x0f } else { 0 } | if shift { SHIFT & 0x0f } else { 0 };
        self.sent_down.clear();
        // Capturing begun by a hotkey can only have been the switch hotkey.
        self.latched = hotkey_key_down.then_some(SPACE);
    }

    /// Forgets what was sent, as when capturing stops: the other machine
    /// releases everything itself. Also forgets a hotkey still held, whose
    /// release may never be seen once the keyboard is no longer watched.
    pub fn end(&mut self) {
        self.sent_down.clear();
        self.latched = None;
    }

    pub fn on_key(&mut self, usage: u16, down: bool, capturing: bool) -> KeyAction {
        if (0xE0..=0xE7).contains(&usage) {
            let bit = 1u8 << (usage - 0xE0);
            if down {
                self.mods |= bit;
            } else {
                self.mods &= !bit;
            }
        }

        if usage == SPACE || usage == ESCAPE {
            let chord = self.mods & CTRL != 0 && self.mods & ALT != 0 && self.mods & SHIFT != 0;
            if self.latched == Some(usage) {
                if !down {
                    self.latched = None;
                }
                return KeyAction::Swallow;
            }
            if down && chord {
                self.latched = Some(usage);
                return if usage == SPACE { KeyAction::Switch } else { KeyAction::Panic };
            }
        }

        if !capturing {
            return KeyAction::Pass;
        }
        if down {
            if !self.sent_down.insert(usage) && keys::is_modifier(usage) {
                // Windows repeats a held Shift, Ctrl or Alt many times a
                // second. To the other machine that would be the key being
                // pressed over and over, and operating systems read a run
                // of modifier presses as a request to switch on things like
                // Sticky Keys. One hold is one press.
                return KeyAction::Swallow;
            }
            KeyAction::Forward
        } else if self.sent_down.remove(&usage) {
            KeyAction::Forward
        } else {
            KeyAction::Pass
        }
    }
}

/// The few things replaying input needs from the operating system.
pub trait Backend {
    /// The whole desktop, in the units the pointer moves in.
    fn bounds(&self) -> Rect;
    /// How many of those units make one point.
    fn scale(&self) -> f64;
    /// Moves the pointer to an absolute position; `dx`/`dy` is the motion
    /// that got it there, for applications that read motion directly.
    fn pointer_to(&mut self, x: f64, y: f64, dx: f64, dy: f64);
    fn button(&mut self, button: u8, down: bool, x: f64, y: f64);
    fn scroll(&mut self, dx: i16, dy: i16);
    fn key(&mut self, usage: u16, down: bool);
    /// Where the pointer is right now, in the same units as `bounds`, if
    /// the system can say.
    fn pointer(&self) -> Option<(f64, f64)> {
        None
    }
}

/// Replays another machine's input on this one.
///
/// The controller sends relative motion; this side keeps the pointer's
/// position itself and moves it there absolutely. Pointer acceleration is
/// therefore applied once, by the machine whose mouse is in the hand, and
/// this side always knows where the pointer is without hooking anything.
pub struct Injector<B: Backend = platform::Injection> {
    backend: B,
    bounds: Rect,
    scale: f64,
    x: f64,
    y: f64,
    /// The side the controller's screen is on, which the pointer leaves by.
    home: Edge,
    active: bool,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    /// When this side last moved the pointer on the controller's behalf.
    moved_at: Option<std::time::Instant>,
    /// Where the pointer was found once it had come to rest after that.
    resting: Option<(f64, f64)>,
}

/// How far inside the edge the pointer appears, so a twitch does not send
/// it straight back.
const ENTRY_INSET: f64 = 2.0;

/// How long after replaying motion the pointer is given to come to rest
/// before its position is taken as settled.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);

/// How far, in points, the pointer must then move by itself to mean that
/// someone is using this machine's own mouse. More than a knocked desk.
const LOCAL_MOVE_POINTS: f64 = 20.0;

impl Injector<platform::Injection> {
    pub fn new() -> Self {
        Injector::with_backend(platform::Injection::new())
    }
}

impl Default for Injector<platform::Injection> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: Backend> Injector<B> {
    pub fn with_backend(backend: B) -> Self {
        let bounds = backend.bounds();
        Injector {
            scale: backend.scale(),
            backend,
            bounds,
            x: 0.0,
            y: 0.0,
            home: Edge::Left,
            active: false,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            moved_at: None,
            resting: None,
        }
    }

    /// True if the pointer has moved while nothing was being replayed:
    /// someone is using this machine's own mouse or trackpad. The machine
    /// being sat at comes first, so the caller then hands control back.
    ///
    /// Nothing is hooked to find this out. The pointer's position is read
    /// once it has come to rest after the last replayed motion, and again
    /// on later calls; if it differs and nothing was replayed in between,
    /// it was moved here. Call this regularly while being controlled.
    pub fn moved_locally(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.moved_at.is_some_and(|at| at.elapsed() < SETTLE) {
            self.resting = None;
            return false;
        }
        let Some(now) = self.backend.pointer() else { return false };
        match self.resting {
            None => {
                self.resting = Some(now);
                false
            }
            Some((x, y)) => (now.0 - x).hypot(now.1 - y) > LOCAL_MOVE_POINTS * self.scale,
        }
    }

    /// How far along the home edge the pointer is level with, for telling
    /// the controller where to bring its own pointer back.
    pub fn level_with_home(&self) -> u16 {
        self.bounds.fraction_along(self.home, self.x, self.y)
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The controller's pointer has arrived. `home` is the side of this
    /// screen the controller's screen is on.
    pub fn enter(&mut self, home: Edge, pos: u16, centre: bool) {
        self.release_all();
        self.bounds = self.backend.bounds();
        self.scale = self.backend.scale();
        self.home = home;
        (self.x, self.y) = if centre {
            ((self.bounds.left + self.bounds.right) / 2.0, (self.bounds.top + self.bounds.bottom) / 2.0)
        } else {
            self.bounds.point_on(home, pos, ENTRY_INSET)
        };
        self.active = true;
        self.backend.pointer_to(self.x, self.y, 0.0, 0.0);
        self.moved_at = Some(std::time::Instant::now());
        self.resting = None;
    }

    /// Replays one event. Returns where along the home edge the pointer was
    /// pushed back across it, if it was; the caller then hands control back.
    pub fn handle(&mut self, event: InputEvent) -> Option<u16> {
        if !self.active {
            return None;
        }
        match event {
            InputEvent::MouseMove { dx, dy } => {
                let (dx, dy) = (dx as f64 * self.scale, dy as f64 * self.scale);
                let (x, y) = (self.x + dx, self.y + dy);
                // Dragging something to the edge must not let go of it.
                if self.buttons.is_empty() && self.bounds.is_past(self.home, x, y) {
                    return Some(self.bounds.fraction_along(self.home, x, y));
                }
                self.x = x.clamp(self.bounds.left, self.bounds.right - 1.0);
                self.y = y.clamp(self.bounds.top, self.bounds.bottom - 1.0);
                self.backend.pointer_to(self.x, self.y, dx, dy);
                self.moved_at = Some(std::time::Instant::now());
                self.resting = None;
            }
            InputEvent::MouseButton { button, down } => {
                if down {
                    self.buttons.insert(button);
                } else if !self.buttons.remove(&button) {
                    return None;
                }
                self.backend.button(button, down, self.x, self.y);
            }
            InputEvent::Scroll { dx, dy } => self.backend.scroll(dx, dy),
            InputEvent::Key { usage, down } => {
                if down {
                    // A modifier that is already down stays down: pressing
                    // it again and again is how accessibility features such
                    // as Sticky Keys get switched on.
                    if !self.keys.insert(usage) && keys::is_modifier(usage) {
                        return None;
                    }
                } else if !self.keys.remove(&usage) {
                    return None;
                }
                self.backend.key(usage, down);
            }
        }
        None
    }

    /// Lets go of every key and button held on the controller's behalf.
    /// Called whenever control ends, for whatever reason, so nothing is left
    /// stuck down.
    pub fn release_all(&mut self) {
        for usage in std::mem::take(&mut self.keys) {
            self.backend.key(usage, false);
        }
        for button in std::mem::take(&mut self.buttons) {
            self.backend.button(button, false, self.x, self.y);
        }
        self.active = false;
    }
}

/// Turns a stream of fractional amounts into whole steps without losing the
/// remainder: slow movement still adds up.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Carry(f64);

impl Carry {
    pub fn add(&mut self, amount: f64) -> i32 {
        self.0 += amount;
        let whole = self.0.trunc();
        self.0 -= whole;
        whole as i32
    }

    pub fn reset(&mut self) {
        self.0 = 0.0;
    }
}

/// Returns the PNG file at the start of `bytes`, without anything that
/// follows it, or `None` if `bytes` does not start with a whole PNG file.
///
/// This checks the file's framing only: the signature, and that its chunks
/// run unbroken to the end marker. Decoding is left to the operating system.
pub fn png_file(bytes: &[u8]) -> Option<&[u8]> {
    if !bytes.starts_with(&lb_proto::PNG_SIGNATURE) {
        return None;
    }
    let mut at = lb_proto::PNG_SIGNATURE.len();
    loop {
        // Each chunk: a four-byte length, a four-byte name, that many bytes
        // of data, and a four-byte checksum.
        let header = bytes.get(at..at.checked_add(8)?)?;
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let end = at.checked_add(12)?.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        if &header[4..8] == b"IEND" {
            return Some(&bytes[..end]);
        }
        at = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn a_png_file_is_found_by_its_framing() {
        // A signature, one chunk of three bytes and the end marker. The
        // checksums are not looked at, so zeros do.
        let mut png = lb_proto::PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&[0, 0, 0, 3]);
        png.extend_from_slice(b"IDAT");
        png.extend_from_slice(&[1, 2, 3, 0, 0, 0, 0]);
        png.extend_from_slice(&[0, 0, 0, 0]);
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0, 0, 0, 0]);

        assert_eq!(png_file(&png), Some(png.as_slice()));
        // Clipboard memory can run on past the file.
        let mut padded = png.clone();
        padded.extend_from_slice(&[0; 100]);
        assert_eq!(png_file(&padded), Some(png.as_slice()));

        assert_eq!(png_file(&png[..png.len() - 1]), None, "cut short");
        assert_eq!(png_file(&png[..12]), None, "no end marker");
        assert_eq!(png_file(b"GIF89a, not a PNG at all"), None);
        assert_eq!(png_file(&[]), None);
        // A chunk claiming to be longer than everything that follows.
        let mut lying = png.clone();
        lying[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(png_file(&lying), None);
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Did {
        Pointer(i32, i32),
        Button(u8, bool),
        Scroll(i16, i16),
        Key(u16, bool),
    }

    struct Fake {
        log: Rc<RefCell<Vec<Did>>>,
        scale: f64,
        /// Where the test says the real pointer is.
        pointer: Rc<std::cell::Cell<Option<(f64, f64)>>>,
    }

    impl Backend for Fake {
        fn bounds(&self) -> Rect {
            Rect { left: 0.0, top: 0.0, right: 1000.0, bottom: 500.0 }
        }
        fn scale(&self) -> f64 {
            self.scale
        }
        fn pointer_to(&mut self, x: f64, y: f64, _dx: f64, _dy: f64) {
            self.log.borrow_mut().push(Did::Pointer(x.round() as i32, y.round() as i32));
        }
        fn button(&mut self, button: u8, down: bool, _x: f64, _y: f64) {
            self.log.borrow_mut().push(Did::Button(button, down));
        }
        fn scroll(&mut self, dx: i16, dy: i16) {
            self.log.borrow_mut().push(Did::Scroll(dx, dy));
        }
        fn key(&mut self, usage: u16, down: bool) {
            self.log.borrow_mut().push(Did::Key(usage, down));
        }
        fn pointer(&self) -> Option<(f64, f64)> {
            self.pointer.get()
        }
    }

    fn injector(scale: f64) -> (Injector<Fake>, Rc<RefCell<Vec<Did>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        (Injector::with_backend(Fake { log: log.clone(), scale, pointer: Rc::default() }), log)
    }

    #[test]
    fn the_local_mouse_is_noticed_only_when_nothing_was_replayed() {
        let pointer = Rc::new(std::cell::Cell::new(Some((2.0, 250.0))));
        let mut inj = Injector::with_backend(Fake { log: Rc::default(), scale: 2.0, pointer: pointer.clone() });
        assert!(!inj.moved_locally(), "not being controlled");

        inj.enter(Edge::Left, 32768, false);
        // Straight after replayed motion the pointer may still be on its way.
        pointer.set(Some((900.0, 400.0)));
        assert!(!inj.moved_locally());
        std::thread::sleep(SETTLE + std::time::Duration::from_millis(30));
        // Wherever it came to rest is the starting point, not a movement.
        assert!(!inj.moved_locally());
        assert!(!inj.moved_locally());
        // A small knock is not someone taking over: under 20 points at 2x.
        pointer.set(Some((925.0, 400.0)));
        assert!(!inj.moved_locally());
        // Someone moved this machine's own mouse.
        pointer.set(Some((900.0, 300.0)));
        assert!(inj.moved_locally());

        // Replayed motion starts the wait again.
        inj.handle(mv(5, 0));
        assert!(!inj.moved_locally());
        assert_eq!(inj.level_with_home(), 32768);

        inj.release_all();
        assert!(!inj.moved_locally(), "control has ended");
    }

    #[test]
    fn nothing_left_over_can_block_the_panic_hotkey() {
        const LCTRL: u16 = 0xE0;
        const LSHIFT: u16 = 0xE1;
        const LALT: u16 = 0xE2;
        // Capturing was started by the switch hotkey, and the release of
        // its key was never seen.
        let mut f = KeyFilter::default();
        f.begin(true, true, true, true);
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Panic, "panic works with Space still latched");

        // After a panic the keyboard stops being watched before Escape is
        // let go. The next round starts clean.
        f.end();
        for modifier in [LCTRL, LALT, LSHIFT] {
            f.on_key(modifier, true, true);
        }
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Panic, "and works again the next time");
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Swallow, "but does not repeat while held");
        assert_eq!(f.on_key(ESCAPE, false, true), KeyAction::Swallow);
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Panic);
    }

    #[test]
    fn a_held_modifier_is_replayed_as_one_press() {
        const SHIFT: u16 = 0xE1;
        const A: u16 = 0x04;
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        log.borrow_mut().clear();
        for _ in 0..5 {
            inj.handle(InputEvent::Key { usage: SHIFT, down: true });
        }
        // An ordinary key repeating is typing, and is kept.
        for _ in 0..3 {
            inj.handle(InputEvent::Key { usage: A, down: true });
        }
        inj.handle(InputEvent::Key { usage: SHIFT, down: false });
        assert_eq!(
            *log.borrow(),
            [Did::Key(SHIFT, true), Did::Key(A, true), Did::Key(A, true), Did::Key(A, true), Did::Key(SHIFT, false)]
        );

        let mut filter = KeyFilter::default();
        assert_eq!(filter.on_key(SHIFT, true, true), KeyAction::Forward);
        assert_eq!(filter.on_key(SHIFT, true, true), KeyAction::Swallow, "the repeat is not sent");
        assert_eq!(filter.on_key(A, true, true), KeyAction::Forward);
        assert_eq!(filter.on_key(A, true, true), KeyAction::Forward, "key repeat");
        assert_eq!(filter.on_key(SHIFT, false, true), KeyAction::Forward);
        assert_eq!(filter.on_key(SHIFT, true, true), KeyAction::Forward, "a new press");
    }

    #[test]
    fn capturing_lets_go_when_its_owner_falls_silent() {
        let pulse = Pulse::new();
        assert!(!pulse.stopped());
        // As if the last heartbeat were long ago.
        pulse.0.store(0, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(pulse.stopped(), now_ms() > HEARTBEAT_WITHIN_MS);
        pulse.beat();
        assert!(!pulse.stopped());
    }

    fn mv(dx: i16, dy: i16) -> InputEvent {
        InputEvent::MouseMove { dx, dy }
    }

    #[test]
    fn the_pointer_enters_just_inside_the_shared_edge() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 32768, false);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(2, 250)));
        inj.enter(Edge::Right, 0, false);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(997, 0)));
        inj.enter(Edge::Bottom, 65535, false);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(999, 497)));
        inj.enter(Edge::Top, 0, true);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(500, 250)));
    }

    #[test]
    fn motion_moves_the_pointer_and_stops_at_the_far_edges() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        assert_eq!(inj.handle(mv(100, 50)), None);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(102, 50)));
        // Far past the right and bottom edges: held at the last pixel.
        assert_eq!(inj.handle(mv(5000, 5000)), None);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(999, 499)));
        // Up past the top is not the home edge either.
        assert_eq!(inj.handle(mv(0, -9000)), None);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(999, 0)));
    }

    #[test]
    fn pushing_back_across_the_home_edge_hands_control_back() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        inj.handle(mv(300, 250));
        let moves_before = log.borrow().len();
        let returned = inj.handle(mv(-400, 0));
        assert_eq!(returned, Some(Rect { left: 0.0, top: 0.0, right: 1000.0, bottom: 500.0 }.fraction_along(Edge::Left, 0.0, 250.0)));
        assert_eq!(log.borrow().len(), moves_before, "the pointer is not moved off-screen");
    }

    #[test]
    fn a_small_twitch_at_entry_does_not_bounce_back() {
        let (mut inj, _) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        assert_eq!(inj.handle(mv(-1, 0)), None);
        assert_eq!(inj.handle(mv(-1, 0)), None);
        assert!(inj.handle(mv(-1, 0)).is_some());
    }

    #[test]
    fn dragging_to_the_home_edge_does_not_hand_control_back() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        inj.handle(InputEvent::MouseButton { button: 0, down: true });
        assert_eq!(inj.handle(mv(-50, 0)), None);
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(0, 0)));
        inj.handle(InputEvent::MouseButton { button: 0, down: false });
        assert!(inj.handle(mv(-50, 0)).is_some());
    }

    #[test]
    fn motion_is_scaled_from_points_to_screen_units() {
        let (mut inj, log) = injector(1.5);
        inj.enter(Edge::Left, 0, false);
        inj.handle(mv(100, 10));
        assert_eq!(log.borrow().last(), Some(&Did::Pointer(152, 15)));
    }

    #[test]
    fn everything_held_is_released_when_control_ends() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        inj.handle(InputEvent::Key { usage: 0xE1, down: true });
        inj.handle(InputEvent::Key { usage: 0x04, down: true });
        inj.handle(InputEvent::Key { usage: 0x04, down: true }); // repeat
        inj.handle(InputEvent::MouseButton { button: 1, down: true });
        log.borrow_mut().clear();
        inj.release_all();
        let mut released = log.borrow().clone();
        // Sorted by how they print: "Button(1..", "Key(225..", "Key(4..".
        released.sort_by_key(|d| format!("{d:?}"));
        assert_eq!(released, vec![Did::Button(1, false), Did::Key(0xE1, false), Did::Key(0x04, false)]);
        assert!(!inj.is_active());
        // Nothing more is replayed until the pointer enters again.
        log.borrow_mut().clear();
        inj.handle(InputEvent::Key { usage: 0x05, down: true });
        inj.handle(InputEvent::Scroll { dx: 0, dy: 120 });
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn a_release_without_a_press_is_not_replayed() {
        let (mut inj, log) = injector(1.0);
        inj.enter(Edge::Left, 0, false);
        log.borrow_mut().clear();
        inj.handle(InputEvent::Key { usage: 0x04, down: false });
        inj.handle(InputEvent::MouseButton { button: 0, down: false });
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn edge_fractions_and_points_agree() {
        let r = Rect { left: -1920.0, top: 0.0, right: 2560.0, bottom: 1440.0 };
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            for pos in [0u16, 1, 20000, 65535] {
                let (x, y) = r.point_on(edge, pos, 0.0);
                assert!(!r.is_past(edge, x, y), "{edge:?} {pos}");
                let back = r.fraction_along(edge, x, y);
                assert!((back as i32 - pos as i32).abs() <= 1, "{edge:?} {pos} -> {back}");
            }
        }
        assert!(r.is_past(Edge::Left, -1921.0, 5.0));
        assert!(r.is_past(Edge::Right, 2560.0, 5.0));
        assert!(r.is_past(Edge::Top, 0.0, -1.0));
        assert!(r.is_past(Edge::Bottom, 0.0, 1440.0));
    }

    const LCTRL: u16 = 0xE0;
    const LSHIFT: u16 = 0xE1;
    const LALT: u16 = 0xE2;
    const A: u16 = 0x04;

    fn hold_chord(f: &mut KeyFilter, capturing: bool) -> Vec<KeyAction> {
        [LCTRL, LALT, LSHIFT].iter().map(|k| f.on_key(*k, true, capturing)).collect()
    }

    #[test]
    fn keys_pass_locally_until_capturing_and_are_forwarded_while_it_lasts() {
        let mut f = KeyFilter::default();
        assert_eq!(f.on_key(A, true, false), KeyAction::Pass);
        assert_eq!(f.on_key(A, false, false), KeyAction::Pass);
        assert_eq!(f.on_key(A, true, true), KeyAction::Forward);
        assert_eq!(f.on_key(A, true, true), KeyAction::Forward, "key repeat");
        assert_eq!(f.on_key(A, false, true), KeyAction::Forward);
    }

    #[test]
    fn the_switch_hotkey_fires_once_however_long_it_is_held() {
        let mut f = KeyFilter::default();
        assert_eq!(hold_chord(&mut f, false), vec![KeyAction::Pass; 3]);
        assert_eq!(f.on_key(SPACE, true, false), KeyAction::Switch);
        assert_eq!(f.on_key(SPACE, true, true), KeyAction::Swallow, "repeat while held");
        assert_eq!(f.on_key(SPACE, false, true), KeyAction::Swallow);
        // Pressed again, it fires again.
        assert_eq!(f.on_key(SPACE, true, true), KeyAction::Switch);
    }

    #[test]
    fn the_panic_hotkey_needs_all_three_modifiers() {
        let mut f = KeyFilter::default();
        f.on_key(LCTRL, true, true);
        f.on_key(LALT, true, true);
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Forward, "Ctrl+Alt+Esc is ordinary input");
        f.on_key(ESCAPE, false, true);
        f.on_key(LSHIFT, true, true);
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Panic);
    }

    #[test]
    fn right_hand_modifiers_count_too() {
        let mut f = KeyFilter::default();
        for k in [0xE4, 0xE6, 0xE5] {
            f.on_key(k, true, false);
        }
        assert_eq!(f.on_key(SPACE, true, false), KeyAction::Switch);
    }

    #[test]
    fn keys_held_when_capturing_starts_are_released_locally_not_remotely() {
        // The hotkey is pressed while local; capturing starts with the
        // modifiers still down. Their releases belong to this machine.
        let mut f = KeyFilter::default();
        hold_chord(&mut f, false);
        assert_eq!(f.on_key(SPACE, true, false), KeyAction::Switch);
        for k in [LCTRL, LALT, LSHIFT] {
            assert_eq!(f.on_key(k, false, true), KeyAction::Pass, "{k:#x}");
        }
    }

    #[test]
    fn keys_pressed_while_capturing_are_released_remotely_even_after_it_ends() {
        let mut f = KeyFilter::default();
        assert_eq!(hold_chord(&mut f, true), vec![KeyAction::Forward; 3]);
        assert_eq!(f.on_key(SPACE, true, true), KeyAction::Switch);
        // Capturing ends here; the other machine releases everything itself.
        f.end();
        for k in [LCTRL, LALT, LSHIFT] {
            assert_eq!(f.on_key(k, false, false), KeyAction::Pass);
        }
    }

    #[test]
    fn a_hook_installed_mid_chord_knows_the_modifiers_are_down() {
        let mut f = KeyFilter::default();
        f.begin(true, true, true, true);
        assert_eq!(f.on_key(SPACE, true, true), KeyAction::Swallow, "the hotkey that started capturing");
        assert_eq!(f.on_key(SPACE, false, true), KeyAction::Swallow);
        assert_eq!(f.on_key(ESCAPE, true, true), KeyAction::Panic);
    }

    #[test]
    fn fractional_motion_adds_up() {
        let mut c = Carry::default();
        let total: i32 = (0..10).map(|_| c.add(0.25)).sum();
        assert_eq!(total, 2);
        assert_eq!(c.add(0.5), 1);
        let mut back = Carry::default();
        assert_eq!((0..3).map(|_| back.add(-0.4)).sum::<i32>(), -1);
    }
}
