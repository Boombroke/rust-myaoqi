//! Windows Job Object wrapper for hard OS memory limits and kill-on-close process containment.

use std::io;
use std::process::Child;

use aoqi_protocol::MemorySample;

use crate::window::Responsiveness;

/// Windows Job Object used both as a hard OS memory backstop and as a
/// kill-on-close container for the engine and any children it creates.
#[cfg(windows)]
pub struct JobObject {
    handle: crate::ffi::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for JobObject {}

#[cfg(windows)]
unsafe impl Sync for JobObject {}

#[cfg(windows)]
impl JobObject {
    /// Creates a new anonymous Job Object with `KILL_ON_JOB_CLOSE` enabled and an
    /// optional job-wide committed memory ceiling (in bytes).
    pub fn new(job_memory_limit: Option<u64>) -> io::Result<Self> {
        use std::ffi::c_void;
        use std::mem::{size_of, zeroed};

        use crate::ffi::{
            last_error, CloseHandle, CreateJobObjectW, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(last_error());
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(bytes) = job_memory_limit {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = bytes.min(usize::MAX as u64) as usize;
        }

        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = last_error();
            unsafe {
                CloseHandle(handle);
            }
            return Err(err);
        }
        Ok(Self { handle })
    }

    /// Assigns a `std::process::Child` to this Job Object.
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        self.assign_handle(child.as_raw_handle() as isize)
    }

    /// Assigns a raw Win32 process handle to this Job Object.
    pub fn assign_handle(&self, raw_handle: isize) -> io::Result<()> {
        use crate::ffi::{last_error, AssignProcessToJobObject, HANDLE};

        if raw_handle == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process handle is null",
            ));
        }
        let ok = unsafe { AssignProcessToJobObject(self.handle, raw_handle as HANDLE) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    /// Terminates every process currently in the Job Object with `exit_code`.
    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        use crate::ffi::{last_error, TerminateJobObject};

        let ok = unsafe { TerminateJobObject(self.handle, exit_code) };
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    /// Returns PIDs of every live process currently assigned to the job.
    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        use std::ffi::c_void;
        use std::mem::size_of;

        use crate::ffi::{
            last_error, GetLastError, QueryInformationJobObject, ERROR_MORE_DATA,
            JOB_OBJECT_BASIC_PROCESS_ID_LIST,
        };

        // JOBOBJECT_BASIC_PROCESS_ID_LIST starts with two u32 fields (8 bytes),
        // followed by ULONG_PTR[N]. Allocating as Vec<usize> guarantees natural
        // alignment for the trailing ULONG_PTR array on both 32-bit and 64-bit.
        let header_words = 8 / size_of::<usize>();
        let mut capacity = 512usize;

        for _ in 0..4 {
            let mut words = vec![0usize; header_words + capacity];
            let byte_len = (words.len() * size_of::<usize>()) as u32;
            let mut returned = 0u32;
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JOB_OBJECT_BASIC_PROCESS_ID_LIST,
                    words.as_mut_ptr().cast::<c_void>(),
                    byte_len,
                    &mut returned,
                )
            };

            let header_ptr = words.as_ptr().cast::<u32>();
            let assigned = unsafe { *header_ptr } as usize;
            let count = unsafe { *header_ptr.add(1) } as usize;

            if ok == 0 {
                let err_code = unsafe { GetLastError() };
                if err_code == ERROR_MORE_DATA {
                    capacity = assigned.max(capacity.saturating_mul(2));
                    continue;
                }
                return Err(last_error());
            }

            let count = count.min(capacity);
            let mut pids = Vec::with_capacity(count);
            for &word in &words[header_words..header_words + count] {
                let pid = word as u32;
                if pid != 0 {
                    pids.push(pid);
                }
            }
            return Ok(pids);
        }

        Err(io::Error::new(
            io::ErrorKind::Other,
            "job process list kept growing while querying",
        ))
    }

    /// Aggregates private commit and working set across all accessible processes
    /// in the job.
    pub fn sample_memory(&self) -> io::Result<MemorySample> {
        let pids = self.process_ids()?;
        crate::process::sample_pids(&pids, "no accessible processes in Job Object")
    }

    /// Checks top-level window responsiveness across all processes in the job.
    /// Reports `Hung` if any visible window stalls; `Responsive` if at least one
    /// visible window responds; otherwise `NoWindow`.
    pub fn responsiveness(&self) -> Responsiveness {
        let Ok(pids) = self.process_ids() else {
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
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // KILL_ON_JOB_CLOSE guarantees descendants cannot outlive the
            // supervisor even on an abnormal exit.
            unsafe {
                crate::ffi::CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Non-Windows stub for `JobObject`.
#[cfg(not(windows))]
pub struct JobObject {
    _private: (),
}

#[cfg(not(windows))]
impl JobObject {
    pub fn new(_job_memory_limit: Option<u64>) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn assign(&self, _child: &Child) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn assign_handle(&self, _raw_handle: isize) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn terminate(&self, _exit_code: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn sample_memory(&self) -> io::Result<MemorySample> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "JobObject is only supported on Windows",
        ))
    }

    pub fn responsiveness(&self) -> Responsiveness {
        Responsiveness::NoWindow
    }
}

#[cfg(not(windows))]
impl Drop for JobObject {
    fn drop(&mut self) {}
}
