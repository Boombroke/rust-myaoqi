//! Safe, modular Win32 wrappers for the pure-Rust Aoqi Legend suite.
//!
//! Provides:
//! - [`JobObject`]: hard OS memory backstop and kill-on-close process containment.
//! - Process & memory helpers: memory sampling, working-set trimming, process-tree
//!   inspection/termination, raw handle lifecycle, and detached shell launches.
//! - Window & desktop UX helpers: responsiveness probing, DPI awareness, topmost
//!   toggling, dark titlebar & rounded corners (DWM), main window lookup, and dialogs.
//! - DPAPI local user data protection: [`dpapi_encrypt`] and [`dpapi_decrypt`].
//! - System & notification helpers: [`query_total_ram_mb`], [`notify_desktop`],
//!   and [`speak_async`].

#[cfg(windows)]
mod ffi;

pub mod dialogs;
#[cfg(windows)]
pub mod layered;
pub mod dpapi;
pub mod job;
pub mod process;
pub mod system;
pub mod window;

pub use dpapi::{dpapi_decrypt, dpapi_encrypt};
pub use job::JobObject;
pub use process::{
    close_raw_handle, compact_current_process_heap, handle_process_id, handle_terminate,
    handle_try_wait, handle_wait, open_process_by_pid, private_commit_xray, process_tree,
    process_tree_responsiveness, quote_windows_arg, sample_current_process, sample_process,
    sample_process_handle, sample_process_tree, set_process_eco_qos, shell_execute_detached,
    shell_open, terminate_process_tree, trim_current_process_working_set, trim_working_set,
    trim_working_set_handle, HighResTimerGuard,
};
pub use system::{
    escape_powershell_single_quoted, notify_desktop, query_total_ram_mb, speak_async,
};
pub use window::{
    find_main_window_for_pid, process_responsiveness, set_dark_titlebar, set_process_dpi_aware,
    set_window_border_color, set_window_border_none, set_window_corners, set_window_rounded_corners,
    set_window_topmost, show_error, show_info, Responsiveness,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_windows_arg_handles_plain_and_special_cases() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg("--flag=value"), "--flag=value");
        assert_eq!(quote_windows_arg(r"C:\Tools\app.exe"), r"C:\Tools\app.exe");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\Aoqi\app.exe"),
            r#""C:\Program Files\Aoqi\app.exe""#
        );
        assert_eq!(
            quote_windows_arg(r"C:\My Folder\"),
            r#""C:\My Folder\\""#
        );
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_windows_arg("tab\there"), "\"tab\there\"");
        assert_eq!(quote_windows_arg("line1\nline2"), "\"line1\nline2\"");
    }

    #[test]
    fn escape_powershell_single_quoted_neutralizes_quotes_and_controls() {
        assert_eq!(escape_powershell_single_quoted("hello world"), "hello world");
        assert_eq!(escape_powershell_single_quoted("It's OK"), "It''s OK");
        assert_eq!(escape_powershell_single_quoted("a''b"), "a''''b");
        assert_eq!(
            escape_powershell_single_quoted("smart \u{2018}q\u{2019} \u{201A}\u{201B}"),
            "smart ''q'' ''''"
        );
        assert_eq!(
            escape_powershell_single_quoted("line1\r\nline2\0end"),
            "line1  line2end"
        );
        assert_eq!(
            escape_powershell_single_quoted("'; Start-Process calc #"),
            "''; Start-Process calc #"
        );
    }

    #[test]
    fn notify_and_speak_ignore_empty_input() {
        notify_desktop("", "");
        notify_desktop("   ", "\r\n");
        speak_async("");
        speak_async("   \t\n ");
    }

    #[test]
    fn window_helpers_handle_null_and_zero_safely() {
        assert!(set_window_topmost(0, true).is_err());
        assert!(set_window_topmost(0, false).is_err());
        assert!(!set_dark_titlebar(0, true));
        assert!(!set_dark_titlebar(0, false));
        assert!(!set_window_rounded_corners(0));
        assert_eq!(find_main_window_for_pid(0), None);
        assert_eq!(process_responsiveness(0), Responsiveness::NoWindow);
        set_process_dpi_aware();
    }

    #[test]
    fn raw_handle_helpers_reject_null_safely() {
        assert_eq!(handle_process_id(0), 0);
        assert!(handle_try_wait(0).is_err());
        assert!(handle_wait(0).is_err());
        assert!(handle_terminate(0, 1).is_err());
        assert!(sample_process_handle(0).is_err());
        assert!(trim_working_set_handle(0).is_err());
        close_raw_handle(0);
        close_raw_handle(-1);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_with_entropy() {
        let plaintext = b"aoqi-session-cookie=secret_token_1234567890";
        let entropy = b"aoqi-win32-test-entropy-v1";
        let ciphertext = dpapi_encrypt(plaintext, entropy).expect("dpapi_encrypt failed");
        assert!(!ciphertext.is_empty());
        assert_ne!(ciphertext.as_slice(), plaintext);

        let decrypted = dpapi_decrypt(&ciphertext, entropy).expect("dpapi_decrypt failed");
        assert_eq!(decrypted.as_slice(), plaintext);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_without_entropy_and_empty_plaintext() {
        let plaintext = b"no-entropy-payload";
        let ciphertext = dpapi_encrypt(plaintext, &[]).expect("dpapi_encrypt without entropy failed");
        let decrypted = dpapi_decrypt(&ciphertext, &[]).expect("dpapi_decrypt without entropy failed");
        assert_eq!(decrypted.as_slice(), plaintext);

        let empty_ct = dpapi_encrypt(&[], b"ent").expect("dpapi_encrypt empty failed");
        assert!(!empty_ct.is_empty());
        let empty_pt = dpapi_decrypt(&empty_ct, b"ent").expect("dpapi_decrypt empty failed");
        assert!(empty_pt.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_wrong_entropy_and_invalid_ciphertext_fail() {
        let plaintext = b"top-secret-credentials";
        let ciphertext = dpapi_encrypt(plaintext, b"correct-entropy").expect("encrypt failed");

        assert!(
            dpapi_decrypt(&ciphertext, b"wrong-entropy").is_err(),
            "decrypting with wrong entropy must fail"
        );
        assert!(
            dpapi_decrypt(&ciphertext, &[]).is_err(),
            "decrypting with missing entropy must fail"
        );
        assert!(
            dpapi_decrypt(&[], b"correct-entropy").is_err(),
            "decrypting empty ciphertext must fail"
        );

        let mut corrupted = ciphertext.clone();
        let mid = corrupted.len() / 2;
        corrupted[mid] ^= 0xFF;
        assert!(
            dpapi_decrypt(&corrupted, b"correct-entropy").is_err(),
            "decrypting corrupted ciphertext must fail"
        );
    }

    #[cfg(windows)]
    #[test]
    fn sample_current_process_reports_valid_memory() {
        let sample = sample_current_process().expect("sample_current_process failed");
        assert!(sample.private_bytes > 0, "private_bytes should be > 0");
        assert!(sample.working_set_bytes > 0, "working_set_bytes should be > 0");
        assert!(
            sample.peak_working_set_bytes >= sample.working_set_bytes,
            "peak_working_set_bytes should be >= working_set_bytes"
        );
    }

    #[cfg(windows)]
    #[test]
    fn trim_current_process_working_set_succeeds() {
        compact_current_process_heap().expect("compact_current_process_heap failed");
        trim_current_process_working_set().expect("trim_current_process_working_set failed");
        let guard = HighResTimerGuard::acquire(1);
        assert!(guard.is_active());
        drop(guard);
        let _ = set_process_eco_qos(false);
        assert!(!set_window_corners(0, false));
        assert!(!set_window_border_color(0, 12, 24, 48));
    }

    #[cfg(windows)]
    #[test]
    fn job_object_creation_empty_queries_and_limits() {
        let job_unlimited = JobObject::new(None).expect("JobObject::new(None) failed");
        assert!(job_unlimited.process_ids().expect("process_ids").is_empty());
        assert_eq!(job_unlimited.responsiveness(), Responsiveness::NoWindow);
        assert!(job_unlimited.sample_memory().is_err());
        assert!(job_unlimited.assign_handle(0).is_err());
        job_unlimited.terminate(0).expect("terminate empty job");

        let job_limited =
            JobObject::new(Some(512 * 1024 * 1024)).expect("JobObject::new(Some) failed");
        assert!(job_limited.process_ids().expect("process_ids").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn job_object_assigns_samples_and_terminates_child() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let job = JobObject::new(None).expect("JobObject::new failed");
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(crate::ffi::CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn cmd.exe");

        job.assign(&child).expect("job.assign failed");
        let pids = job.process_ids().expect("job.process_ids failed");
        assert!(
            pids.contains(&child.id()),
            "job pids {pids:?} should contain child pid {}",
            child.id()
        );

        let child_mem = sample_process(&child).expect("sample_process failed");
        assert!(child_mem.working_set_bytes > 0);
        assert!(child_mem.private_bytes > 0);

        let job_mem_before = job.sample_memory().expect("job.sample_memory failed");
        assert!(job_mem_before.working_set_bytes > 0);
        assert!(job_mem_before.private_bytes > 0);

        trim_working_set(&child).expect("trim_working_set failed");
        let job_mem_after = job.sample_memory().expect("job.sample_memory after trim failed");
        assert!(job_mem_after.private_bytes > 0);

        job.terminate(7).expect("job.terminate failed");
        let status = child.wait().expect("child.wait failed");
        assert_eq!(status.code(), Some(7));
    }

    #[cfg(windows)]
    #[test]
    fn terminate_process_tree_and_handle_wait_on_child() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(crate::ffi::CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn cmd.exe");

        let pid = child.id();
        let raw = open_process_by_pid(pid).expect("open_process_by_pid child failed");
        assert_eq!(handle_process_id(raw), pid);
        assert_eq!(handle_try_wait(raw).expect("handle_try_wait"), None);

        terminate_process_tree(pid, 13).expect("terminate_process_tree failed");
        let exit_code = handle_wait(raw).expect("handle_wait failed");
        assert_eq!(exit_code, 13);
        assert_eq!(handle_try_wait(raw).expect("handle_try_wait after exit"), Some(13));
        close_raw_handle(raw);

        let _ = child.wait();
    }

    #[cfg(windows)]
    #[test]
    fn process_tree_and_sampling_on_current_pid() {
        assert!(process_tree(0).expect("process_tree(0)").is_empty());

        let self_pid = std::process::id();
        let tree = process_tree(self_pid).expect("process_tree(self) failed");
        assert_eq!(tree.first().copied(), Some(self_pid));
        assert!(tree.contains(&self_pid));

        let mem = sample_process_tree(self_pid).expect("sample_process_tree(self) failed");
        assert!(mem.working_set_bytes > 0);
        assert!(mem.private_bytes > 0);

        // Responsiveness probe on current test runner process should not panic.
        let _ = process_tree_responsiveness(self_pid);
    }

    #[cfg(windows)]
    #[test]
    fn open_process_by_pid_and_handle_queries_on_current_process() {
        assert!(open_process_by_pid(0).is_err());

        let self_pid = std::process::id();
        let handle = open_process_by_pid(self_pid).expect("open_process_by_pid(self) failed");
        assert_ne!(handle, 0);
        assert_eq!(handle_process_id(handle), self_pid);
        assert_eq!(
            handle_try_wait(handle).expect("handle_try_wait failed"),
            None
        );
        let mem = sample_process_handle(handle).expect("sample_process_handle failed");
        assert!(mem.working_set_bytes > 0);
        close_raw_handle(handle);
    }

    #[cfg(windows)]
    #[test]
    fn query_total_ram_mb_returns_positive_system_memory() {
        let ram_mb = query_total_ram_mb();
        assert!(
            ram_mb >= 512,
            "expected at least 512 MB total RAM, got {ram_mb} MB"
        );
    }
}
