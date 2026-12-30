//! System hardware queries, detached desktop notifications, and asynchronous SAPI speech.

/// Escapes arbitrary text for safe interpolation inside a PowerShell single-quoted
/// literal (`'...'`).
///
/// - Doubles ASCII single quotes (`'` -> `''`).
/// - Normalizes Unicode curly/smart single quotes that PowerShell's lexer also
///   treats as string delimiters (`\u{2018}`, `\u{2019}`, `\u{201A}`, `\u{201B}`)
///   into `''` so they cannot terminate the string literal.
/// - Flattens line breaks (`\r`, `\n`) to spaces and strips NUL characters.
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
fn spawn_hidden_powershell(script: &str) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(crate::ffi::CREATE_NO_WINDOW)
        .spawn();
}

/// Sends a non-blocking detached desktop notification via hidden PowerShell
/// (`System.Windows.Forms.NotifyIcon`). Fails silently if unavailable so it
/// never blocks the caller.
pub fn notify_desktop(title: &str, body: &str) {
    #[cfg(windows)]
    {
        let title_clean = escape_powershell_single_quoted(title.trim());
        let body_clean = escape_powershell_single_quoted(body.trim());
        if title_clean.is_empty() && body_clean.is_empty() {
            return;
        }
        let title_final = if title_clean.is_empty() {
            "Aoqi".to_owned()
        } else {
            title_clean
        };
        let body_final = if body_clean.is_empty() {
            title_final.clone()
        } else {
            body_clean
        };

        let script = format!(
            "try {{ \
                Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
                $n = New-Object System.Windows.Forms.NotifyIcon; \
                $n.Icon = [System.Drawing.SystemIcons]::Information; \
                $n.Visible = $true; \
                $n.ShowBalloonTip(5000, '{title_final}', '{body_final}', [System.Windows.Forms.ToolTipIcon]::Info); \
                Start-Sleep -Seconds 6; \
                $n.Visible = $false; \
                $n.Dispose() \
            }} catch {{}}"
        );
        spawn_hidden_powershell(&script);
    }
    #[cfg(not(windows))]
    {
        let _ = (title, body);
    }
}

/// Speaks `text` asynchronously using Windows SAPI (`System.Speech.Synthesis.SpeechSynthesizer`)
/// via a detached hidden PowerShell process (`CREATE_NO_WINDOW`). Fails silently if
/// speech synthesis is unavailable.
pub fn speak_async(text: &str) {
    #[cfg(windows)]
    {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let escaped = escape_powershell_single_quoted(trimmed);
        let script = format!(
            "try {{ \
                Add-Type -AssemblyName System.Speech; \
                $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                $s.Speak('{escaped}'); \
                $s.Dispose() \
            }} catch {{}}"
        );
        spawn_hidden_powershell(&script);
    }
    #[cfg(not(windows))]
    {
        let _ = text;
    }
}
