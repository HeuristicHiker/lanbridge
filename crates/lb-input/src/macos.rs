//! macOS: a Quartz event tap for capture, `CGEventPost` for injection.
//!
//! Both need the Accessibility permission, and seeing keyboard events needs
//! Input Monitoring; see [`crate::permissions`]. The tap belongs to this
//! process and macOS removes it when the process ends.
//!
//! What is tapped, and when:
//!
//! * Nothing, until [`Capture::watch`] is given an edge: the tap exists but
//!   is switched off.
//! * While watching: the tap is on. Mouse motion is inspected for the
//!   pointer being pushed across the edge, and key presses for the two
//!   hotkeys. Everything else passes through untouched.
//! * While capturing: the tap swallows keyboard and mouse events and passes
//!   them on, and the pointer is detached from the mouse and hidden.
//!
//! Events this process posts are marked and ignored by its own tap.
//!
//! An event tap sits in the path of every key press and click on the Mac:
//! macOS hands each one to the callback and waits for it. So the callback
//! here never waits for anything itself. It takes its state only if nobody
//! else is using it, makes no calls back into the window server beyond the
//! one that detaches the pointer, and if macOS switches the tap off for
//! being slow more than a couple of times, the tap is left off rather than
//! switched back on to stall the system again. See [`Health`].

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use lb_proto::{button, Edge};

use crate::{keys, now_ms, Backend, CaptureEvent, Carry, InputEvent, KeyAction, KeyFilter, Pulse, Rect};

type Ref = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type TapCallback = unsafe extern "C" fn(proxy: Ref, kind: u32, event: Ref, user: *mut c_void) -> Ref;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, callback: TapCallback, user: *mut c_void) -> Ref;
    fn CGEventTapEnable(tap: Ref, enable: bool);
    fn CGEventCreate(source: Ref) -> Ref;
    fn CGEventGetLocation(event: Ref) -> CGPoint;
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventSetIntegerValueField(event: Ref, field: u32, value: i64);
    fn CGEventGetFlags(event: Ref) -> u64;
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventSetType(event: Ref, kind: u32);
    fn CGEventCreateMouseEvent(source: Ref, kind: u32, position: CGPoint, button: u32) -> Ref;
    fn CGEventCreateKeyboardEvent(source: Ref, keycode: u16, down: bool) -> Ref;
    fn CGEventCreateScrollWheelEvent2(source: Ref, units: u32, wheels: u32, wheel1: i32, wheel2: i32, wheel3: i32) -> Ref;
    fn CGEventPost(tap: u32, event: Ref);
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    fn CGWarpMouseCursorPosition(position: CGPoint) -> i32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGMainDisplayID() -> u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: Ref;
    static kCFBooleanTrue: Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFMachPortCreateRunLoopSource(allocator: Ref, port: Ref, order: isize) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(run_loop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: Ref);
    fn CFRelease(object: *const c_void);
}

extern "C" {
    /// From the system library: finds a function by name at run time.
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

// Event types.
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOUSE_MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL_WHEEL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

// Event fields.
const FIELD_CLICK_STATE: u32 = 1;
const FIELD_BUTTON_NUMBER: u32 = 3;
const FIELD_DELTA_X: u32 = 4;
const FIELD_DELTA_Y: u32 = 5;
const FIELD_KEYCODE: u32 = 9;
const FIELD_SCROLL_LINES_Y: u32 = 11;
const FIELD_SCROLL_LINES_X: u32 = 12;
const FIELD_USER_DATA: u32 = 42;
const FIELD_SCROLL_IS_CONTINUOUS: u32 = 88;
const FIELD_SCROLL_POINTS_Y: u32 = 96;
const FIELD_SCROLL_POINTS_X: u32 = 97;

// Modifier flags.
const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_OPTION: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;
const MODIFIER_FLAGS: u64 = FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;
/// Set on keys of the numeric keypad, and on the arrow keys.
const FLAG_KEYPAD: u64 = 0x0020_0000;
/// Set while Fn (Globe) is held, and by macOS itself on the keys a compact
/// keyboard reaches through Fn: arrows, navigation and function keys.
const FLAG_FN: u64 = 0x0080_0000;

const SESSION_TAP: u32 = 1;
const HID_TAP: u32 = 0;
const HEAD_INSERT: u32 = 0;
const TAP_CAN_MODIFY: u32 = 0;
const SCROLL_UNIT_PIXEL: u32 = 0;

/// Stamped on every event this process posts ("LBRG"), so its own tap can
/// tell them from the user's.
const POSTED_BY_US: i64 = 0x4C42_5247;

/// How far inside the edge the pointer is put when control comes back.
const RETURN_INSET: f64 = 3.0;

/// One wheel notch as pixels of scrolling, in both directions of conversion.
const PIXELS_PER_NOTCH: f64 = 30.0;

/// Nothing to set up: macOS already reports real coordinates.
pub fn init() {}

/// Only Windows stops drawing the pointer for want of a mouse.
pub fn pointer_not_drawn() -> bool {
    false
}

/// The rectangle around every active display, in points, with the origin at
/// the top left of the main display.
fn desktop() -> Rect {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the buffer holds as many ids as the limit passed.
    let ok = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } == 0;
    let ids: Vec<u32> = if ok && count > 0 {
        ids[..count as usize].to_vec()
    } else {
        // SAFETY: no arguments.
        vec![unsafe { CGMainDisplayID() }]
    };
    let mut rect = Rect { left: f64::MAX, top: f64::MAX, right: f64::MIN, bottom: f64::MIN };
    for id in ids {
        // SAFETY: any display id is accepted; unknown ones give an empty rectangle.
        let b = unsafe { CGDisplayBounds(id) };
        rect.left = rect.left.min(b.origin.x);
        rect.top = rect.top.min(b.origin.y);
        rect.right = rect.right.max(b.origin.x + b.size.width);
        rect.bottom = rect.bottom.max(b.origin.y + b.size.height);
    }
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
    }
    rect
}

fn modifier_flag(usage: u16) -> u64 {
    match usage {
        0xE0 | 0xE4 => FLAG_CONTROL,
        0xE1 | 0xE5 => FLAG_SHIFT,
        0xE2 | 0xE6 => FLAG_OPTION,
        0xE3 | 0xE7 => FLAG_COMMAND,
        _ => 0,
    }
}

fn clamp_i16(v: i64) -> i16 {
    v.clamp(i16::MIN as i64, i16::MAX as i64) as i16
}

/// Lets this process hide the pointer while another application is in front.
///
/// macOS honours `CGDisplayHideCursor` only from the frontmost application,
/// and while the other machine is being controlled that is whatever the user
/// was last working in, not LanBridge. A process can ask for the restriction
/// to be lifted by setting `SetsCursorInBackground` on its own connection to
/// the window server. There is no documented call for that, so this uses the
/// undocumented one that Synergy and its descendants have used for years.
///
/// The two functions are looked up by name when needed rather than linked.
/// On a macOS version that no longer has them the pointer simply stays
/// visible, instead of the app failing to start.
fn allow_hiding_in_background() {
    type DefaultConnection = unsafe extern "C" fn() -> i32;
    type SetProperty = unsafe extern "C" fn(connection: i32, target: i32, key: Ref, value: Ref) -> i32;
    /// Search every library already loaded into the process.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    const UTF8: u32 = 0x0800_0100;

    // SAFETY: the names are NUL-terminated. The pointers are checked before
    // use and the signatures are the ones these functions have had since
    // they were introduced. The string is created and released here.
    unsafe {
        let connection = dlsym(RTLD_DEFAULT, c"_CGSDefaultConnection".as_ptr());
        let set = dlsym(RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr());
        if connection.is_null() || set.is_null() {
            return;
        }
        let connection: DefaultConnection = std::mem::transmute(connection);
        let set: SetProperty = std::mem::transmute(set);
        let key = CFStringCreateWithCString(std::ptr::null_mut(), c"SetsCursorInBackground".as_ptr(), UTF8);
        if key.is_null() {
            return;
        }
        let id = connection();
        set(id, id, key, kCFBooleanTrue);
        CFRelease(key as *const c_void);
    }
}

// ---- Capture ----

struct Tap {
    sink: Box<dyn Fn(CaptureEvent) + Send>,
    edge: Option<Edge>,
    capturing: bool,
    keys: KeyFilter,
    /// Which of the eight modifier keys are down, by `usage - 0xE0`.
    modifiers_down: u8,
    /// Buttons currently held, so a drag does not cross to the other machine.
    buttons_down: u8,
    wheel_x: Carry,
    wheel_y: Carry,
    /// Tells the pointer thread to hide (true) or show (false) the pointer.
    pointer: mpsc::Sender<bool>,
    pulse: Pulse,
}

/// What the tap callback can reach without waiting for a lock.
struct Health {
    /// The tap's Mach port.
    port: AtomicPtr<c_void>,
    /// Whether the tap is meant to be switched on.
    wanted: AtomicBool,
    /// How many times macOS has switched the tap off for being slow, in the
    /// current run of trouble.
    timeouts: AtomicU32,
    /// When it last did, in milliseconds since this process started.
    last_timeout: AtomicU64,
    /// Set once the tap has been given up on. It stays off from then on.
    broken: AtomicBool,
}

/// macOS switching the tap off this many times in [`TROUBLE_WINDOW_MS`]
/// means something is wrong that switching it back on will not fix: each
/// round stalls every key and click on the Mac for about a second.
const MAX_TIMEOUTS: u32 = 3;
const TROUBLE_WINDOW_MS: u64 = 30_000;

/// Everything the tap thread and its callback share.
struct TapState {
    tap: Mutex<Tap>,
    health: Health,
    /// A second handle on the pointer thread, for when `tap` is not free.
    pointer: mpsc::Sender<bool>,
}

/// The port of the tap that currently exists, if any, for
/// [`emergency_release`].
static LIVE_TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Gives the keyboard, mouse and pointer back to the Mac at once, without
/// waiting for any lock or thread. For the moment the app is told to quit:
/// whatever state the rest of it is in, input must not stay intercepted.
pub fn emergency_release() {
    let port = LIVE_TAP.load(Ordering::SeqCst);
    // SAFETY: the port is only non-null while the tap thread that owns it
    // is running; the other calls take plain values.
    unsafe {
        if !port.is_null() {
            CGEventTapEnable(port, false);
        }
        CGAssociateMouseAndMouseCursorPosition(1);
        CGDisplayShowCursor(CGMainDisplayID());
    }
}

/// Hides and shows the pointer on request. These calls go to the window
/// server and wait for its answer, so they are kept off the tap's thread,
/// where the window server may itself be waiting for the tap.
fn pointer_thread(orders: mpsc::Receiver<bool>) {
    let mut hidden = false;
    for hide in orders {
        if hide && !hidden {
            allow_hiding_in_background();
            // SAFETY: takes a display id only.
            hidden = unsafe { CGDisplayHideCursor(CGMainDisplayID()) } == 0;
        } else if !hide && hidden {
            // macOS counts hides and shows, so each hide is undone once.
            // SAFETY: takes a display id only.
            unsafe { CGDisplayShowCursor(CGMainDisplayID()) };
            hidden = false;
        }
    }
    if hidden {
        // SAFETY: takes a display id only.
        unsafe { CGDisplayShowCursor(CGMainDisplayID()) };
    }
}

/// A reference that may be handed to another thread: only used with
/// CoreFoundation and CoreGraphics calls that are documented as thread-safe.
struct Shared(Ref);
// SAFETY: see the type's description.
unsafe impl Send for Shared {}

/// Watches for the pointer crossing an edge and captures input.
pub struct Capture {
    state: Arc<TapState>,
    run_loop: Shared,
    join: Option<JoinHandle<()>>,
    pulse: Pulse,
}

impl Capture {
    /// Creates the event tap, switched off. Fails if macOS refuses, which
    /// means the Accessibility permission has not been granted.
    pub fn start(sink: impl Fn(CaptureEvent) + Send + 'static) -> Result<Capture, String> {
        let (pointer, orders) = mpsc::channel();
        let pulse = Pulse::new();
        thread::Builder::new().name("lanbridge-pointer".into()).spawn(move || pointer_thread(orders)).map_err(|e| e.to_string())?;
        let state = Arc::new(TapState {
            tap: Mutex::new(Tap {
                sink: Box::new(sink),
                edge: None,
                capturing: false,
                keys: KeyFilter::default(),
                modifiers_down: 0,
                buttons_down: 0,
                wheel_x: Carry::default(),
                wheel_y: Carry::default(),
                pointer: pointer.clone(),
                pulse: pulse.clone(),
            }),
            health: Health {
                port: AtomicPtr::new(std::ptr::null_mut()),
                wanted: AtomicBool::new(false),
                timeouts: AtomicU32::new(0),
                last_timeout: AtomicU64::new(0),
                broken: AtomicBool::new(false),
            },
            pointer,
        });
        let (ready, started) = mpsc::channel::<Result<Shared, String>>();
        let for_thread = state.clone();
        let join = thread::Builder::new()
            .name("lanbridge-tap".into())
            .spawn(move || tap_thread(for_thread, ready))
            .map_err(|e| e.to_string())?;
        let run_loop = started.recv().map_err(|_| "the input thread did not start".to_string())??;
        Ok(Capture { state, run_loop, join: Some(join), pulse })
    }

    /// Says the owner is alive. While capturing, the tap gives the keyboard
    /// and mouse back by itself if this is not called for two seconds, so a
    /// stalled app can never keep them. Call it several times a second.
    pub fn heartbeat(&self) {
        self.pulse.beat();
    }

    /// Watches `edge` for the pointer being pushed across it and enables the
    /// hotkeys, or with `None` switches the tap off.
    pub fn watch(&self, edge: Option<Edge>) {
        let health = &self.state.health;
        let mut tap = self.state.tap.lock().unwrap();
        if edge.is_none() && tap.capturing {
            tap.end_capture(None);
        }
        tap.edge = edge;
        let on = edge.is_some() && !health.broken.load(Ordering::SeqCst);
        health.wanted.store(on, Ordering::SeqCst);
        // SAFETY: the port was created by this value's thread and stays
        // valid until that thread ends, which `drop` waits for.
        unsafe { CGEventTapEnable(health.port.load(Ordering::SeqCst), on) };
    }

    /// Starts capturing now, as for the switch hotkey.
    pub fn grab(&self) {
        let mut tap = self.state.tap.lock().unwrap();
        if tap.edge.is_some() && !tap.capturing && !self.state.health.broken.load(Ordering::SeqCst) {
            tap.begin_capture();
        }
    }

    /// Stops capturing. With a position, the pointer reappears that far
    /// along the watched edge; without, where it was when capturing began.
    pub fn release(&self, at: Option<u16>) {
        self.state.tap.lock().unwrap().end_capture(at);
    }

    /// True once macOS has switched the tap off too often for it to be
    /// switched on again. Nothing is intercepted from then on; the owner
    /// should stop sharing input and say so.
    pub fn is_broken(&self) -> bool {
        self.state.health.broken.load(Ordering::SeqCst)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.watch(None);
        // SAFETY: the run loop belongs to the tap thread, which is still
        // alive because only this function ends it.
        unsafe { CFRunLoopStop(self.run_loop.0) };
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn tap_thread(state: Arc<TapState>, ready: mpsc::Sender<Result<Shared, String>>) {
    let mask: u64 = [
        LEFT_DOWN, LEFT_UP, RIGHT_DOWN, RIGHT_UP, MOUSE_MOVED, LEFT_DRAGGED, RIGHT_DRAGGED, KEY_DOWN, KEY_UP,
        FLAGS_CHANGED, SCROLL_WHEEL, OTHER_DOWN, OTHER_UP, OTHER_DRAGGED,
    ]
    .iter()
    .fold(0, |mask, kind| mask | 1u64 << kind);

    // The callback is given this pointer back. It stays valid because this
    // function holds its own reference to the state until the run loop ends.
    let user = Arc::as_ptr(&state) as *mut c_void;
    // SAFETY: the callback and the pointer passed with it outlive the tap.
    let port = unsafe { CGEventTapCreate(SESSION_TAP, HEAD_INSERT, TAP_CAN_MODIFY, mask, tap_callback, user) };
    if port.is_null() {
        let _ = ready.send(Err(
            "macOS did not allow LanBridge to watch input. Grant Accessibility and Input Monitoring in System Settings, then reopen LanBridge.".into(),
        ));
        return;
    }
    // SAFETY: `port` is a valid Mach port; the source and run loop are used
    // on this thread, and released after the loop has ended.
    unsafe {
        CGEventTapEnable(port, false);
        state.health.port.store(port, Ordering::SeqCst);
        LIVE_TAP.store(port, Ordering::SeqCst);
        let source = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), port, 0);
        let run_loop = CFRunLoopGetCurrent();
        CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
        let _ = ready.send(Ok(Shared(run_loop)));
        CFRunLoopRun();
        LIVE_TAP.store(std::ptr::null_mut(), Ordering::SeqCst);
        CGEventTapEnable(port, false);
        CFRelease(source as *const c_void);
        CFRelease(port as *const c_void);
    }
    drop(state);
}

unsafe extern "C" fn tap_callback(_proxy: Ref, kind: u32, event: Ref, user: *mut c_void) -> Ref {
    // SAFETY: `user` is the pointer to the state given to CGEventTapCreate,
    // kept alive by the tap thread for as long as the tap exists.
    let state = unsafe { &*(user as *const TapState) };
    let health = &state.health;

    if kind == TAP_DISABLED_BY_TIMEOUT || kind == TAP_DISABLED_BY_USER_INPUT {
        if kind == TAP_DISABLED_BY_TIMEOUT {
            // macOS waited too long for this tap and switched it off. Once
            // can be a hiccup. Repeatedly means every key and click on the
            // Mac is being held up, so the tap is left off for good.
            let now = now_ms();
            let before = health.last_timeout.swap(now, Ordering::SeqCst);
            if now.saturating_sub(before) > TROUBLE_WINDOW_MS {
                health.timeouts.store(0, Ordering::SeqCst);
            }
            if health.timeouts.fetch_add(1, Ordering::SeqCst) + 1 >= MAX_TIMEOUTS {
                health.broken.store(true, Ordering::SeqCst);
                health.wanted.store(false, Ordering::SeqCst);
                // Hand the pointer back too, in case it was detached.
                // SAFETY: takes a flag only.
                unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
                let _ = state.pointer.send(false);
                return event;
            }
        }
        if health.wanted.load(Ordering::SeqCst) {
            // SAFETY: the port is valid while the tap thread runs.
            unsafe { CGEventTapEnable(health.port.load(Ordering::SeqCst), true) };
        }
        return event;
    }
    // Never wait here: if another thread is using the state, this event
    // simply passes through untouched.
    let Ok(mut tap) = state.tap.try_lock() else { return event };
    // SAFETY: `event` is a valid event for the duration of the callback.
    if unsafe { CGEventGetIntegerValueField(event, FIELD_USER_DATA) } == POSTED_BY_US {
        return event;
    }
    // SAFETY: as above.
    if unsafe { tap.on_event(kind, event) } {
        std::ptr::null_mut()
    } else {
        event
    }
}

impl Tap {
    fn begin_capture(&mut self) {
        // Detach the pointer from the mouse: it stays where it is while the
        // mouse's motion goes to the other machine.
        // SAFETY: takes a flag only.
        unsafe { CGAssociateMouseAndMouseCursorPosition(0) };
        // Capturing starts with a full two seconds on the clock.
        self.pulse.beat();
        // And hide it, so it does not sit at the edge looking usable. macOS
        // shows it again by itself if this process ends.
        let _ = self.pointer.send(true);
        let flags = self.modifiers_down_flags();
        let held = |flag: u64| flags & flag != 0;
        // All three held means the switch hotkey started this, and its key
        // is still down.
        let chord = held(FLAG_CONTROL) && held(FLAG_OPTION) && held(FLAG_SHIFT);
        self.keys.begin(held(FLAG_CONTROL), held(FLAG_OPTION), held(FLAG_SHIFT), chord);
        self.wheel_x.reset();
        self.wheel_y.reset();
        self.capturing = true;
    }

    fn modifiers_down_flags(&self) -> u64 {
        (0..8u16).filter(|bit| self.modifiers_down & (1 << bit) != 0).fold(0, |flags, bit| flags | modifier_flag(0xE0 + bit))
    }

    fn end_capture(&mut self, at: Option<u16>) {
        if !self.capturing {
            return;
        }
        self.capturing = false;
        self.keys.end();
        // SAFETY: takes a flag and a point only.
        unsafe {
            if let (Some(pos), Some(edge)) = (at, self.edge) {
                let (x, y) = desktop().point_on(edge, pos, RETURN_INSET);
                CGWarpMouseCursorPosition(CGPoint { x, y });
            }
            // Reattaching after the move also cancels the short freeze macOS
            // applies to the mouse after a pointer warp.
            CGAssociateMouseAndMouseCursorPosition(1);
        }
        // Shown only after the move, so it does not flash where it was.
        let _ = self.pointer.send(false);
    }

    /// Returns true if the event must be swallowed.
    ///
    /// # Safety
    /// `event` must be a valid event.
    unsafe fn on_event(&mut self, kind: u32, event: Ref) -> bool {
        // The rest of the app has stopped saying it is alive: give the
        // keyboard and mouse back, and let this event through.
        if self.capturing && self.pulse.stopped() {
            self.end_capture(None);
            (self.sink)(CaptureEvent::GaveUp);
            return false;
        }
        match kind {
            MOUSE_MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
                // SAFETY: `event` is valid, per this function's contract.
                let (dx, dy) = unsafe {
                    (CGEventGetIntegerValueField(event, FIELD_DELTA_X), CGEventGetIntegerValueField(event, FIELD_DELTA_Y))
                };
                if self.capturing {
                    if dx != 0 || dy != 0 {
                        (self.sink)(CaptureEvent::Input(InputEvent::MouseMove { dx: clamp_i16(dx), dy: clamp_i16(dy) }));
                    }
                    return true;
                }
                let Some(edge) = self.edge else { return false };
                // A drag in progress stays on this machine.
                if kind != MOUSE_MOVED || self.buttons_down != 0 {
                    return false;
                }
                // The pointer cannot leave the desktop, so "pushed across the
                // edge" means: already at it, and still moving outward.
                // SAFETY: `event` is valid.
                let at = unsafe { CGEventGetLocation(event) };
                let bounds = desktop();
                let pushing = match edge {
                    Edge::Left => at.x <= bounds.left + 1.0 && dx < 0,
                    Edge::Right => at.x >= bounds.right - 2.0 && dx > 0,
                    Edge::Top => at.y <= bounds.top + 1.0 && dy < 0,
                    Edge::Bottom => at.y >= bounds.bottom - 2.0 && dy > 0,
                };
                if !pushing {
                    return false;
                }
                self.begin_capture();
                (self.sink)(CaptureEvent::Crossed { pos: bounds.fraction_along(edge, at.x, at.y) });
                true
            }
            LEFT_DOWN | LEFT_UP | RIGHT_DOWN | RIGHT_UP | OTHER_DOWN | OTHER_UP => {
                let down = matches!(kind, LEFT_DOWN | RIGHT_DOWN | OTHER_DOWN);
                let which = match kind {
                    LEFT_DOWN | LEFT_UP => button::LEFT,
                    RIGHT_DOWN | RIGHT_UP => button::RIGHT,
                    // SAFETY: `event` is valid.
                    _ => match unsafe { CGEventGetIntegerValueField(event, FIELD_BUTTON_NUMBER) } {
                        3 => button::BACK,
                        4 => button::FORWARD,
                        _ => button::MIDDLE,
                    },
                };
                if !self.capturing {
                    if down {
                        self.buttons_down |= 1 << which;
                    } else {
                        self.buttons_down &= !(1 << which);
                    }
                    return false;
                }
                (self.sink)(CaptureEvent::Input(InputEvent::MouseButton { button: which, down }));
                true
            }
            SCROLL_WHEEL => {
                if !self.capturing {
                    return false;
                }
                // SAFETY: `event` is valid.
                let (continuous, lines_y, lines_x, points_y, points_x) = unsafe {
                    (
                        CGEventGetIntegerValueField(event, FIELD_SCROLL_IS_CONTINUOUS) != 0,
                        CGEventGetIntegerValueField(event, FIELD_SCROLL_LINES_Y),
                        CGEventGetIntegerValueField(event, FIELD_SCROLL_LINES_X),
                        CGEventGetIntegerValueField(event, FIELD_SCROLL_POINTS_Y),
                        CGEventGetIntegerValueField(event, FIELD_SCROLL_POINTS_X),
                    )
                };
                // A trackpad reports pixels, a wheel reports lines. macOS
                // counts leftward scrolling as positive; the wire counts
                // rightward as positive.
                let (x, y) = if continuous {
                    (-points_x as f64 * 120.0 / PIXELS_PER_NOTCH, points_y as f64 * 120.0 / PIXELS_PER_NOTCH)
                } else {
                    (-lines_x as f64 * 120.0, lines_y as f64 * 120.0)
                };
                let (dx, dy) = (self.wheel_x.add(x), self.wheel_y.add(y));
                if dx != 0 || dy != 0 {
                    (self.sink)(CaptureEvent::Input(InputEvent::Scroll { dx: clamp_i16(dx as i64), dy: clamp_i16(dy as i64) }));
                }
                true
            }
            KEY_DOWN | KEY_UP | FLAGS_CHANGED => {
                // SAFETY: `event` is valid.
                let keycode = unsafe { CGEventGetIntegerValueField(event, FIELD_KEYCODE) } as u16;
                let Some(usage) = keys::from_mac(keycode) else { return false };
                let down = if kind == FLAGS_CHANGED {
                    if usage == keys::CAPS_LOCK {
                        // Caps Lock reports each toggle as one change; the
                        // other machine expects a press and a release.
                        if self.capturing {
                            (self.sink)(CaptureEvent::Input(InputEvent::Key { usage, down: true }));
                            (self.sink)(CaptureEvent::Input(InputEvent::Key { usage, down: false }));
                        }
                        return self.capturing;
                    }
                    // SAFETY: `event` is valid.
                    let flags = unsafe { CGEventGetFlags(event) };
                    if !keys::is_modifier(usage) {
                        return false;
                    }
                    // A modifier change does not say "pressed" or "released".
                    // It is a press if this key was up and its kind of
                    // modifier is now active.
                    let bit = 1u8 << (usage - 0xE0);
                    let down = self.modifiers_down & bit == 0 && flags & modifier_flag(usage) != 0;
                    if down {
                        self.modifiers_down |= bit;
                    } else {
                        self.modifiers_down &= !bit;
                    }
                    down
                } else {
                    kind == KEY_DOWN
                };
                match self.keys.on_key(usage, down, self.capturing) {
                    KeyAction::Pass => false,
                    KeyAction::Swallow => true,
                    KeyAction::Forward => {
                        (self.sink)(CaptureEvent::Input(InputEvent::Key { usage, down }));
                        true
                    }
                    KeyAction::Switch => {
                        (self.sink)(CaptureEvent::SwitchHotkey);
                        true
                    }
                    KeyAction::Panic => {
                        // Hand the keyboard and mouse back before telling
                        // anyone, so this works even if the app is stuck.
                        self.end_capture(None);
                        (self.sink)(CaptureEvent::PanicHotkey);
                        true
                    }
                }
            }
            _ => false,
        }
    }
}

// ---- Injection ----

/// Replays input by posting Quartz events.
pub struct Injection {
    /// Modifier flags to stamp on every event, from the modifier keys held.
    flags: u64,
    modifiers_down: u8,
    buttons_down: u8,
    wheel_x: Carry,
    wheel_y: Carry,
    /// For telling a double click from two clicks.
    last_click: Option<(u8, Instant, f64, f64)>,
    click_count: i64,
}

impl Injection {
    pub fn new() -> Self {
        Injection {
            flags: 0,
            modifiers_down: 0,
            buttons_down: 0,
            wheel_x: Carry::default(),
            wheel_y: Carry::default(),
            last_click: None,
            click_count: 1,
        }
    }

    /// Marks the event as ours, stamps the held modifiers and `key_flags`
    /// on it, posts it and releases it.
    ///
    /// # Safety
    /// `event` must be a valid event owned by the caller, or null.
    unsafe fn post(&self, event: Ref, key_flags: u64) {
        if event.is_null() {
            return;
        }
        // SAFETY: `event` is valid and owned here; it is released once.
        unsafe {
            CGEventSetIntegerValueField(event, FIELD_USER_DATA, POSTED_BY_US);
            // A new event starts with the flags of whatever was posted
            // last. The modifier, Fn and keypad bits are therefore set from
            // what this event is, never inherited: once an arrow key has
            // gone by, an inherited Fn bit turns a plain E into Fn+E (the
            // emoji picker), F into full screen, and so on.
            let inherited = CGEventGetFlags(event) & !(MODIFIER_FLAGS | FLAG_FN | FLAG_KEYPAD);
            CGEventSetFlags(event, inherited | self.flags | key_flags);
            CGEventPost(HID_TAP, event);
            CFRelease(event as *const c_void);
        }
    }

    fn held_button(&self) -> Option<u8> {
        (0..5u8).find(|b| self.buttons_down & (1 << b) != 0)
    }
}

/// The flags macOS puts on a real press of this key, besides modifiers.
fn key_flags(usage: u16) -> u64 {
    match usage {
        // Arrows.
        0x4F..=0x52 => FLAG_FN | FLAG_KEYPAD,
        // F1 to F12; Print Screen, Scroll Lock and Pause (F13 to F15 on a
        // Mac); Insert, Home, Page Up, Delete, End, Page Down; F13 to F24.
        0x3A..=0x4E | 0x68..=0x73 => FLAG_FN,
        // Num Lock (Clear) and the rest of the numeric keypad.
        0x53..=0x63 => FLAG_KEYPAD,
        _ => 0,
    }
}

fn mouse_button_number(which: u8) -> u32 {
    match which {
        button::LEFT => 0,
        button::RIGHT => 1,
        button::MIDDLE => 2,
        button::BACK => 3,
        _ => 4,
    }
}

impl Backend for Injection {
    fn bounds(&self) -> Rect {
        desktop()
    }

    fn pointer(&self) -> Option<(f64, f64)> {
        // SAFETY: an event made from nothing carries the pointer's current
        // position; it is checked, read and released here.
        unsafe {
            let event = CGEventCreate(std::ptr::null_mut());
            if event.is_null() {
                return None;
            }
            let at = CGEventGetLocation(event);
            CFRelease(event as *const c_void);
            Some((at.x, at.y))
        }
    }

    fn scale(&self) -> f64 {
        // macOS already positions the pointer in points.
        1.0
    }

    fn pointer_to(&mut self, x: f64, y: f64, dx: f64, dy: f64) {
        // While a button is held, macOS expects "dragged" events.
        let (kind, number) = match self.held_button() {
            None => (MOUSE_MOVED, 0),
            Some(button::LEFT) => (LEFT_DRAGGED, 0),
            Some(button::RIGHT) => (RIGHT_DRAGGED, 1),
            Some(other) => (OTHER_DRAGGED, mouse_button_number(other)),
        };
        // SAFETY: a null source is allowed; the event is checked and then
        // owned by `post`.
        unsafe {
            let event = CGEventCreateMouseEvent(std::ptr::null_mut(), kind, CGPoint { x, y }, number);
            if !event.is_null() {
                CGEventSetIntegerValueField(event, FIELD_DELTA_X, dx.round() as i64);
                CGEventSetIntegerValueField(event, FIELD_DELTA_Y, dy.round() as i64);
            }
            self.post(event, 0);
        }
    }

    fn button(&mut self, which: u8, down: bool, x: f64, y: f64) {
        if down {
            // The same button again, soon and nearby, is a double click.
            let now = Instant::now();
            let repeat = self.last_click.is_some_and(|(b, at, px, py)| {
                b == which && now.duration_since(at).as_millis() < 500 && (px - x).abs() < 4.0 && (py - y).abs() < 4.0
            });
            self.click_count = if repeat { self.click_count + 1 } else { 1 };
            self.last_click = Some((which, now, x, y));
            self.buttons_down |= 1 << which;
        } else {
            self.buttons_down &= !(1 << which);
        }
        let kind = match (which, down) {
            (button::LEFT, true) => LEFT_DOWN,
            (button::LEFT, false) => LEFT_UP,
            (button::RIGHT, true) => RIGHT_DOWN,
            (button::RIGHT, false) => RIGHT_UP,
            (_, true) => OTHER_DOWN,
            (_, false) => OTHER_UP,
        };
        // SAFETY: as in `pointer_to`.
        unsafe {
            let event = CGEventCreateMouseEvent(std::ptr::null_mut(), kind, CGPoint { x, y }, mouse_button_number(which));
            if !event.is_null() {
                CGEventSetIntegerValueField(event, FIELD_CLICK_STATE, self.click_count);
            }
            self.post(event, 0);
        }
    }

    fn scroll(&mut self, dx: i16, dy: i16) {
        let x = self.wheel_x.add(-(dx as f64) * PIXELS_PER_NOTCH / 120.0);
        let y = self.wheel_y.add(dy as f64 * PIXELS_PER_NOTCH / 120.0);
        if x == 0 && y == 0 {
            return;
        }
        // SAFETY: as in `pointer_to`.
        unsafe {
            let event = CGEventCreateScrollWheelEvent2(std::ptr::null_mut(), SCROLL_UNIT_PIXEL, 2, y, x, 0);
            self.post(event, 0);
        }
    }

    fn key(&mut self, usage: u16, down: bool) {
        let Some(keycode) = keys::to_mac(usage) else { return };
        let modifier = keys::is_modifier(usage);
        if modifier {
            let bit = 1u8 << (usage - 0xE0);
            if down {
                self.modifiers_down |= bit;
            } else {
                self.modifiers_down &= !bit;
            }
            // Left and right of a pair share a flag: it clears only when
            // both are up.
            self.flags = (0..8u16)
                .filter(|bit| self.modifiers_down & (1 << bit) != 0)
                .fold(0, |flags, bit| flags | modifier_flag(0xE0 + bit));
        }
        // SAFETY: as in `pointer_to`.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null_mut(), keycode, down);
            if !event.is_null() && modifier {
                // Applications see modifier keys as flag changes, not as
                // key presses.
                CGEventSetType(event, FLAGS_CHANGED);
            }
            self.post(event, key_flags(usage));
        }
    }
}

// ---- Clipboard ----

pub mod clipboard {
    use super::*;

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        static NSPasteboardTypeString: Ref;
        static NSPasteboardTypePNG: Ref;
        static NSPasteboardTypeTIFF: Ref;
    }

    /// `NSBitmapImageFileTypePNG`.
    const PNG_FILE_TYPE: usize = 4;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Ref;
        fn sel_registerName(name: *const c_char) -> Ref;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> Ref;
        fn objc_autoreleasePoolPop(pool: Ref);
    }

    /// Objective-C messages are sent by calling `objc_msgSend` as if it had
    /// the signature of the method being called. These are the three shapes
    /// used here.
    type Send0 = unsafe extern "C" fn(Ref, Ref) -> Ref;
    type Send1 = unsafe extern "C" fn(Ref, Ref, Ref) -> Ref;
    type Send2 = unsafe extern "C" fn(Ref, Ref, Ref, Ref) -> Ref;

    unsafe fn sel(name: &CStr) -> Ref {
        // SAFETY: `name` is a valid C string.
        unsafe { sel_registerName(name.as_ptr()) }
    }

    unsafe fn send0(target: Ref, selector: &CStr) -> Ref {
        // SAFETY: the caller guarantees `target` responds to `selector`
        // with no arguments and a pointer-sized result.
        unsafe {
            let f: Send0 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(target, sel(selector))
        }
    }

    unsafe fn send1(target: Ref, selector: &CStr, a: Ref) -> Ref {
        // SAFETY: as `send0`, with one pointer argument.
        unsafe {
            let f: Send1 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(target, sel(selector), a)
        }
    }

    unsafe fn send2(target: Ref, selector: &CStr, a: Ref, b: Ref) -> Ref {
        // SAFETY: as `send0`, with two pointer arguments.
        unsafe {
            let f: Send2 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(target, sel(selector), a, b)
        }
    }

    /// Runs `f` with the general pasteboard, inside an autorelease pool so
    /// the temporary objects it creates are freed.
    fn with_pasteboard<R>(f: impl FnOnce(Ref) -> R) -> Option<R> {
        // SAFETY: NSPasteboard and generalPasteboard exist on every macOS
        // version; the pool is popped on the thread that pushed it.
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let class = objc_getClass(c"NSPasteboard".as_ptr());
            let pasteboard = if class.is_null() { class } else { send0(class, c"generalPasteboard") };
            let result = if pasteboard.is_null() { None } else { Some(f(pasteboard)) };
            objc_autoreleasePoolPop(pool);
            result
        }
    }

    /// Changes whenever anything is put on the clipboard.
    pub fn change_count() -> u64 {
        // SAFETY: changeCount takes no arguments and returns an integer the
        // size of a pointer.
        with_pasteboard(|pb| unsafe { send0(pb, c"changeCount") } as usize as u64).unwrap_or(0)
    }

    pub fn read_text() -> Option<String> {
        with_pasteboard(|pb| {
            // SAFETY: stringForType: takes a pasteboard type and returns an
            // NSString or nil; UTF8String returns a C string owned by that
            // NSString, which lives until the pool is popped.
            unsafe {
                let string = send1(pb, c"stringForType:", NSPasteboardTypeString);
                if string.is_null() {
                    return None;
                }
                let utf8 = send0(string, c"UTF8String") as *const c_char;
                if utf8.is_null() {
                    return None;
                }
                Some(CStr::from_ptr(utf8).to_string_lossy().into_owned())
            }
        })
        .flatten()
    }

    pub fn write_text(text: &str) -> bool {
        let Ok(text) = CString::new(text.replace('\0', "")) else { return false };
        with_pasteboard(|pb| {
            // SAFETY: stringWithUTF8String: copies the C string;
            // setString:forType: returns a BOOL in the low byte.
            unsafe {
                let class = objc_getClass(c"NSString".as_ptr());
                if class.is_null() {
                    return false;
                }
                let string = send1(class, c"stringWithUTF8String:", text.as_ptr() as Ref);
                if string.is_null() {
                    return false;
                }
                send0(pb, c"clearContents");
                send2(pb, c"setString:forType:", string, NSPasteboardTypeString) as usize & 0xff != 0
            }
        })
        .unwrap_or(false)
    }

    // ---- Images ----
    //
    // Images cross the network as PNG. macOS screenshots are already PNG;
    // most other things are copied as TIFF, which AppKit converts. No image
    // code is added to the app.

    /// The image on the clipboard as a PNG file, if there is one and it is
    /// no larger than `max` bytes.
    pub fn read_image(max: usize) -> Option<Vec<u8>> {
        with_pasteboard(|pb| {
            // SAFETY: dataForType: returns an NSData or nil.
            // imageRepWithData: returns an image or nil, and
            // representationUsingType:properties: takes an integer and a
            // dictionary and returns an NSData or nil. `bytes` points to
            // `length` bytes that live until the pool is popped, after the
            // copy is made.
            unsafe {
                let mut data = send1(pb, c"dataForType:", NSPasteboardTypePNG);
                if data.is_null() {
                    let tiff = send1(pb, c"dataForType:", NSPasteboardTypeTIFF);
                    let image_class = objc_getClass(c"NSBitmapImageRep".as_ptr());
                    let dictionary_class = objc_getClass(c"NSDictionary".as_ptr());
                    if tiff.is_null() || image_class.is_null() || dictionary_class.is_null() {
                        return None;
                    }
                    let image = send1(image_class, c"imageRepWithData:", tiff);
                    if image.is_null() {
                        return None;
                    }
                    let no_options = send0(dictionary_class, c"dictionary");
                    data = send2(image, c"representationUsingType:properties:", PNG_FILE_TYPE as Ref, no_options);
                    if data.is_null() {
                        return None;
                    }
                }
                let len = send0(data, c"length") as usize;
                let bytes = send0(data, c"bytes") as *const u8;
                if bytes.is_null() || len == 0 || len > max {
                    return None;
                }
                crate::png_file(std::slice::from_raw_parts(bytes, len)).map(<[u8]>::to_vec)
            }
        })
        .flatten()
    }

    /// Puts a PNG file on the clipboard. Returns false, leaving the
    /// clipboard alone, if it is not a picture macOS can decode.
    pub fn write_image(png: &[u8]) -> bool {
        let Some(png) = crate::png_file(png) else { return false };
        with_pasteboard(|pb| {
            // SAFETY: dataWithBytes:length: copies the bytes it is given;
            // imageRepWithData: returns an image or nil; setData:forType:
            // returns a BOOL in the low byte.
            unsafe {
                let data_class = objc_getClass(c"NSData".as_ptr());
                let image_class = objc_getClass(c"NSBitmapImageRep".as_ptr());
                if data_class.is_null() || image_class.is_null() {
                    return false;
                }
                let data = send2(data_class, c"dataWithBytes:length:", png.as_ptr() as Ref, png.len() as Ref);
                if data.is_null() || send1(image_class, c"imageRepWithData:", data).is_null() {
                    return false;
                }
                send0(pb, c"clearContents");
                send2(pb, c"setData:forType:", data, NSPasteboardTypePNG) as usize & 0xff != 0
            }
        })
        .unwrap_or(false)
    }
}
