//! Process inspection, memory sampling, working-set trimming, tree control,
//! raw handle management, and shell execution helpers.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Child;

use aoqi_protocol::MemorySample;

use crate::window::Responsiveness;

/// Quotes one command-line argument according to `CommandLineToArgvW` / MSVC runtime rules.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| c.is_whitespace() || c == '"')
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
pub(crate) fn sample_handle(handle: crate::ffi::HANDLE) -> io::Result<MemorySample> {
    use std::mem::{size_of, zeroed};

    use crate::ffi::{
        last_error, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };

    if handle.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "process handle is null",
        ));
    }

    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { zeroed() };
    let cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.base.cb = cb;
    let ok = unsafe {
        GetProcessMemoryInfo(
            handle,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            cb,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(MemorySample {
        private_bytes: counters.PrivateUsage as u64,
        working_set_bytes: counters.base.WorkingSetSize as u64,
        peak_private_bytes: counters.base.PeakPagefileUsage as u64,
        peak_working_set_bytes: counters.base.PeakWorkingSetSize as u64,
    })
}

#[cfg(windows)]
pub(crate) fn sample_pids(pids: &[u32], empty_message: &str) -> io::Result<MemorySample> {
    use crate::ffi::{
        CloseHandle, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    let mut private_bytes = 0u64;
    let mut working_set_bytes = 0u64;
    let mut counted = 0usize;

    for &pid in pids {
        if pid == 0 {
            continue;
        }
        let mut handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if handle.is_null() {
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        }
        if handle.is_null() {
            continue;
        }
        if let Ok(sample) = sample_handle(handle) {
            private_bytes = private_bytes.saturating_add(sample.private_bytes);
            working_set_bytes = working_set_bytes.saturating_add(sample.working_set_bytes);
            counted += 1;
        }
        unsafe {
            CloseHandle(handle);
        }
    }
    if counted == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, empty_message));
    }
    Ok(MemorySample {
        private_bytes,
        working_set_bytes,
        peak_private_bytes: private_bytes,
        peak_working_set_bytes: working_set_bytes,
    })
}

/// Samples memory usage of a `std::process::Child`.
pub fn sample_process(child: &Child) -> io::Result<MemorySample> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        sample_process_handle(child.as_raw_handle() as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        Err(unsupported())
    }
}

/// Samples memory usage of a process identified by raw Win32 handle.
pub fn sample_process_handle(raw_handle: isize) -> io::Result<MemorySample> {
    #[cfg(windows)]
    {
        sample_handle(raw_handle as crate::ffi::HANDLE)
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        Err(unsupported())
    }
}

/// Samples memory usage of the current process.
pub fn sample_current_process() -> io::Result<MemorySample> {
    #[cfg(windows)]
    {
        let handle = unsafe { crate::ffi::GetCurrentProcess() };
        sample_handle(handle)
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// Scans the current process's virtual address space with `VirtualQuery` and returns a
/// compact breakdown of `MEM_PRIVATE` / `MEM_MAPPED` / `MEM_IMAGE` committed regions and
/// the largest single `AllocationBase` private commit totals (diagnostic snapshot).
pub fn private_commit_xray() -> String {
    #[cfg(windows)]
    {
        use std::collections::HashMap;
        use std::ffi::c_void;
        use std::mem::{size_of, zeroed};

        use crate::ffi::{
            VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, MEM_MAPPED,
            MEM_PRIVATE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
        };

        let mut addr: usize = 0;
        let max_addr: usize = 0x7FFF_FFFF_0000;
        let mut priv_total = 0u64;
        let mut mapped_total = 0u64;
        let mut image_total = 0u64;
        let mut priv_rw = 0u64;
        let mut priv_exec = 0u64;
        let mut priv_other = 0u64;
        let mut by_alloc_base: HashMap<usize, u64> = HashMap::new();
        let mut b_lt1m = 0u64;
        let mut b_1m_16m = 0u64;
        let mut b_gt16m = 0u64;
        let mut priv_regions = 0usize;

        while addr < max_addr {
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
            let ret = unsafe {
                VirtualQuery(
                    addr as *const c_void,
                    &mut mbi,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if ret == 0 || mbi.RegionSize == 0 {
                break;
            }
            if mbi.State == MEM_COMMIT {
                let sz = mbi.RegionSize as u64;
                match mbi.Type {
                    MEM_PRIVATE => {
                        priv_total += sz;
                        priv_regions += 1;
                        let base_prot = mbi.Protect & 0xFF;
                        if base_prot == PAGE_READWRITE {
                            priv_rw += sz;
                        } else if base_prot == PAGE_EXECUTE_READ
                            || base_prot == PAGE_EXECUTE_READWRITE
                        {
                            priv_exec += sz;
                        } else {
                            priv_other += sz;
                        }
                        *by_alloc_base.entry(mbi.AllocationBase as usize).or_insert(0) += sz;
                    }
                    MEM_MAPPED => mapped_total += sz,
                    MEM_IMAGE => image_total += sz,
                    _ => {}
                }
            }
            match addr.checked_add(mbi.RegionSize) {
                Some(next) if next > addr => addr = next,
                _ => break,
            }
        }

        let mut bases: Vec<u64> = by_alloc_base.values().copied().collect();
        for &sz in &bases {
            if sz < 1024 * 1024 {
                b_lt1m += sz;
            } else if sz <= 16 * 1024 * 1024 {
                b_1m_16m += sz;
            } else {
                b_gt16m += sz;
            }
        }
        bases.sort_unstable_by(|a, b| b.cmp(a));
        const MB: f64 = 1024.0 * 1024.0;
        let top6: Vec<String> = bases
            .iter()
            .take(6)
            .map(|&s| format!("{:.1}MB", s as f64 / MB))
            .collect();

        format!(
            "vq_priv={:.1}MB(rw={:.1},x={:.1},oth={:.1},reg={},bases={}) map={:.1}MB img={:.1}MB | base_tiers(<1M:{:.1},1-16M:{:.1},>16M:{:.1}) top6=[{}]",
            priv_total as f64 / MB,
            priv_rw as f64 / MB,
            priv_exec as f64 / MB,
            priv_other as f64 / MB,
            priv_regions,
            by_alloc_base.len(),
            mapped_total as f64 / MB,
            image_total as f64 / MB,
            b_lt1m as f64 / MB,
            b_1m_16m as f64 / MB,
            b_gt16m as f64 / MB,
            top6.join(","),
        )
    }
    #[cfg(not(windows))]
    {
        "vq=unsupported".to_owned()
    }
}

/// Returns all live descendants of `root_pid`, including `root_pid` itself, in
/// breadth-first parent-before-child order.
pub fn process_tree(root_pid: u32) -> io::Result<Vec<u32>> {
    #[cfg(windows)]
    {
        use std::collections::HashSet;
        use std::mem::{size_of, zeroed};

        use crate::ffi::{
            last_error, CloseHandle, CreateToolhelp32Snapshot, Process32FirstW, Process32NextW,
            INVALID_HANDLE_VALUE, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };

        if root_pid == 0 {
            return Ok(Vec::new());
        }

        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }

        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe {
            CloseHandle(snap);
        }

        let mut result = vec![root_pid];
        let mut seen = HashSet::new();
        seen.insert(root_pid);

        let mut idx = 0usize;
        while idx < result.len() {
            let parent = result[idx];
            idx += 1;
            for &(pid, ppid) in &pairs {
                if ppid == parent && pid != 0 && seen.insert(pid) {
                    result.push(pid);
                }
            }
        }
        Ok(result)
    }
    #[cfg(not(windows))]
    {
        let _ = root_pid;
        Err(unsupported())
    }
}

/// Aggregates memory usage across `root_pid` and all its live descendants.
pub fn sample_process_tree(root_pid: u32) -> io::Result<MemorySample> {
    #[cfg(windows)]
    {
        let pids = process_tree(root_pid)?;
        sample_pids(&pids, "no accessible processes in process tree")
    }
    #[cfg(not(windows))]
    {
        let _ = root_pid;
        Err(unsupported())
    }
}

/// Probes top-level window responsiveness across `root_pid` and all descendants.
pub fn process_tree_responsiveness(root_pid: u32) -> Responsiveness {
    #[cfg(windows)]
    {
        let Ok(pids) = process_tree(root_pid) else {
            return Responsiveness::NoWindow;
        };
        let mut any_responsive = false;
        for pid in pids {
            match crate::window::process_responsiveness(pid) {
                Responsiveness::Hung => return Responsiveness::Hung,
                Responsiveness::Responsive => any_responsive = true,
                Responsiveness::NoWindow => {}
            }
        }
        if any_responsive {
            Responsiveness::Responsive
        } else {
            Responsiveness::NoWindow
        }
    }
    #[cfg(not(windows))]
    {
        let _ = root_pid;
        Responsiveness::NoWindow
    }
}

/// Terminates `root_pid` and its descendants, children first so a broker cannot
/// immediately respawn workers.
pub fn terminate_process_tree(root_pid: u32, exit_code: u32) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::ffi::{
            last_error, CloseHandle, OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };

        let mut pids = process_tree(root_pid)?;
        if pids.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid root pid",
            ));
        }
        pids.reverse();

        let mut any = false;
        let mut last_err = None;
        for pid in pids {
            let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
            if handle.is_null() {
                last_err = Some(last_error());
                continue;
            }
            let ok = unsafe { TerminateProcess(handle, exit_code) };
            if ok == 0 {
                last_err = Some(last_error());
            } else {
                any = true;
            }
            unsafe {
                CloseHandle(handle);
            }
        }
        if any {
            Ok(())
        } else {
            Err(last_err.unwrap_or_else(last_error))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (root_pid, exit_code);
        Err(unsupported())
    }
}

/// Asks Windows to discard resident working-set pages for a `Child` process.
pub fn trim_working_set(child: &Child) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        trim_working_set_handle(child.as_raw_handle() as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        Err(unsupported())
    }
}

/// Asks Windows to discard resident working-set pages for a raw process handle.
pub fn trim_working_set_handle(raw_handle: isize) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::ffi::{last_error, SetProcessWorkingSetSize, HANDLE};

        if raw_handle == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process handle is null",
            ));
        }
        let ok = unsafe { SetProcessWorkingSetSize(raw_handle as HANDLE, usize::MAX, usize::MAX) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        Err(unsupported())
    }
}

/// Compacts the current process's default Win32 heap without discarding active
/// working-set pages (zero page-fault stutter during active 60 FPS gameplay).
pub fn compact_current_process_heap() -> io::Result<()> {
    #[cfg(windows)]
    {
        let heap = unsafe { crate::ffi::GetProcessHeap() };
        if !heap.is_null() {
            let _ = unsafe { crate::ffi::HeapCompact(heap, 0) };
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// Compacts the current process's default Win32 heap and asks Windows to discard
/// idle resident working-set pages (best used on boot settle, minimize, or Zen 0-FPS).
pub fn trim_current_process_working_set() -> io::Result<()> {
    #[cfg(windows)]
    {
        let _ = compact_current_process_heap();
        let handle = unsafe { crate::ffi::GetCurrentProcess() };
        trim_working_set_handle(handle as isize)
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// Controls Windows 11 EcoQoS / Process Power Throttling (`SetProcessInformation`):
/// - `enable_throttling = false`: prevents Windows 11 from throttling an active 60 FPS
///   game client onto low-power E-cores or relaxing timer resolution when unfocused.
/// - `enable_throttling = true`: opts into Windows 11 Efficiency Mode (EcoQoS) during
///   0-FPS Zen Headless Grind or minimized background sleep to minimize laptop battery draw.
pub fn set_process_eco_qos(enable_throttling: bool) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{
            GetCurrentProcess, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            PROCESS_POWER_THROTTLING_INFORMATION_CLASS, PROCESS_POWER_THROTTLING_STATE,
        };

        let mask = PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: if enable_throttling { mask } else { 0 },
        };
        let ok = unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                PROCESS_POWER_THROTTLING_INFORMATION_CLASS,
                (&state as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        ok != 0
    }
    #[cfg(not(windows))]
    {
        let _ = enable_throttling;
        false
    }
}

/// RAII guard activating Windows 1 ms multimedia timer resolution (`timeBeginPeriod(1)`)
/// for low-jitter 60 FPS (16.67 ms) frame pacing on Windows 10/11, automatically
/// restoring default OS power-saving timer granularity (`timeEndPeriod(1)`) on drop.
#[derive(Debug)]
pub struct HighResTimerGuard {
    period_ms: u32,
    active: bool,
}

impl HighResTimerGuard {
    /// Acquires a high-resolution timer period (clamped to `1..=15` ms).
    pub fn acquire(period_ms: u32) -> Self {
        let period_ms = period_ms.clamp(1, 15);
        #[cfg(windows)]
        let active = unsafe { crate::ffi::timeBeginPeriod(period_ms) } == 0;
        #[cfg(not(windows))]
        let active = false;
        Self { period_ms, active }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            unsafe {
                let _ = crate::ffi::timeEndPeriod(self.period_ms);
            }
            self.active = false;
        }
    }
}

/// Launches a detached executable via `ShellExecuteExW` and returns the raw
/// process handle (caller owns and must eventually close via [`close_raw_handle`]).
pub fn shell_execute_detached(exe: &OsStr, args: &[String], cwd: &Path) -> io::Result<isize> {
    #[cfg(windows)]
    {
        use std::mem::{size_of, zeroed};

        use crate::ffi::{
            last_error, wide, ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
            SHELLEXECUTEINFOW, SW_SHOWNORMAL,
        };

        let verb = wide(OsStr::new("open"));
        let file = wide(exe);
        let params_string = args
            .iter()
            .map(|a| quote_windows_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let params = wide(OsStr::new(&params_string));
        let directory = wide(cwd.as_os_str());

        let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.hwnd = std::ptr::null_mut();
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.lpDirectory = directory.as_ptr();
        info.nShow = SW_SHOWNORMAL;

        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok == 0 {
            return Err(last_error());
        }
        if info.hProcess.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "ShellExecuteExW did not return a process handle",
            ));
        }
        Ok(info.hProcess as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, args, cwd);
        Err(unsupported())
    }
}

/// Opens a process by PID with `PROCESS_ALL_ACCESS`. Caller must close the
/// returned handle with [`close_raw_handle`].
pub fn open_process_by_pid(pid: u32) -> io::Result<isize> {
    #[cfg(windows)]
    {
        use crate::ffi::{last_error, OpenProcess, PROCESS_ALL_ACCESS};

        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pid must be non-zero",
            ));
        }
        let handle = unsafe { OpenProcess(PROCESS_ALL_ACCESS, 0, pid) };
        if handle.is_null() {
            Err(last_error())
        } else {
            Ok(handle as isize)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Err(unsupported())
    }
}

/// Queries the PID associated with a raw process handle (returns `0` on failure or null handle).
pub fn handle_process_id(raw_handle: isize) -> u32 {
    #[cfg(windows)]
    {
        if raw_handle == 0 {
            return 0;
        }
        unsafe { crate::ffi::GetProcessId(raw_handle as crate::ffi::HANDLE) }
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        0
    }
}

/// Non-blocking exit check on a raw process handle.
/// Returns `Ok(None)` if still running, or `Ok(Some(exit_code))` if exited.
pub fn handle_try_wait(raw_handle: isize) -> io::Result<Option<u32>> {
    #[cfg(windows)]
    {
        use crate::ffi::{
            last_error, GetExitCodeProcess, WaitForSingleObject, HANDLE, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        };

        if raw_handle == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process handle is null",
            ));
        }
        let r = unsafe { WaitForSingleObject(raw_handle as HANDLE, 0) };
        if r == WAIT_TIMEOUT {
            return Ok(None);
        }
        if r != WAIT_OBJECT_0 {
            return Err(last_error());
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(raw_handle as HANDLE, &mut code) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(Some(code))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        Err(unsupported())
    }
}

/// Blocks until the process referenced by `raw_handle` terminates and returns its exit code.
pub fn handle_wait(raw_handle: isize) -> io::Result<u32> {
    #[cfg(windows)]
    {
        use crate::ffi::{
            last_error, GetExitCodeProcess, WaitForSingleObject, HANDLE, INFINITE, WAIT_OBJECT_0,
        };

        if raw_handle == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process handle is null",
            ));
        }
        let r = unsafe { WaitForSingleObject(raw_handle as HANDLE, INFINITE) };
        if r != WAIT_OBJECT_0 {
            return Err(last_error());
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(raw_handle as HANDLE, &mut code) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(code)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        Err(unsupported())
    }
}

/// Terminates the process referenced by `raw_handle` with exit code `code`.
pub fn handle_terminate(raw_handle: isize, code: u32) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::ffi::{last_error, TerminateProcess, HANDLE};

        if raw_handle == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process handle is null",
            ));
        }
        let ok = unsafe { TerminateProcess(raw_handle as HANDLE, code) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (raw_handle, code);
        Err(unsupported())
    }
}

/// Closes a raw Win32 handle if it is neither null (`0`) nor `INVALID_HANDLE_VALUE` (`-1`).
pub fn close_raw_handle(raw_handle: isize) {
    #[cfg(windows)]
    {
        if raw_handle != 0 && raw_handle != -1 {
            unsafe {
                crate::ffi::CloseHandle(raw_handle as crate::ffi::HANDLE);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
    }
}

/// Opens a file, folder, or URL using the user's default Windows shell handler.
pub fn shell_open(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use crate::ffi::{wide, ShellExecuteW, SW_SHOWNORMAL};

        let op = wide(OsStr::new("open"));
        let file = wide(path.as_os_str());
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result <= 32 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(unsupported())
    }
}

#[cfg(not(windows))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "process helpers are only supported on Windows",
    )
}
