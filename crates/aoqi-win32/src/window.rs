//! Window inspection, responsiveness probing, DWM appearance customization,
//! DPI awareness, and native message box helpers.

use std::io;

/// Responsiveness status of a process's visible top-level window(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Responsiveness {
    NoWindow,
    Responsive,
    Hung,
}

#[cfg(windows)]
struct ResponsivenessCtx {
    pid: u32,
    found: bool,
    responsive: bool,
}

#[cfg(windows)]
unsafe extern "system" fn enum_responsiveness_proc(
    hwnd: crate::ffi::HWND,
    lparam: crate::ffi::LPARAM,
) -> crate::ffi::BOOL {
    use crate::ffi::{
        GetWindowThreadProcessId, IsWindowVisible, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
        SMTO_BLOCK, WM_NULL,
    };

    let ctx = &mut *(lparam as *mut ResponsivenessCtx);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.pid && IsWindowVisible(hwnd) != 0 {
        ctx.found = true;
        let mut result: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_BLOCK | SMTO_ABORTIFHUNG,
            900,
            &mut result,
        );
        if ok == 0 {
            ctx.responsive = false;
            return 0;
        }
    }
    1
}

/// Probes visible top-level windows owned by `pid` with `WM_NULL`.
/// A window that fails to pump messages within the timeout is reported as `Hung`.
pub fn process_responsiveness(pid: u32) -> Responsiveness {
    #[cfg(windows)]
    {
        if pid == 0 {
            return Responsiveness::NoWindow;
        }
        let mut ctx = ResponsivenessCtx {
            pid,
            found: false,
            responsive: true,
        };
        unsafe {
            crate::ffi::EnumWindows(
                Some(enum_responsiveness_proc),
                &mut ctx as *mut ResponsivenessCtx as crate::ffi::LPARAM,
            );
        }
        if !ctx.found {
            Responsiveness::NoWindow
        } else if ctx.responsive {
            Responsiveness::Responsive
        } else {
            Responsiveness::Hung
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Responsiveness::NoWindow
    }
}

/// Enables DPI awareness for the current process, preferring Per-Monitor V2 on
/// Windows 10 1703+ / Windows 11 and falling back to `SetProcessDPIAware`.
pub fn set_process_dpi_aware() {
    #[cfg(windows)]
    {
        use crate::ffi::{
            wide_str, GetModuleHandleW, GetProcAddress, SetProcessDPIAware, BOOL,
        };

        const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
        type SetProcessDpiAwarenessContextFn = unsafe extern "system" fn(isize) -> BOOL;

        let user32 = wide_str("user32.dll");
        let module = unsafe { GetModuleHandleW(user32.as_ptr()) };
        if !module.is_null() {
            let symbol = unsafe {
                GetProcAddress(module, b"SetProcessDpiAwarenessContext\0".as_ptr())
            };
            if !symbol.is_null() {
                let func: SetProcessDpiAwarenessContextFn = unsafe { std::mem::transmute(symbol) };
                if unsafe { func(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } != 0 {
                    return;
                }
            }
        }
        unsafe {
            SetProcessDPIAware();
        }
    }
}

/// Toggles the always-on-top z-order of a window without moving, resizing, or
/// activating it.
pub fn set_window_topmost(hwnd: isize, topmost: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::ffi::{
            last_error, SetWindowPos, HWND, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE,
        };

        if hwnd == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "window handle is null",
            ));
        }
        let insert_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let ok = unsafe {
            SetWindowPos(
                hwnd as HWND,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, topmost);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "set_window_topmost is only supported on Windows",
        ))
    }
}

/// Enables or disables the immersive dark title bar via `DwmSetWindowAttribute`,
/// trying attribute 20 (Windows 10 20H1+ / Windows 11) and falling back to
/// attribute 19 (earlier Windows 10 builds).
pub fn set_dark_titlebar(hwnd: isize, dark: bool) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{
            DwmSetWindowAttribute, BOOL, DWMWA_USE_IMMERSIVE_DARK_MODE,
            DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1, HWND,
        };

        if hwnd == 0 {
            return false;
        }
        let enabled: BOOL = if dark { 1 } else { 0 };
        let ptr = (&enabled as *const BOOL).cast::<c_void>();
        let size = size_of::<BOOL>() as u32;

        let hr = unsafe {
            DwmSetWindowAttribute(hwnd as HWND, DWMWA_USE_IMMERSIVE_DARK_MODE, ptr, size)
        };
        if hr >= 0 {
            return true;
        }

        let hr_legacy = unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                ptr,
                size,
            )
        };
        hr_legacy >= 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, dark);
        false
    }
}

/// Requests Windows 11 rounded window corners (`DWMWCP_ROUND`) via DWM attribute 33.
/// Harmlessly returns `false` on Windows 10 and non-Windows platforms.
pub fn set_window_rounded_corners(hwnd: isize) -> bool {
    set_window_corners(hwnd, true)
}

/// Switches Windows 11 window corner preference between `DWMWCP_ROUND` (windowed)
/// and `DWMWCP_DONOTROUND` (edge-to-edge 1080P borderless fullscreen cinema).
pub fn set_window_corners(hwnd: isize, rounded: bool) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{
            DwmSetWindowAttribute, DWMWCP_DONOTROUND, DWMWCP_ROUND,
            DWMWA_WINDOW_CORNER_PREFERENCE, HWND,
        };

        if hwnd == 0 {
            return false;
        }
        let preference: u32 = if rounded {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let hr = unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&preference as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
        };
        hr >= 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, rounded);
        false
    }
}

/// Sets the Windows 11 1px DWM window border color (`DWMWA_BORDER_COLOR = 34`,
/// `0x00BBGGRR` COLORREF) to match the active UI theme seamlessly.
pub fn set_window_border_color(hwnd: isize, r: u8, g: u8, b: u8) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, HWND};

        if hwnd == 0 {
            return false;
        }
        let colorref: u32 = u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
        let hr = unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_BORDER_COLOR,
                (&colorref as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
        };
        hr >= 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, r, g, b);
        false
    }
}

/// Suppresses the Windows 11 1px outer DWM window border (`DWMWA_COLOR_NONE = 0xFFFFFFFE`)
/// so the game viewport sits edge-to-edge without any colored side/bottom halo.
pub fn set_window_border_none(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, HWND};

        if hwnd == 0 {
            return false;
        }
        const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
        let hr = unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_BORDER_COLOR,
                (&DWMWA_COLOR_NONE as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
        };
        hr >= 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(windows)]
struct FindMainWindowCtx {
    pid: u32,
    primary: Option<isize>,
    fallback: Option<isize>,
}

#[cfg(windows)]
unsafe extern "system" fn enum_find_main_window_proc(
    hwnd: crate::ffi::HWND,
    lparam: crate::ffi::LPARAM,
) -> crate::ffi::BOOL {
    use crate::ffi::{GetWindow, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER};

    let ctx = &mut *(lparam as *mut FindMainWindowCtx);
    let mut win_pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut win_pid);
    if win_pid == ctx.pid && IsWindowVisible(hwnd) != 0 {
        let owner = GetWindow(hwnd, GW_OWNER);
        if owner.is_null() {
            ctx.primary = Some(hwnd as isize);
            return 0;
        }
        if ctx.fallback.is_none() {
            ctx.fallback = Some(hwnd as isize);
        }
    }
    1
}

/// Finds the primary visible top-level window handle (`HWND` as `isize`) for `pid`.
/// Prefers an unowned visible window, falling back to the first visible window.
pub fn find_main_window_for_pid(pid: u32) -> Option<isize> {
    #[cfg(windows)]
    {
        if pid == 0 {
            return None;
        }
        let mut ctx = FindMainWindowCtx {
            pid,
            primary: None,
            fallback: None,
        };
        unsafe {
            crate::ffi::EnumWindows(
                Some(enum_find_main_window_proc),
                &mut ctx as *mut FindMainWindowCtx as crate::ffi::LPARAM,
            );
        }
        ctx.primary.or(ctx.fallback)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// Displays a modal native Windows error message box.
pub fn show_error(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use crate::ffi::{wide_str, MessageBoxW, MB_ICONERROR};

        let title = wide_str(title);
        let message = wide_str(message);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message);
    }
}

/// Displays a modal native Windows informational message box.
pub fn show_info(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use crate::ffi::{wide_str, MessageBoxW, MB_ICONINFORMATION};

        let title = wide_str(title);
        let message = wide_str(message);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_ICONINFORMATION,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message);
    }
}
