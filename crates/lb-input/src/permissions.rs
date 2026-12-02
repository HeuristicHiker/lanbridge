//! The two macOS privacy permissions input sharing depends on.
//!
//! * **Accessibility** lets the app post keyboard and mouse events (being
//!   controlled) and run an event tap that can swallow them (controlling).
//! * **Input Monitoring** lets the app observe keyboard events from other
//!   apps at all.
//!
//! macOS grants these per app in System Settings; an app can only ask and
//! check. Windows has no equivalent, so there everything reports as granted.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    /// False on systems that have no such permissions.
    pub required: bool,
    pub accessibility: bool,
    pub input_monitoring: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Accessibility,
    InputMonitoring,
}

impl Permission {
    /// The permission the UI refers to by this name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "accessibility" => Some(Permission::Accessibility),
            "inputMonitoring" => Some(Permission::InputMonitoring),
            _ => None,
        }
    }
}

/// Current state, cheap enough to poll.
pub fn check() -> Permissions {
    imp::check()
}

/// Asks macOS for the permission. The first call shows the system prompt and
/// adds the app to the list in System Settings; later calls do nothing
/// visible, which is why the UI also offers [`open_settings`].
pub fn request(permission: Permission) {
    imp::request(permission)
}

/// Opens the matching pane of System Settings.
pub fn open_settings(permission: Permission) {
    imp::open_settings(permission)
}

/// Whether this process is running as administrator on Windows, where it
/// decides which windows another machine's input can reach: Windows does
/// not let a normal program send input to an administrator's window.
/// `None` on systems where the question does not arise, or if Windows
/// would not say.
pub fn elevated() -> Option<bool> {
    elevation::get()
}

#[cfg(target_os = "windows")]
mod elevation {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(token: isize, class: i32, info: *mut u32, len: u32, returned: *mut u32) -> i32;
    }

    const TOKEN_QUERY: u32 = 0x0008;
    /// The class of token information that is one number: elevated or not.
    const TOKEN_ELEVATION: i32 = 20;

    pub fn get() -> Option<bool> {
        // SAFETY: the pseudo-handle for this process needs no closing; the
        // token handle is closed here; the buffer is the four bytes asked for.
        unsafe {
            let mut token = 0isize;
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let (mut elevated, mut returned) = (0u32, 0u32);
            let ok = GetTokenInformation(token, TOKEN_ELEVATION, &mut elevated, 4, &mut returned) != 0;
            CloseHandle(token);
            ok.then_some(elevated != 0)
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod elevation {
    pub fn get() -> Option<bool> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Permission, Permissions};
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;

    /// Stand-in for the callback tables CoreFoundation exports; only their
    /// addresses are used.
    #[repr(C)]
    struct Opaque {
        _private: [u8; 0],
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
        static kAXTrustedCheckOptionPrompt: CFTypeRef;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
        fn CGRequestListenEventAccess() -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: Opaque;
        static kCFTypeDictionaryValueCallBacks: Opaque;
        fn CFDictionaryCreate(
            allocator: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            count: isize,
            key_callbacks: *const Opaque,
            value_callbacks: *const Opaque,
        ) -> CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
    }

    pub fn check() -> Permissions {
        // SAFETY: both functions take no arguments and only read process state.
        unsafe {
            Permissions {
                required: true,
                accessibility: AXIsProcessTrusted() != 0,
                input_monitoring: CGPreflightListenEventAccess(),
            }
        }
    }

    pub fn request(permission: Permission) {
        match permission {
            Permission::Accessibility => {
                // SAFETY: the dictionary holds one key and one value, both
                // CoreFoundation constants that outlive it, and is released
                // after the call that reads it.
                unsafe {
                    let keys = [kAXTrustedCheckOptionPrompt];
                    let values = [kCFBooleanTrue];
                    let options = CFDictionaryCreate(
                        std::ptr::null(),
                        keys.as_ptr(),
                        values.as_ptr(),
                        1,
                        &kCFTypeDictionaryKeyCallBacks,
                        &kCFTypeDictionaryValueCallBacks,
                    );
                    AXIsProcessTrustedWithOptions(options);
                    if !options.is_null() {
                        CFRelease(options);
                    }
                }
            }
            Permission::InputMonitoring => {
                // SAFETY: no arguments; shows the system prompt at most once.
                unsafe {
                    CGRequestListenEventAccess();
                }
            }
        }
    }

    pub fn open_settings(permission: Permission) {
        let pane = match permission {
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::InputMonitoring => "Privacy_ListenEvent",
        };
        let _ = std::process::Command::new("open")
            .arg(format!("x-apple.systempreferences:com.apple.preference.security?{pane}"))
            .spawn();
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{Permission, Permissions};

    pub fn check() -> Permissions {
        Permissions { required: false, accessibility: true, input_monitoring: true }
    }

    pub fn request(_: Permission) {}

    pub fn open_settings(_: Permission) {}
}
