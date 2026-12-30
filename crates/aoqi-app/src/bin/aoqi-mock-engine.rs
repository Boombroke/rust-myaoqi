//! Deterministic memory-growth and crash simulator (`aoqi-mock-engine`).
//!
//! Used to verify the supervisor's soft/hard memory guard, Win32 Job Object
//! teardown, and crash-recovery / circuit-breaker paths without waiting for a
//! real multi-hour Flash memory leak.
//!
//! Recognised flags (both `--flag VALUE` and `--flag=VALUE` are supported):
//!   --grow-mb-per-sec <U64>   Memory growth rate in MiB/s (default: 80)
//!   --max-mb <U64>            Cap allocated memory in MiB (default: 2048)
//!   --hold-sec <U64>          Total lifetime in seconds before clean exit (default: 60)
//!   --exit-code <I32>         Exit code when lifetime finishes (default: 0)
//!   --crash-after-sec <U64>   Optional crash timer in seconds (exits non-zero immediately)
//!   --steady-mb <U64>         Optional initial allocation in MiB (default: 0, capped by --max-mb)
//!
//! Unknown flags (such as supervisor metadata `--account`, `--ipc-port`,
//! `--ipc-token`, `--root`, or Ruffle pass-through flags) are accepted and
//! ignored so `aoqi-supervisor` can spawn this binary directly.

use std::hint::black_box;
use std::io::{self, Write};
use std::time::{Duration, Instant};

const BYTES_PER_MIB: u64 = 1024 * 1024;
const PAGE_SIZE: usize = 4096;
const TICK_MS: u64 = 100;
const TICK_DURATION: Duration = Duration::from_millis(TICK_MS);
const MAX_CHUNK_BYTES: usize = 16 * 1024 * 1024;

const DEFAULT_GROW_MB_PER_SEC: u64 = 80;
const DEFAULT_MAX_MB: u64 = 2048;
const DEFAULT_HOLD_SEC: u64 = 60;
const DEFAULT_EXIT_CODE: i32 = 0;
const DEFAULT_CRASH_EXIT_CODE: i32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
struct MockConfig {
    grow_mb_per_sec: u64,
    max_mb: u64,
    hold_sec: u64,
    exit_code: i32,
    crash_after_sec: Option<u64>,
    steady_mb: u64,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            grow_mb_per_sec: DEFAULT_GROW_MB_PER_SEC,
            max_mb: DEFAULT_MAX_MB,
            hold_sec: DEFAULT_HOLD_SEC,
            exit_code: DEFAULT_EXIT_CODE,
            crash_after_sec: None,
            steady_mb: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParseOutcome {
    Run(MockConfig),
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopAction {
    Continue,
    Finish(i32),
    Crash(i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunOutcome {
    exit_code: i32,
    crashed: bool,
    allocated_bytes: u64,
    pages_touched: u64,
    checksum: u8,
}

fn usage_text() -> &'static str {
    concat!(
        "aoqi-mock-engine - deterministic memory-growth and crash simulator\n",
        "\n",
        "USAGE:\n",
        "  aoqi-mock-engine [OPTIONS]\n",
        "\n",
        "OPTIONS:\n",
        "  --grow-mb-per-sec <U64>   Touch real 4KB pages every 100ms at this MiB/s rate [default: 80]\n",
        "  --max-mb <U64>            Maximum allocated memory cap in MiB [default: 2048]\n",
        "  --hold-sec <U64>          Total lifetime in seconds before exiting [default: 60]\n",
        "  --exit-code <I32>         Exit code when lifetime completes [default: 0]\n",
        "  --crash-after-sec <U64>   Exit immediately with a non-zero code after N seconds\n",
        "  --steady-mb <U64>         Initial baseline allocation in MiB [default: 0]\n",
        "  -h, --help                Print help information\n",
        "\n",
        "Unrecognised flags (e.g. --account, --ipc-port, --ipc-token, --root, or Ruffle flags)\n",
        "are ignored for supervisor compatibility."
    )
}

fn parse_u64_arg(flag: &str, raw: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map_err(|e| format!("invalid value '{raw}' for {flag}: {e}"))
}

fn parse_i32_arg(flag: &str, raw: &str) -> Result<i32, String> {
    raw.parse::<i32>()
        .map_err(|e| format!("invalid value '{raw}' for {flag}: {e}"))
}

fn next_flag_value<'a>(
    args: &'a [String],
    index: &mut usize,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, String> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(format!("missing value for {flag}"));
        }
        return Ok(value);
    }
    let next_index = *index + 1;
    let value = args
        .get(next_index)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    *index = next_index;
    Ok(value.as_str())
}

fn parse_args<I, S>(iter: I) -> Result<ParseOutcome, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = iter.into_iter().map(Into::into).collect();
    let mut cfg = MockConfig::default();
    let mut i = 0;

    while i < args.len() {
        let token = args[i].as_str();
        if token == "-h" || token == "--help" {
            return Ok(ParseOutcome::Help);
        }

        let (flag, inline) = match token.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (token, None),
        };

        match flag {
            "--grow-mb-per-sec" => {
                let raw = next_flag_value(&args, &mut i, "--grow-mb-per-sec", inline)?;
                cfg.grow_mb_per_sec = parse_u64_arg("--grow-mb-per-sec", raw)?;
            }
            "--max-mb" => {
                let raw = next_flag_value(&args, &mut i, "--max-mb", inline)?;
                cfg.max_mb = parse_u64_arg("--max-mb", raw)?;
            }
            "--hold-sec" | "--max-secs" => {
                let raw = next_flag_value(&args, &mut i, flag, inline)?;
                cfg.hold_sec = parse_u64_arg(flag, raw)?;
            }
            "--exit-code" => {
                let raw = next_flag_value(&args, &mut i, "--exit-code", inline)?;
                cfg.exit_code = parse_i32_arg("--exit-code", raw)?;
            }
            "--crash-after-sec" => {
                let raw = next_flag_value(&args, &mut i, "--crash-after-sec", inline)?;
                cfg.crash_after_sec = Some(parse_u64_arg("--crash-after-sec", raw)?);
            }
            "--steady-mb" => {
                let raw = next_flag_value(&args, &mut i, "--steady-mb", inline)?;
                cfg.steady_mb = parse_u64_arg("--steady-mb", raw)?;
            }
            _ => {
                // Ignore supervisor metadata and Ruffle pass-through arguments.
            }
        }

        i += 1;
    }

    Ok(ParseOutcome::Run(cfg))
}

#[inline]
fn align_down_to_page(bytes: u64) -> u64 {
    let page = PAGE_SIZE as u64;
    (bytes / page) * page
}

/// Computes the nominal page-aligned allocation size for a single tick of
/// `tick_ms` milliseconds at `grow_mb_per_sec` MiB/s.
fn nominal_tick_bytes(grow_mb_per_sec: u64, tick_ms: u64) -> u64 {
    let bytes_per_sec = (grow_mb_per_sec as u128) * (BYTES_PER_MIB as u128);
    let raw = bytes_per_sec.saturating_mul(tick_ms as u128) / 1_000u128;
    let clamped = raw.min(u64::MAX as u128) as u64;
    align_down_to_page(clamped)
}

/// Computes the cumulative page-aligned byte target at `elapsed` wall time,
/// clamped to `cfg.max_mb`.
fn target_bytes_at(elapsed: Duration, cfg: &MockConfig) -> u64 {
    let max_bytes = (cfg.max_mb as u128) * (BYTES_PER_MIB as u128);
    let base_bytes = (cfg.steady_mb as u128) * (BYTES_PER_MIB as u128);
    let bytes_per_sec = (cfg.grow_mb_per_sec as u128) * (BYTES_PER_MIB as u128);
    let grown_bytes = bytes_per_sec.saturating_mul(elapsed.as_nanos()) / 1_000_000_000u128;
    let total = base_bytes
        .saturating_add(grown_bytes)
        .min(max_bytes)
        .min(u64::MAX as u128) as u64;
    align_down_to_page(total)
}

/// Computes the additional page-aligned bytes to allocate right now so total
/// allocated bytes track `target_bytes_at(elapsed, cfg)` without exceeding the
/// configured cap.
fn next_allocation_bytes(elapsed: Duration, allocated_bytes: u64, cfg: &MockConfig) -> u64 {
    let target = target_bytes_at(elapsed, cfg);
    align_down_to_page(target.saturating_sub(allocated_bytes))
}

/// Splits a byte delta into page-aligned chunk lengths capped at
/// `max_chunk_bytes` so large allocations do not require one huge contiguous
/// reservation.
fn split_into_chunks(total_bytes: u64, max_chunk_bytes: usize) -> Vec<usize> {
    if total_bytes == 0 || max_chunk_bytes == 0 {
        return Vec::new();
    }
    let aligned_cap = ((max_chunk_bytes / PAGE_SIZE) * PAGE_SIZE).max(PAGE_SIZE) as u64;
    let mut remaining = total_bytes;
    let mut chunks = Vec::new();
    while remaining > 0 {
        let take = remaining.min(aligned_cap);
        chunks.push(take as usize);
        remaining -= take;
    }
    chunks
}

/// Touches every 4KB page in `buf` with a non-zero byte so Windows commits and
/// faults the private pages into `PrivateUsage` / `WorkingSet`.
fn touch_pages(buf: &mut [u8], seed: u8) -> (usize, u8) {
    if buf.is_empty() {
        return (0, 0);
    }
    let mut pages = 0usize;
    let mut checksum = 0u8;
    for offset in (0..buf.len()).step_by(PAGE_SIZE) {
        let value = seed.wrapping_add((pages as u8).wrapping_mul(31)) | 1;
        buf[offset] = value;
        checksum ^= buf[offset];
        pages += 1;
    }
    black_box(buf.as_ptr());
    (pages, checksum)
}

fn crash_exit_code(cfg: &MockConfig) -> i32 {
    if cfg.exit_code != 0 {
        cfg.exit_code
    } else {
        DEFAULT_CRASH_EXIT_CODE
    }
}

fn earliest_deadline(cfg: &MockConfig) -> Duration {
    let hold = Duration::from_secs(cfg.hold_sec);
    match cfg.crash_after_sec {
        Some(crash_sec) => hold.min(Duration::from_secs(crash_sec)),
        None => hold,
    }
}

fn decide_action(elapsed: Duration, cfg: &MockConfig) -> LoopAction {
    if let Some(crash_sec) = cfg.crash_after_sec {
        if elapsed >= Duration::from_secs(crash_sec) {
            return LoopAction::Crash(crash_exit_code(cfg));
        }
    }
    if elapsed >= Duration::from_secs(cfg.hold_sec) {
        return LoopAction::Finish(cfg.exit_code);
    }
    LoopAction::Continue
}

fn next_sleep_duration(elapsed: Duration, tick_remaining: Duration, cfg: &MockConfig) -> Duration {
    let until_deadline = earliest_deadline(cfg).saturating_sub(elapsed);
    tick_remaining.min(until_deadline)
}

fn allocate_and_touch(
    chunks: &mut Vec<Vec<u8>>,
    bytes_to_allocate: u64,
    seed: &mut u8,
) -> (u64, u64, u8, bool) {
    let mut allocated = 0u64;
    let mut pages = 0u64;
    let mut checksum = 0u8;

    for chunk_len in split_into_chunks(bytes_to_allocate, MAX_CHUNK_BYTES) {
        let mut buf = Vec::new();
        if buf.try_reserve_exact(chunk_len).is_err() {
            return (allocated, pages, checksum, true);
        }
        buf.resize(chunk_len, 0);
        let (touched, chunk_sum) = touch_pages(&mut buf, *seed);
        *seed = seed.wrapping_add(1);
        chunks.push(buf);
        allocated = allocated.saturating_add(chunk_len as u64);
        pages = pages.saturating_add(touched as u64);
        checksum ^= chunk_sum;
    }

    (allocated, pages, checksum, false)
}

fn run(cfg: &MockConfig) -> RunOutcome {
    let tick_bytes = nominal_tick_bytes(cfg.grow_mb_per_sec, TICK_MS);
    let tick_pages = tick_bytes / (PAGE_SIZE as u64);
    let max_bytes = (cfg.max_mb as u128)
        .saturating_mul(BYTES_PER_MIB as u128)
        .min(u64::MAX as u128) as u64;

    println!(
        "[aoqi-mock-engine] pid={} grow_mb_per_sec={} ({} bytes / {} pages per {}ms) \
         max_mb={} hold_sec={} exit_code={} crash_after_sec={} steady_mb={}",
        std::process::id(),
        cfg.grow_mb_per_sec,
        tick_bytes,
        tick_pages,
        TICK_MS,
        cfg.max_mb,
        cfg.hold_sec,
        cfg.exit_code,
        cfg.crash_after_sec
            .map(|s| s.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        cfg.steady_mb,
    );

    let start = Instant::now();
    let mut next_tick_at = start + TICK_DURATION;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut allocated_bytes: u64 = 0;
    let mut pages_touched: u64 = 0;
    let mut checksum: u8 = 0;
    let mut seed: u8 = 1;
    let mut cap_logged = false;
    let mut oom_stopped = false;
    let mut last_logged_sec: u64 = 0;

    loop {
        let elapsed = start.elapsed();
        match decide_action(elapsed, cfg) {
            LoopAction::Crash(code) => {
                println!(
                    "[aoqi-mock-engine] simulated crash at {:.2}s; held={:.2} MiB pages={} \
                     checksum=0x{:02x} exit_code={}",
                    elapsed.as_secs_f64(),
                    allocated_bytes as f64 / BYTES_PER_MIB as f64,
                    pages_touched,
                    checksum,
                    code,
                );
                black_box(&chunks);
                return RunOutcome {
                    exit_code: code,
                    crashed: true,
                    allocated_bytes,
                    pages_touched,
                    checksum,
                };
            }
            LoopAction::Finish(code) => {
                println!(
                    "[aoqi-mock-engine] clean exit at {:.2}s; held={:.2} MiB pages={} \
                     checksum=0x{:02x} exit_code={}",
                    elapsed.as_secs_f64(),
                    allocated_bytes as f64 / BYTES_PER_MIB as f64,
                    pages_touched,
                    checksum,
                    code,
                );
                black_box(&chunks);
                return RunOutcome {
                    exit_code: code,
                    crashed: false,
                    allocated_bytes,
                    pages_touched,
                    checksum,
                };
            }
            LoopAction::Continue => {}
        }

        if !oom_stopped {
            let delta = next_allocation_bytes(elapsed, allocated_bytes, cfg);
            if delta > 0 {
                let (added, touched, sum, hit_oom) =
                    allocate_and_touch(&mut chunks, delta, &mut seed);
                allocated_bytes = allocated_bytes.saturating_add(added);
                pages_touched = pages_touched.saturating_add(touched);
                checksum ^= sum;
                if hit_oom {
                    oom_stopped = true;
                    eprintln!(
                        "[aoqi-mock-engine] allocation rejected by OS at {:.2} MiB; holding current allocation",
                        allocated_bytes as f64 / BYTES_PER_MIB as f64,
                    );
                }
            }
        }

        if !cap_logged && max_bytes > 0 && allocated_bytes >= max_bytes {
            cap_logged = true;
            println!(
                "[aoqi-mock-engine] reached max cap {:.2} MiB at {:.2}s; holding until exit",
                allocated_bytes as f64 / BYTES_PER_MIB as f64,
                elapsed.as_secs_f64(),
            );
        }

        let elapsed_sec = elapsed.as_secs();
        if elapsed_sec > last_logged_sec {
            last_logged_sec = elapsed_sec;
            println!(
                "[aoqi-mock-engine] t={}s held={:.2}/{} MiB pages={}",
                elapsed_sec,
                allocated_bytes as f64 / BYTES_PER_MIB as f64,
                cfg.max_mb,
                pages_touched,
            );
        }

        let now = Instant::now();
        while next_tick_at <= now {
            next_tick_at += TICK_DURATION;
        }
        let tick_remaining = next_tick_at.saturating_duration_since(now);
        let sleep_dur = next_sleep_duration(now.saturating_duration_since(start), tick_remaining, cfg);
        if !sleep_dur.is_zero() {
            std::thread::sleep(sleep_dur);
        }
    }
}

fn flush_stdio() {
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
}

fn main() {
    let outcome = match parse_args(std::env::args().skip(1)) {
        Ok(ParseOutcome::Help) => {
            println!("{}", usage_text());
            flush_stdio();
            std::process::exit(0);
        }
        Ok(ParseOutcome::Run(cfg)) => run(&cfg),
        Err(err) => {
            eprintln!("[aoqi-mock-engine] argument error: {err}\n\n{}", usage_text());
            flush_stdio();
            std::process::exit(2);
        }
    };

    flush_stdio();
    std::process::exit(outcome.exit_code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults_with_empty_args() {
        let parsed = parse_args(Vec::<&str>::new()).expect("empty args should parse");
        assert_eq!(
            parsed,
            ParseOutcome::Run(MockConfig {
                grow_mb_per_sec: 80,
                max_mb: 2048,
                hold_sec: 60,
                exit_code: 0,
                crash_after_sec: None,
                steady_mb: 0,
            })
        );
    }

    #[test]
    fn parse_all_flags_space_and_equals_forms() {
        let parsed = parse_args([
            "--grow-mb-per-sec",
            "120",
            "--max-mb=512",
            "--hold-sec",
            "45",
            "--exit-code",
            "-3",
            "--crash-after-sec=7",
            "--steady-mb",
            "32",
        ])
        .expect("valid flags should parse");

        assert_eq!(
            parsed,
            ParseOutcome::Run(MockConfig {
                grow_mb_per_sec: 120,
                max_mb: 512,
                hold_sec: 45,
                exit_code: -3,
                crash_after_sec: Some(7),
                steady_mb: 32,
            })
        );
    }

    #[test]
    fn parse_ignores_supervisor_and_ruffle_passthrough_flags() {
        let parsed = parse_args([
            "--account",
            "qa_slot",
            "--ipc-port",
            "20001",
            "--ipc-token",
            "secret_tok_123",
            "--root",
            r"E:\aoqi-root",
            "--graphics",
            "vulkan",
            "--fullscreen",
            "--grow-mb-per-sec",
            "64",
            "--hold-sec",
            "15",
            "--crash-after-sec",
            "4",
        ])
        .expect("supervisor + mock flags should parse");

        assert_eq!(
            parsed,
            ParseOutcome::Run(MockConfig {
                grow_mb_per_sec: 64,
                max_mb: 2048,
                hold_sec: 15,
                exit_code: 0,
                crash_after_sec: Some(4),
                steady_mb: 0,
            })
        );
    }

    #[test]
    fn parse_legacy_max_secs_alias_and_help() {
        let legacy = parse_args(["--max-secs", "25"]).expect("legacy --max-secs should parse");
        assert_eq!(
            legacy,
            ParseOutcome::Run(MockConfig {
                hold_sec: 25,
                ..MockConfig::default()
            })
        );

        assert_eq!(parse_args(["--help"]), Ok(ParseOutcome::Help));
        assert_eq!(parse_args(["-h"]), Ok(ParseOutcome::Help));
    }

    #[test]
    fn parse_rejects_missing_or_invalid_values() {
        assert!(parse_args(["--grow-mb-per-sec"]).is_err());
        assert!(parse_args(["--grow-mb-per-sec="]).is_err());
        assert!(parse_args(["--grow-mb-per-sec", "abc"]).is_err());
        assert!(parse_args(["--grow-mb-per-sec", "-10"]).is_err());
        assert!(parse_args(["--max-mb", "not_a_number"]).is_err());
        assert!(parse_args(["--hold-sec"]).is_err());
        assert!(parse_args(["--exit-code", "nope"]).is_err());
        assert!(parse_args(["--crash-after-sec", "1.5"]).is_err());
    }

    #[test]
    fn nominal_tick_bytes_math_for_100ms_ticks() {
        // Default 80 MiB/s => exact 8 MiB (2048 x 4KB pages) per 100ms tick.
        assert_eq!(nominal_tick_bytes(80, 100), 8 * BYTES_PER_MIB);
        assert_eq!(nominal_tick_bytes(80, 100) / PAGE_SIZE as u64, 2048);

        // 10 MiB/s => exact 1 MiB (256 pages) per 100ms tick.
        assert_eq!(nominal_tick_bytes(10, 100), BYTES_PER_MIB);

        // 5 MiB/s => exact 512 KiB (128 pages) per 100ms tick.
        assert_eq!(nominal_tick_bytes(5, 100), 512 * 1024);

        // 1 MiB/s => 104,857.6 bytes -> 25 full 4KB pages = 102,400 bytes.
        assert_eq!(nominal_tick_bytes(1, 100), 25 * PAGE_SIZE as u64);

        // Zero growth => 0 bytes.
        assert_eq!(nominal_tick_bytes(0, 100), 0);
    }

    #[test]
    fn target_and_delta_math_tracks_rate_without_drift_and_respects_cap() {
        let cfg = MockConfig {
            grow_mb_per_sec: 1,
            max_mb: 3,
            hold_sec: 10,
            exit_code: 0,
            crash_after_sec: None,
            steady_mb: 0,
        };

        // Simulate 10 ticks of 100ms at 1 MiB/s; fractional per-tick remainder must
        // converge to exactly 1 MiB at t = 1.0s with every step page-aligned.
        let mut allocated = 0u64;
        for tick in 1..=10u64 {
            let elapsed = Duration::from_millis(tick * 100);
            let delta = next_allocation_bytes(elapsed, allocated, &cfg);
            assert_eq!(delta % PAGE_SIZE as u64, 0);
            assert!(delta > 0);
            allocated += delta;
        }
        assert_eq!(allocated, BYTES_PER_MIB);

        // At t = 10s, 10 MiB requested must clamp cleanly to max_mb = 3 MiB.
        let delta_to_cap = next_allocation_bytes(Duration::from_secs(10), allocated, &cfg);
        assert_eq!(delta_to_cap, 2 * BYTES_PER_MIB);
        allocated += delta_to_cap;
        assert_eq!(allocated, 3 * BYTES_PER_MIB);

        // Past cap, no further allocation occurs.
        assert_eq!(next_allocation_bytes(Duration::from_secs(20), allocated, &cfg), 0);
    }

    #[test]
    fn target_bytes_clamps_steady_mb_and_handles_extreme_values_without_overflow() {
        let capped_steady = MockConfig {
            grow_mb_per_sec: 80,
            max_mb: 64,
            steady_mb: 128,
            ..MockConfig::default()
        };
        assert_eq!(target_bytes_at(Duration::ZERO, &capped_steady), 64 * BYTES_PER_MIB);

        let extreme = MockConfig {
            grow_mb_per_sec: u64::MAX,
            max_mb: u64::MAX,
            steady_mb: u64::MAX,
            ..MockConfig::default()
        };
        let target = target_bytes_at(Duration::from_secs(1_000_000), &extreme);
        assert_eq!(target % PAGE_SIZE as u64, 0);
        assert!(target > 0);
    }

    #[test]
    fn split_into_chunks_bounds_and_preserves_total_bytes() {
        assert!(split_into_chunks(0, MAX_CHUNK_BYTES).is_empty());
        assert!(split_into_chunks(8 * BYTES_PER_MIB, 0).is_empty());

        let single = split_into_chunks(8 * BYTES_PER_MIB, MAX_CHUNK_BYTES);
        assert_eq!(single, vec![(8 * BYTES_PER_MIB) as usize]);

        let multi = split_into_chunks(40 * BYTES_PER_MIB, MAX_CHUNK_BYTES);
        assert_eq!(
            multi,
            vec![
                16 * BYTES_PER_MIB as usize,
                16 * BYTES_PER_MIB as usize,
                8 * BYTES_PER_MIB as usize,
            ]
        );
        let sum: u64 = multi.iter().map(|&n| n as u64).sum();
        assert_eq!(sum, 40 * BYTES_PER_MIB);
        assert!(multi.iter().all(|&n| n % PAGE_SIZE == 0));
    }

    #[test]
    fn touch_pages_writes_nonzero_to_every_4kb_page() {
        let mut empty = Vec::new();
        assert_eq!(touch_pages(&mut empty, 1), (0, 0));

        let mut buf = vec![0u8; 4 * PAGE_SIZE];
        let (pages, _checksum) = touch_pages(&mut buf, 7);
        assert_eq!(pages, 4);
        for page_idx in 0..4 {
            assert_ne!(buf[page_idx * PAGE_SIZE], 0);
        }

        // Non-multiple length still touches the trailing partial page.
        let mut partial = vec![0u8; PAGE_SIZE + 1];
        let (partial_pages, _) = touch_pages(&mut partial, 3);
        assert_eq!(partial_pages, 2);
        assert_ne!(partial[0], 0);
        assert_ne!(partial[PAGE_SIZE], 0);
    }

    #[test]
    fn lifecycle_decisions_and_sleep_clamping() {
        let clean_cfg = MockConfig {
            hold_sec: 10,
            exit_code: 0,
            crash_after_sec: None,
            ..MockConfig::default()
        };
        assert_eq!(decide_action(Duration::from_secs(9), &clean_cfg), LoopAction::Continue);
        assert_eq!(decide_action(Duration::from_secs(10), &clean_cfg), LoopAction::Finish(0));
        assert_eq!(
            next_sleep_duration(Duration::from_millis(9_960), TICK_DURATION, &clean_cfg),
            Duration::from_millis(40)
        );

        let crash_default_code = MockConfig {
            hold_sec: 60,
            exit_code: 0,
            crash_after_sec: Some(5),
            ..MockConfig::default()
        };
        assert_eq!(
            decide_action(Duration::from_millis(4_999), &crash_default_code),
            LoopAction::Continue
        );
        assert_eq!(
            decide_action(Duration::from_secs(5), &crash_default_code),
            LoopAction::Crash(DEFAULT_CRASH_EXIT_CODE)
        );
        assert_eq!(
            next_sleep_duration(Duration::from_millis(4_950), TICK_DURATION, &crash_default_code),
            Duration::from_millis(50)
        );

        let crash_custom_code = MockConfig {
            hold_sec: 5,
            exit_code: 42,
            crash_after_sec: Some(5),
            ..MockConfig::default()
        };
        // Crash takes precedence when equal to hold_sec and preserves non-zero exit code.
        assert_eq!(
            decide_action(Duration::from_secs(5), &crash_custom_code),
            LoopAction::Crash(42)
        );

        let finish_before_crash = MockConfig {
            hold_sec: 3,
            exit_code: 7,
            crash_after_sec: Some(10),
            ..MockConfig::default()
        };
        assert_eq!(
            decide_action(Duration::from_secs(3), &finish_before_crash),
            LoopAction::Finish(7)
        );
    }

    #[test]
    fn run_handles_immediate_clean_exit_and_immediate_crash() {
        let clean = run(&MockConfig {
            grow_mb_per_sec: 80,
            max_mb: 16,
            hold_sec: 0,
            exit_code: 9,
            crash_after_sec: None,
            steady_mb: 0,
        });
        assert!(!clean.crashed);
        assert_eq!(clean.exit_code, 9);
        assert_eq!(clean.allocated_bytes, 0);

        let crash = run(&MockConfig {
            grow_mb_per_sec: 80,
            max_mb: 16,
            hold_sec: 60,
            exit_code: 0,
            crash_after_sec: Some(0),
            steady_mb: 0,
        });
        assert!(crash.crashed);
        assert_ne!(crash.exit_code, 0);
    }
}
