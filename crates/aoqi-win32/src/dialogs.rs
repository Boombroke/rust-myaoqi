//! Owner-bound native dialogs. Never change cwd or follow file shortcuts implicitly.
use std::io;
use std::path::PathBuf;

#[cfg(windows)]
pub fn choose_file(owner: isize, title: &str, pattern: &str) -> io::Result<Option<PathBuf>> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut path = vec![0u16; 32768];
    let filter: Vec<u16> = format!("{pattern}\0{pattern}\0\0").encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner as _,
        lpstrTitle: title.as_ptr(),
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_NOCHANGEDIR
            | OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_DONTADDTORECENT
            | OFN_NODEREFERENCELINKS,
        ..Default::default()
    };
    // SAFETY: all buffers outlive the synchronous call and nMaxFile is in UTF-16 units.
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("文件选择失败 ({code})")))
        };
    }
    let end = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&path[..end]))))
}

#[cfg(not(windows))]
pub fn choose_file(_: isize, _: &str, _: &str) -> io::Result<Option<PathBuf>> {
    Err(io::Error::other("请直接输入文件路径"))
}

#[cfg(windows)]
pub fn confirm(owner: isize, title: &str, question: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let title = crate::ffi::wide_str(title);
    let text = crate::ffi::wide_str(question);
    // SAFETY: both buffers are NUL terminated and live until MessageBoxW returns.
    unsafe {
        MessageBoxW(
            owner as _,
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2,
        ) == IDYES
    }
}
#[cfg(not(windows))]
pub fn confirm(_: isize, _: &str, _: &str) -> bool {
    true
}
