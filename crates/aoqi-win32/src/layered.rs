//! Upload a small, premultiplied BGRA frame to an undecorated companion window.
use std::{io, ptr};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

/// # Safety
/// The caller must own the live window on the calling thread.
pub unsafe fn show_frame(handle: isize, side: i32, pixels: &[u8]) -> io::Result<()> {
    if !(1..=1024).contains(&side) || pixels.len() != (side * side * 4) as usize {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let hwnd = handle as HWND;
    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if style & WS_EX_LAYERED as isize == 0 {
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            style | WS_EX_LAYERED as isize | WS_EX_TOOLWINDOW as isize,
        );
    }
    let dc = CreateCompatibleDC(ptr::null_mut());
    if dc.is_null() {
        return Err(io::Error::last_os_error());
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut data = ptr::null_mut();
    let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut data, ptr::null_mut(), 0);
    let result = if bmp.is_null() || data.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // 32-bit DIB rows have no alignment padding. The size check above covers every row.
        ptr::copy_nonoverlapping(pixels.as_ptr(), data.cast::<u8>(), pixels.len());
        let old = SelectObject(dc, bmp);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE { cx: side, cy: side };
        let ok = UpdateLayeredWindow(
            hwnd,
            ptr::null_mut(),
            ptr::null(),
            &size,
            dc,
            &POINT { x: 0, y: 0 },
            0,
            &blend,
            ULW_ALPHA,
        );
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        SelectObject(dc, old);
        result
    };
    DeleteDC(dc);
    if !bmp.is_null() {
        DeleteObject(bmp);
    }
    result
}
