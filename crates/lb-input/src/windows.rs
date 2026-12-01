//! Windows: low-level hooks for capture, `SendInput` for injection.
//!
//! Both are ordinary user-mode APIs. The hooks live on one thread of this
//! process and Windows removes them when that thread or the process ends, so
//! nothing can be left installed.
//!
//! What is hooked, and when:
//!
//! * Nothing, until [`Capture::watch`] is given an edge.
//! * While watching: the mouse hook only (to see the pointer pushed across
//!   the edge) and two `RegisterHotKey` hotkeys. The keyboard is not hooked.
//! * While capturing: the mouse hook and the keyboard hook, both swallowing
//!   what they see and passing it on, and a window of a few pixels under the
//!   parked pointer that hides it.
//!
//! Events this process injects are marked and ignored by its own hooks.
//! A machine that is only being controlled installs no hooks at all.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use lb_proto::{button, Edge};

use crate::{keys, Backend, CaptureEvent, Carry, InputEvent, KeyAction, KeyFilter, Rect};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    private: u32,
}

#[repr(C)]
struct MouseHookInfo {
    pt: Point,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
struct KeyHookInfo {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeyInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
union InputUnion {
    mouse: MouseInput,
    key: KeyInput,
}

#[repr(C)]
struct Input {
    kind: u32,
    data: InputUnion,
}

type HookProc = unsafe extern "system" fn(code: i32, wparam: usize, lparam: isize) -> isize;
type WindowProc = unsafe extern "system" fn(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize;

#[repr(C)]
struct WindowClass {
    style: u32,
    window_proc: WindowProc,
    class_extra: i32,
    window_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
}

#[link(name = "user32")]
extern "system" {
    fn SetWindowsHookExW(id: i32, proc: HookProc, module: isize, thread: u32) -> isize;
    fn UnhookWindowsHookEx(hook: isize) -> i32;
    fn CallNextHookEx(hook: isize, code: i32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn RegisterClassW(class: *const WindowClass) -> u16;
    #[allow(clippy::too_many_arguments)]
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn DefWindowProcW(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize;
    fn SetLayeredWindowAttributes(hwnd: isize, colour_key: u32, alpha: u8, flags: u32) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, width: i32, height: i32, flags: u32) -> i32;
    fn SetCursor(cursor: isize) -> isize;
    fn PostThreadMessageW(thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn RegisterHotKey(hwnd: isize, id: i32, modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetAsyncKeyState(vk: i32) -> i16;
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
    fn GetDpiForSystem() -> u32;
    fn SetProcessDpiAwarenessContext(context: isize) -> i32;
    fn OpenClipboard(owner: isize) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> isize;
    fn SetClipboardData(format: u32, handle: isize) -> isize;
    fn GetClipboardSequenceNumber() -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    fn GlobalLock(handle: isize) -> *mut c_void;
    fn GlobalUnlock(handle: isize) -> i32;
    fn GlobalSize(handle: isize) -> usize;
    fn GlobalFree(handle: isize) -> isize;
}

const WH_KEYBOARD_LL: i32 = 13;
const WH_MOUSE_LL: i32 = 14;

const WM_SETCURSOR: u32 = 0x0020;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const MA_NOACTIVATE: isize = 3;

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const LWA_ALPHA: u32 = 0x2;
const HWND_TOPMOST: isize = -1;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;

const WM_KEYDOWN: usize = 0x0100;
const WM_SYSKEYDOWN: usize = 0x0104;
const WM_MOUSEMOVE: usize = 0x0200;
const WM_LBUTTONDOWN: usize = 0x0201;
const WM_LBUTTONUP: usize = 0x0202;
const WM_RBUTTONDOWN: usize = 0x0204;
const WM_RBUTTONUP: usize = 0x0205;
const WM_MBUTTONDOWN: usize = 0x0207;
const WM_MBUTTONUP: usize = 0x0208;
const WM_MOUSEWHEEL: usize = 0x020A;
const WM_XBUTTONDOWN: usize = 0x020B;
const WM_XBUTTONUP: usize = 0x020C;
const WM_MOUSEHWHEEL: usize = 0x020E;
const WM_HOTKEY: u32 = 0x0312;
const WM_APP: u32 = 0x8000;

const CMD_WATCH: u32 = WM_APP + 1;
const CMD_GRAB: u32 = WM_APP + 2;
const CMD_RELEASE: u32 = WM_APP + 3;
const CMD_QUIT: u32 = WM_APP + 4;

const LLKHF_EXTENDED: u32 = 0x01;
const LLKHF_UP: u32 = 0x80;

const HOTKEY_SWITCH: i32 = 1;
const HOTKEY_PANIC: i32 = 2;
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_NOREPEAT: u32 = 0x4000;

const VK_LBUTTON: i32 = 0x01;
const VK_RBUTTON: i32 = 0x02;
const VK_MBUTTON: i32 = 0x04;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;
const VK_PAUSE: u16 = 0x13;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_NUMLOCK: u16 = 0x90;

const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const MOUSEEVENTF_MOVE: u32 = 0x0001;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
const MOUSEEVENTF_XDOWN: u32 = 0x0080;
const MOUSEEVENTF_XUP: u32 = 0x0100;
const MOUSEEVENTF_WHEEL: u32 = 0x0800;
const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_SCANCODE: u32 = 0x0008;

const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

/// Stamped on every event this process injects ("LBRG"), so its own hooks
/// can tell them from the user's.
const INJECTED_BY_US: usize = 0x4C42_5247;

/// How far inside the edge the pointer is put when control comes back.
const RETURN_INSET: i32 = 3;

/// Makes screen coordinates mean real pixels on every monitor. Without it
/// Windows reports scaled, approximate positions to the process. Harmless
/// if the application manifest has already said the same.
pub fn init() {
    const PER_MONITOR_AWARE_V2: isize = -4;
    // SAFETY: takes a constant and affects only this process.
    unsafe {
        SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2);
    }
}

/// The whole desktop across all monitors, in pixels.
fn desktop() -> Rect {
    // SAFETY: no arguments beyond constants; reads system state.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    Rect { left: x as f64, top: y as f64, right: (x + w.max(1)) as f64, bottom: (y + h.max(1)) as f64 }
}

/// Pixels per point at the system's scaling setting.
fn pixels_per_point() -> f64 {
    // SAFETY: no arguments.
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f64 / 96.0
    }
}

fn is_down(vk: i32) -> bool {
    // SAFETY: reads the state of one key.
    unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 }
}

// ---- Capture ----

/// Everything the hook procedures need. They are plain functions with no
/// argument of ours, so it lives in a thread-local on the hook thread, which
/// is also the only thread that ever runs them.
struct Hooks {
    sink: Box<dyn Fn(CaptureEvent)>,
    edge: Option<Edge>,
    capturing: bool,
    /// Where the pointer stays while its motion is being swallowed.
    park: Point,
    /// The window that hides the parked pointer, or 0. See [`COVER_SIZE`].
    cover: isize,
    scale: f64,
    carry_x: Carry,
    carry_y: Carry,
    keys: KeyFilter,
    mouse_hook: isize,
    key_hook: isize,
    hotkeys: bool,
}

thread_local! {
    static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

/// Watches for the pointer crossing an edge and captures input.
pub struct Capture {
    thread: u32,
    join: Option<JoinHandle<()>>,
}

impl Capture {
    /// Starts the hook thread with nothing hooked.
    pub fn start(sink: impl Fn(CaptureEvent) + Send + 'static) -> Result<Capture, String> {
        let (ready, started) = mpsc::channel();
        let join = thread::Builder::new()
            .name("lanbridge-hooks".into())
            .spawn(move || hook_thread(Box::new(sink), ready))
            .map_err(|e| e.to_string())?;
        let thread = started.recv().map_err(|_| "the input thread did not start".to_string())?;
        Ok(Capture { thread, join: Some(join) })
    }

    fn post(&self, message: u32, wparam: usize) {
        // SAFETY: posts a message to a thread this value owns.
        unsafe {
            PostThreadMessageW(self.thread, message, wparam, 0);
        }
    }

    /// Watches `edge` for the pointer being pushed across it and enables the
    /// hotkeys, or with `None` removes every hook and hotkey.
    pub fn watch(&self, edge: Option<Edge>) {
        self.post(CMD_WATCH, edge.map_or(0, |e| e as usize + 1));
    }

    /// Starts capturing now, as for the switch hotkey.
    pub fn grab(&self) {
        self.post(CMD_GRAB, 0);
    }

    /// Stops capturing. With a position, the pointer reappears that far
    /// along the watched edge; without, where it was when capturing began.
    pub fn release(&self, at: Option<u16>) {
        self.post(CMD_RELEASE, at.map_or(0, |pos| pos as usize + 1));
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.post(CMD_QUIT, 0);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn hook_thread(sink: Box<dyn Fn(CaptureEvent)>, ready: mpsc::Sender<u32>) {
    // SAFETY: an all-zero Msg is a valid value for the API to fill in.
    let mut msg: Msg = unsafe { std::mem::zeroed() };
    // SAFETY: `msg` is valid for writes. Peeking once makes Windows create
    // this thread's message queue, so messages posted from now on arrive.
    unsafe {
        PeekMessageW(&mut msg, 0, WM_APP, WM_APP, 0);
    }
    register_cover_class();
    HOOKS.with(|h| {
        *h.borrow_mut() = Some(Hooks {
            sink,
            edge: None,
            capturing: false,
            park: Point::default(),
            cover: 0,
            scale: 1.0,
            carry_x: Carry::default(),
            carry_y: Carry::default(),
            keys: KeyFilter::default(),
            mouse_hook: 0,
            key_hook: 0,
            hotkeys: false,
        });
    });
    // SAFETY: no arguments.
    let _ = ready.send(unsafe { GetCurrentThreadId() });

    // The hook procedures run inside GetMessageW, on this thread.
    // SAFETY: `msg` is valid for writes for the whole loop.
    while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {
        match msg.message {
            CMD_WATCH => with_hooks(|h| {
                let edge = match msg.wparam {
                    1 => Some(Edge::Left),
                    2 => Some(Edge::Right),
                    3 => Some(Edge::Top),
                    4 => Some(Edge::Bottom),
                    _ => None,
                };
                h.watch(edge);
            }),
            CMD_GRAB => with_hooks(|h| {
                if h.edge.is_some() && !h.capturing {
                    h.begin_capture(true);
                }
            }),
            CMD_RELEASE => with_hooks(|h| h.end_capture(msg.wparam.checked_sub(1).map(|pos| pos as u16))),
            CMD_QUIT => break,
            WM_HOTKEY => with_hooks(|h| match msg.wparam as i32 {
                HOTKEY_SWITCH => (h.sink)(CaptureEvent::SwitchHotkey),
                HOTKEY_PANIC => (h.sink)(CaptureEvent::PanicHotkey),
                _ => {}
            }),
            // Messages for the cover window go to its window procedure.
            _ if msg.hwnd != 0 => {
                // SAFETY: `msg` was filled in by GetMessageW.
                unsafe {
                    DispatchMessageW(&msg);
                }
            }
            _ => {}
        }
    }
    with_hooks(|h| h.watch(None));
    HOOKS.with(|h| *h.borrow_mut() = None);
}

fn with_hooks<R: Default>(f: impl FnOnce(&mut Hooks) -> R) -> R {
    HOOKS.with(|h| match h.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f).unwrap_or_default(),
        // Only possible if Windows re-entered a hook; let the event through.
        Err(_) => R::default(),
    })
}

impl Hooks {
    fn watch(&mut self, edge: Option<Edge>) {
        if edge.is_none() && self.capturing {
            self.end_capture(None);
        }
        self.edge = edge;
        // SAFETY: the hook procedures are valid for the life of the process
        // and the handles passed to the removal calls came from the matching
        // install calls on this thread.
        unsafe {
            if edge.is_some() {
                if self.mouse_hook == 0 {
                    self.mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, mouse_proc, GetModuleHandleW(std::ptr::null()), 0);
                }
                if !self.hotkeys {
                    let mods = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
                    RegisterHotKey(0, HOTKEY_SWITCH, mods, VK_SPACE);
                    RegisterHotKey(0, HOTKEY_PANIC, mods, VK_ESCAPE);
                    self.hotkeys = true;
                }
            } else {
                if self.mouse_hook != 0 {
                    UnhookWindowsHookEx(self.mouse_hook);
                    self.mouse_hook = 0;
                }
                if self.hotkeys {
                    UnregisterHotKey(0, HOTKEY_SWITCH);
                    UnregisterHotKey(0, HOTKEY_PANIC);
                    self.hotkeys = false;
                }
            }
        }
    }

    /// `by_hotkey`: the switch hotkey's keys are still physically down.
    fn begin_capture(&mut self, by_hotkey: bool) {
        // SAFETY: `park` is valid for writes; the hook procedure is valid
        // for the life of the process.
        unsafe {
            GetCursorPos(&mut self.park);
            if self.key_hook == 0 {
                self.key_hook = SetWindowsHookExW(WH_KEYBOARD_LL, key_proc, GetModuleHandleW(std::ptr::null()), 0);
            }
        }
        self.hide_pointer();
        self.scale = pixels_per_point();
        self.carry_x.reset();
        self.carry_y.reset();
        self.keys.begin(is_down(VK_CONTROL), is_down(VK_MENU), is_down(VK_SHIFT), by_hotkey);
        self.capturing = true;
    }

    fn end_capture(&mut self, at: Option<u16>) {
        if !self.capturing {
            return;
        }
        self.capturing = false;
        self.keys.end();
        // SAFETY: the handle came from SetWindowsHookExW on this thread.
        unsafe {
            if self.key_hook != 0 {
                UnhookWindowsHookEx(self.key_hook);
                self.key_hook = 0;
            }
        }
        if let (Some(pos), Some(edge)) = (at, self.edge) {
            let (x, y) = desktop().point_on(edge, pos, RETURN_INSET as f64);
            // SAFETY: moves the pointer; no memory is involved.
            unsafe {
                SetCursorPos(x.round() as i32, y.round() as i32);
            }
        }
        // After the move, so the pointer does not flash where it was parked.
        self.show_pointer();
    }

    /// Hides the pointer where it is parked, by putting the cover window
    /// under it.
    fn hide_pointer(&mut self) {
        if self.cover != 0 {
            return;
        }
        let class = cover_class();
        let (x, y) = (self.park.x - COVER_SIZE / 2, self.park.y - COVER_SIZE / 2);
        // SAFETY: the class name is NUL-terminated and outlives the calls;
        // the window is created, shown and later destroyed on this thread.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                x,
                y,
                COVER_SIZE,
                COVER_SIZE,
                0,
                0,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            );
            if hwnd == 0 {
                // The pointer stays visible, which is harmless.
                return;
            }
            SetLayeredWindowAttributes(hwnd, 0, COVER_ALPHA, LWA_ALPHA);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            self.cover = hwnd;
        }
    }

    fn show_pointer(&mut self) {
        if self.cover != 0 {
            // SAFETY: the handle came from CreateWindowExW on this thread.
            unsafe {
                DestroyWindow(self.cover);
            }
            self.cover = 0;
        }
    }

    /// Returns true if the event must be swallowed.
    fn on_mouse(&mut self, message: usize, info: &MouseHookInfo) -> bool {
        if !self.capturing {
            let Some(edge) = self.edge else { return false };
            if message != WM_MOUSEMOVE {
                return false;
            }
            let bounds = desktop();
            let (x, y) = (info.pt.x as f64, info.pt.y as f64);
            // The hook is told where the pointer is trying to go, which is
            // off the desktop when it is pushed against the edge. A drag in
            // progress stays on this machine.
            if !bounds.is_past(edge, x, y) || is_down(VK_LBUTTON) || is_down(VK_RBUTTON) || is_down(VK_MBUTTON) {
                return false;
            }
            self.begin_capture(false);
            (self.sink)(CaptureEvent::Crossed { pos: bounds.fraction_along(edge, x, y) });
            return true;
        }

        let event = match message {
            WM_MOUSEMOVE => {
                // The report says where the pointer would go; the pointer
                // itself stays put because the event is swallowed, so the
                // difference is the motion. The current position is read
                // each time rather than remembered, in case something else
                // moves the pointer meanwhile.
                let mut at = self.park;
                // SAFETY: `at` is valid for writes.
                unsafe {
                    GetCursorPos(&mut at);
                }
                let dx = self.carry_x.add((info.pt.x - at.x) as f64 / self.scale);
                let dy = self.carry_y.add((info.pt.y - at.y) as f64 / self.scale);
                if dx == 0 && dy == 0 {
                    return true;
                }
                InputEvent::MouseMove { dx: clamp_i16(dx), dy: clamp_i16(dy) }
            }
            WM_LBUTTONDOWN => InputEvent::MouseButton { button: button::LEFT, down: true },
            WM_LBUTTONUP => InputEvent::MouseButton { button: button::LEFT, down: false },
            WM_RBUTTONDOWN => InputEvent::MouseButton { button: button::RIGHT, down: true },
            WM_RBUTTONUP => InputEvent::MouseButton { button: button::RIGHT, down: false },
            WM_MBUTTONDOWN => InputEvent::MouseButton { button: button::MIDDLE, down: true },
            WM_MBUTTONUP => InputEvent::MouseButton { button: button::MIDDLE, down: false },
            WM_XBUTTONDOWN | WM_XBUTTONUP => InputEvent::MouseButton {
                button: if info.mouse_data >> 16 == 2 { button::FORWARD } else { button::BACK },
                down: message == WM_XBUTTONDOWN,
            },
            // The high half of mouse_data is the signed wheel distance.
            WM_MOUSEWHEEL => InputEvent::Scroll { dx: 0, dy: (info.mouse_data >> 16) as u16 as i16 },
            WM_MOUSEHWHEEL => InputEvent::Scroll { dx: (info.mouse_data >> 16) as u16 as i16, dy: 0 },
            _ => return true,
        };
        (self.sink)(CaptureEvent::Input(event));
        true
    }

    /// Returns true if the event must be swallowed.
    fn on_key(&mut self, message: usize, info: &KeyHookInfo) -> bool {
        let Some(usage) = keys::from_windows(info.scan_code, info.flags & LLKHF_EXTENDED != 0) else {
            // A key this table does not know stays with this machine.
            return false;
        };
        let down = info.flags & LLKHF_UP == 0 && (message == WM_KEYDOWN || message == WM_SYSKEYDOWN);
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
                // Hand the keyboard and mouse back before telling anyone, so
                // this works even if the rest of the app is stuck.
                self.end_capture(None);
                (self.sink)(CaptureEvent::PanicHotkey);
                true
            }
        }
    }
}

fn clamp_i16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

// ---- Hiding the parked pointer ----
//
// Windows has no call that hides the pointer for the whole desktop. What it
// shows is chosen by the window the pointer is over, so while capturing, a
// window of a few pixels sits under the parked pointer and chooses "none".
// It is all but transparent, never takes the focus, has no taskbar button,
// and exists only while the other machine is being controlled.

/// Width and height of the cover window, in pixels, centred on the pointer.
/// More than the one pixel that matters, in case something nudges the
/// pointer a little while it is parked.
const COVER_SIZE: i32 = 32;

/// Out of 255. Not zero, because Windows lets the mouse pass straight
/// through a fully transparent window and the pointer would come back.
const COVER_ALPHA: u8 = 1;

fn cover_class() -> Vec<u16> {
    "LanBridgePointerCover".encode_utf16().chain(Some(0)).collect()
}

/// Registers the cover window's class. Called once per hook thread; a second
/// registration in the same process fails, which changes nothing.
fn register_cover_class() {
    let name = cover_class();
    // SAFETY: the structure and the name it points to are valid for the
    // call, and the window procedure is valid for the life of the process.
    unsafe {
        RegisterClassW(&WindowClass {
            style: 0,
            window_proc: cover_proc,
            class_extra: 0,
            window_extra: 0,
            instance: GetModuleHandleW(std::ptr::null()),
            icon: 0,
            cursor: 0,
            background: 0,
            menu_name: std::ptr::null(),
            class_name: name.as_ptr(),
        });
    }
}

unsafe extern "system" fn cover_proc(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize {
    match message {
        WM_SETCURSOR => {
            // SAFETY: a null handle means "no pointer".
            unsafe {
                SetCursor(0);
            }
            1
        }
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        // SAFETY: passing the unmodified arguments on is always valid.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 {
        // SAFETY: for a low-level mouse hook with code >= 0, lparam points
        // to a MSLLHOOKSTRUCT that is valid for the duration of the call.
        let info = unsafe { &*(lparam as *const MouseHookInfo) };
        if info.extra_info != INJECTED_BY_US && with_hooks(|h| h.on_mouse(wparam, info)) {
            return 1;
        }
    }
    // SAFETY: passing the unmodified arguments on is always valid.
    unsafe { CallNextHookEx(0, code, wparam, lparam) }
}

unsafe extern "system" fn key_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 {
        // SAFETY: for a low-level keyboard hook with code >= 0, lparam
        // points to a KBDLLHOOKSTRUCT valid for the duration of the call.
        let info = unsafe { &*(lparam as *const KeyHookInfo) };
        if info.extra_info != INJECTED_BY_US && with_hooks(|h| h.on_key(wparam, info)) {
            return 1;
        }
    }
    // SAFETY: passing the unmodified arguments on is always valid.
    unsafe { CallNextHookEx(0, code, wparam, lparam) }
}

// ---- Injection ----

/// Replays input with `SendInput`.
pub struct Injection {
    wheel_x: Carry,
    wheel_y: Carry,
}

impl Injection {
    pub fn new() -> Self {
        Injection { wheel_x: Carry::default(), wheel_y: Carry::default() }
    }
}

fn send_mouse(dx: i32, dy: i32, data: u32, flags: u32) {
    let input = Input {
        kind: INPUT_MOUSE,
        data: InputUnion {
            mouse: MouseInput { dx, dy, mouse_data: data, flags, time: 0, extra_info: INJECTED_BY_US },
        },
    };
    // SAFETY: one fully initialised INPUT of the size given.
    unsafe {
        SendInput(1, &input, std::mem::size_of::<Input>() as i32);
    }
}

fn send_key(vk: u16, scan: u16, flags: u32) {
    let input = Input {
        kind: INPUT_KEYBOARD,
        data: InputUnion { key: KeyInput { vk, scan, flags, time: 0, extra_info: INJECTED_BY_US } },
    };
    // SAFETY: one fully initialised INPUT of the size given.
    unsafe {
        SendInput(1, &input, std::mem::size_of::<Input>() as i32);
    }
}

impl Backend for Injection {
    fn bounds(&self) -> Rect {
        desktop()
    }

    fn scale(&self) -> f64 {
        pixels_per_point()
    }

    fn pointer_to(&mut self, x: f64, y: f64, _dx: f64, _dy: f64) {
        // Absolute positions are given as 0..=65535 across the desktop.
        let b = desktop();
        let nx = ((x - b.left) * 65535.0 / (b.right - b.left - 1.0).max(1.0)).round() as i32;
        let ny = ((y - b.top) * 65535.0 / (b.bottom - b.top - 1.0).max(1.0)).round() as i32;
        send_mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    }

    fn button(&mut self, which: u8, down: bool, _x: f64, _y: f64) {
        let (flags, data) = match (which, down) {
            (button::LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (button::LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
            (button::RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (button::RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (button::MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (button::MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (button::BACK, true) => (MOUSEEVENTF_XDOWN, 1),
            (button::BACK, false) => (MOUSEEVENTF_XUP, 1),
            (button::FORWARD, true) => (MOUSEEVENTF_XDOWN, 2),
            (button::FORWARD, false) => (MOUSEEVENTF_XUP, 2),
            _ => return,
        };
        send_mouse(0, 0, data, flags);
    }

    fn scroll(&mut self, dx: i16, dy: i16) {
        // Already in Windows' own unit, 1/120 of a notch.
        let (dx, dy) = (self.wheel_x.add(dx as f64), self.wheel_y.add(dy as f64));
        if dy != 0 {
            send_mouse(0, 0, dy as u32, MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            send_mouse(0, 0, dx as u32, MOUSEEVENTF_HWHEEL);
        }
    }

    fn key(&mut self, usage: u16, down: bool) {
        let up = if down { 0 } else { KEYEVENTF_KEYUP };
        // Pause and Num Lock share a scan code and only differ in ways
        // SendInput cannot express, so they go by virtual key instead.
        match usage {
            keys::PAUSE => return send_key(VK_PAUSE, 0, up),
            keys::NUM_LOCK => return send_key(VK_NUMLOCK, 0, up),
            _ => {}
        }
        if let Some((scan, extended)) = keys::to_windows(usage) {
            let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
            send_key(0, scan, KEYEVENTF_SCANCODE | ext | up);
        }
    }
}

// ---- Clipboard ----

pub mod clipboard {
    use super::*;

    /// Changes whenever anything is put on the clipboard.
    pub fn change_count() -> u64 {
        // SAFETY: no arguments.
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    /// Another program may hold the clipboard open for a moment.
    fn open() -> bool {
        for _ in 0..10 {
            // SAFETY: opening with no owner window is allowed.
            if unsafe { OpenClipboard(0) } != 0 {
                return true;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    pub fn read_text() -> Option<String> {
        if !open() {
            return None;
        }
        // SAFETY: the clipboard is open. The handle belongs to the clipboard
        // and stays valid until it is closed; it is locked while read, and
        // reading stops at the terminator or the end of the allocation.
        let text = unsafe {
            let handle = GetClipboardData(CF_UNICODETEXT);
            let mut text = None;
            if handle != 0 {
                let data = GlobalLock(handle) as *const u16;
                if !data.is_null() {
                    let max = GlobalSize(handle) / 2;
                    let mut len = 0;
                    while len < max && *data.add(len) != 0 {
                        len += 1;
                    }
                    text = Some(String::from_utf16_lossy(std::slice::from_raw_parts(data, len)));
                    GlobalUnlock(handle);
                }
            }
            CloseClipboard();
            text
        };
        text
    }

    pub fn write_text(text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().filter(|c| *c != 0).chain(std::iter::once(0)).collect();
        // SAFETY: the allocation is as large as the data copied into it. If
        // the clipboard takes the handle it owns it from then on; otherwise
        // it is freed here.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if handle == 0 {
                return false;
            }
            let data = GlobalLock(handle) as *mut u16;
            if data.is_null() {
                GlobalFree(handle);
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
            GlobalUnlock(handle);
            if !open() {
                GlobalFree(handle);
                return false;
            }
            EmptyClipboard();
            let taken = SetClipboardData(CF_UNICODETEXT, handle) != 0;
            CloseClipboard();
            if !taken {
                GlobalFree(handle);
            }
            taken
        }
    }
}
