//! System hardware queries, pure native Win32 desktop notifications (`Shell_NotifyIconW`),
//! and pure native Win32 COM SAPI speech (`ISpVoice`) — zero PowerShell / cmd spawning.

/// Escapes arbitrary text for safe interpolation inside a PowerShell single-quoted
/// literal (`'...'`). Retained as a pure string utility for host/launcher scripts.
pub fn escape_powershell_single_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\0' => {}
            '\r' | '\n' => out.push(' '),
            '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => {
                out.push_str("''");
            }
            other => out.push(other),
        }
    }
    out
}

/// Queries total physical system RAM in MiB via `GlobalMemoryStatusEx`.
/// Returns `0` if the query fails or on non-Windows platforms.
pub fn query_total_ram_mb() -> u64 {
    #[cfg(windows)]
    {
        use std::mem::{size_of, zeroed};

        use crate::ffi::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut status: MEMORYSTATUSEX = unsafe { zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            0
        } else {
            status.ullTotalPhys / (1024 * 1024)
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[cfg(windows)]
fn copy_wide_truncated<const N: usize>(src: &str, dst: &mut [u16; N]) {
    let mut idx = 0usize;
    for unit in src.encode_utf16() {
        if idx + 1 >= N {
            break;
        }
        dst[idx] = unit;
        idx += 1;
    }
    dst[idx] = 0;
}

/// Sends a non-blocking native Windows desktop balloon/toast notification via
/// Win32 `Shell_NotifyIconW` (`NIF_INFO`) on a detached thread — zero external
/// PowerShell/cmd process spawning and zero antivirus heuristic triggers.
pub fn notify_desktop(title: &str, body: &str) {
    #[cfg(windows)]
    {
        let title_clean = title.trim().replace('\0', "");
        let body_clean = body.trim().replace('\0', "");
        if title_clean.is_empty() && body_clean.is_empty() {
            return;
        }
        let title_final = if title_clean.is_empty() {
            "奥奇传说".to_owned()
        } else {
            title_clean
        };
        let body_final = if body_clean.is_empty() {
            title_final.clone()
        } else {
            body_clean
        };

        let _ = std::thread::Builder::new()
            .name("aoqi-notify".to_owned())
            .spawn(move || {
                notify_desktop_win32(&title_final, &body_final);
            });
    }
    #[cfg(not(windows))]
    {
        let _ = (title, body);
    }
}

#[cfg(windows)]
fn notify_desktop_win32(title: &str, body: &str) {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use std::time::Duration;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;
    const NIF_INFO: u32 = 0x0000_0010;
    const NIIF_INFO: u32 = 0x0000_0001;
    const IDI_INFORMATION: usize = 32516;
    const HWND_MESSAGE: isize = -3;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        h_wnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(h_wnd: *mut c_void) -> i32;
        fn LoadIconW(h_instance: *mut c_void, lp_icon_name: *const u16) -> *mut c_void;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NotifyIconDataW) -> i32;
    }

    let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            null_mut(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE as *mut c_void,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    let icon = unsafe { LoadIconW(null_mut(), IDI_INFORMATION as *const u16) };
    let mut nid: NotifyIconDataW = unsafe { zeroed() };
    nid.cb_size = size_of::<NotifyIconDataW>() as u32;
    nid.h_wnd = hwnd;
    nid.u_id = 0xA091;
    nid.u_flags = NIF_ICON | NIF_TIP | NIF_INFO;
    nid.h_icon = icon;
    copy_wide_truncated(title, &mut nid.sz_tip);
    copy_wide_truncated(title, &mut nid.sz_info_title);
    copy_wide_truncated(body, &mut nid.sz_info);
    nid.dw_info_flags = NIIF_INFO;
    nid.u_timeout_or_version = 5_000;

    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &mut nid) } != 0;
    if added {
        std::thread::sleep(Duration::from_secs(5));
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &mut nid) };
    }
    let _ = unsafe { DestroyWindow(hwnd) };
}

/// Speaks `text` asynchronously using native Windows COM SAPI (`ISpVoice`) on a
/// detached thread — zero external PowerShell/cmd process spawning.
pub fn speak_async(text: &str) {
    #[cfg(windows)]
    {
        let trimmed = text.trim().replace('\0', "");
        if trimmed.is_empty() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("aoqi-sapi".to_owned())
            .spawn(move || {
                speak_sapi_com_win32(&trimmed);
            });
    }
    #[cfg(not(windows))]
    {
        let _ = text;
    }
}

#[cfg(windows)]
fn speak_sapi_com_win32(text: &str) {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_ALL: u32 = 0x17;
    const SPF_DEFAULT: u32 = 0;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // CLSID_SpVoice = {96749377-3391-11D2-9EE3-00C04F797396}
    const CLSID_SPVOICE: Guid = Guid {
        data1: 0x9674_9377,
        data2: 0x3391,
        data3: 0x11D2,
        data4: [0x9E, 0xE3, 0x00, 0xC0, 0x4F, 0x79, 0x73, 0x96],
    };
    // IID_ISpVoice = {6C44DF74-72B9-4992-A1EC-EF996E0422D4}
    const IID_ISPVOICE: Guid = Guid {
        data1: 0x6C44_DF74,
        data2: 0x72B9,
        data3: 0x4992,
        data4: [0xA1, 0xEC, 0xEF, 0x99, 0x6E, 0x04, 0x22, 0xD4],
    };

    // ISpVoice inherits IUnknown (3 methods: QueryInterface=0, AddRef=1, Release=2)
    // + ISpEventSource (10 methods: 3..=12) + ISpVoice methods (Speak is vtable slot 20).
    // Verify exact COM vtable indices for `ISpVoice`:
    //   0: QueryInterface
    //   1: AddRef
    //   2: Release
    //   3: SetNotifySink (ISpNotifySource)
    //   4: SetNotifyWindowMessage
    //   5: SetNotifyCallbackFunction
    //   6: SetNotifyCallbackInterface
    //   7: SetNotifyWin32Event
    //   8: WaitForNotifyEvent
    //   9: GetNotifyEventHandle
    //  10: SetInterest (ISpEventSource)
    //  11: GetEvents
    //  12: GetInfo
    //  13: SetOutput (ISpVoice)
    //  14: GetOutputObjectToken
    //  15: GetOutputStream
    //  16: Pause
    //  17: Resume
    //  18: SetVoice
    //  19: GetVoice
    //  20: Speak(pwcs: *const u16, dwFlags: u32, pulStreamNumber: *mut u32) -> i32
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    let hr_init = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED) };
    if hr_init < 0 {
        return;
    }

    let mut voice_ptr: *mut c_void = null_mut();
    let hr_create = unsafe {
        CoCreateInstance(
            &CLSID_SPVOICE,
            null_mut(),
            CLSCTX_ALL,
            &IID_ISPVOICE,
            &mut voice_ptr,
        )
    };
    if hr_create >= 0 && !voice_ptr.is_null() {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let vtable = *(voice_ptr as *const *const *const c_void);
            let speak_fn: extern "system" fn(*mut c_void, *const u16, u32, *mut u32) -> i32 =
                std::mem::transmute(*vtable.add(20));
            let release_fn: extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtable.add(2));
            let _ = speak_fn(voice_ptr, wide.as_ptr(), SPF_DEFAULT, null_mut());
            let _ = release_fn(voice_ptr);
        }
    }

    unsafe { CoUninitialize() };
}
