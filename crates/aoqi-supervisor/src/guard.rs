//! Deterministic memory-pressure, hang-detection, and sliding-window restart
//! circuit-breaker state machines.
//!
//! All types in this module are pure and accept injected [`Instant`] /
//! [`Duration`] values so policy invariants can be exhaustively tested without
//! wall-clock sleeps or Win32 side effects.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use aoqi_win32::Responsiveness;

/// Number of consecutive hung responsiveness probes required to trigger a
/// recovery restart.
pub const HANG_SAMPLES_TO_RESTART: u32 = 2;

/// Decision emitted by [`MemoryGuard::observe`] for a single memory sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardAction {
    /// Private commit is below the soft threshold.
    Normal,
    /// Private commit is at or above the soft threshold (or inside the startup
    /// grace period / trim cooldown / hard-limit sustain ramp).
    Soft,
    /// Private commit is at or above the soft threshold and a throttled
    /// working-set trim should be requested.
    Trim,
    /// Private commit remained at or above the hard threshold for
    /// `sustain_samples` consecutive samples after the startup grace period.
    Restart,
}

/// Pure memory-pressure state machine ported verbatim from the proven v1
/// supervisor.
#[derive(Debug, Clone)]
pub struct MemoryGuard {
    soft_limit: u64,
    hard_limit: u64,
    sustain_samples: u32,
    grace: Duration,
    trim_interval: Duration,
    consecutive_high: u32,
    last_trim: Option<Instant>,
}

impl MemoryGuard {
    /// Creates a new memory guard.
    ///
    /// Enforces `hard_limit >= soft_limit + 1` (saturating) and
    /// `sustain_samples >= 1`.
    pub fn new(
        soft_limit: u64,
        hard_limit: u64,
        sustain_samples: u32,
        grace: Duration,
        trim_interval: Duration,
    ) -> Self {
        Self {
            soft_limit,
            hard_limit: hard_limit.max(soft_limit.saturating_add(1)),
            sustain_samples: sustain_samples.max(1),
            grace,
            trim_interval,
            consecutive_high: 0,
            last_trim: None,
        }
    }

    /// Resets per-process counters (consecutive high samples and trim throttle).
    pub fn reset(&mut self) {
        self.consecutive_high = 0;
        self.last_trim = None;
    }

    /// Updates soft/hard thresholds dynamically, enforcing
    /// `hard_limit >= soft_limit + 1` and clearing stale consecutive-high counts.
    pub fn update_limits(&mut self, soft_limit: u64, hard_limit: u64) {
        self.soft_limit = soft_limit;
        self.hard_limit = hard_limit.max(soft_limit.saturating_add(1));
        self.consecutive_high = 0;
    }

    pub fn soft_limit(&self) -> u64 {
        self.soft_limit
    }

    pub fn hard_limit(&self) -> u64 {
        self.hard_limit
    }

    pub fn sustain_samples(&self) -> u32 {
        self.sustain_samples
    }

    pub fn grace(&self) -> Duration {
        self.grace
    }

    pub fn trim_interval(&self) -> Duration {
        self.trim_interval
    }

    pub fn consecutive_high(&self) -> u32 {
        self.consecutive_high
    }

    /// Evaluates one private-commit sample.
    ///
    /// `consecutive_high` counts consecutive observations at or above
    /// `hard_limit`. `now` is injected so callers and tests need no wall-clock
    /// sleeps.
    pub fn observe(
        &mut self,
        private_bytes: u64,
        uptime: Duration,
        now: Instant,
        trim_enabled: bool,
    ) -> GuardAction {
        if private_bytes >= self.hard_limit {
            self.consecutive_high = self.consecutive_high.saturating_add(1);
        } else {
            self.consecutive_high = 0;
        }

        if uptime < self.grace {
            return if private_bytes >= self.soft_limit {
                GuardAction::Soft
            } else {
                GuardAction::Normal
            };
        }

        if self.consecutive_high >= self.sustain_samples {
            return GuardAction::Restart;
        }

        if private_bytes < self.soft_limit {
            return GuardAction::Normal;
        }

        let due = self
            .last_trim
            .map(|t| now.saturating_duration_since(t) >= self.trim_interval)
            .unwrap_or(true);
        if trim_enabled && due {
            self.last_trim = Some(now);
            GuardAction::Trim
        } else {
            GuardAction::Soft
        }
    }
}

/// Sliding-window restart circuit breaker.
///
/// Permits at most `max_restarts` automatic restarts within `window`; once
/// reached, [`Self::try_record`] returns `false` until older timestamps age out
/// of the window.
#[derive(Debug, Clone)]
pub struct RestartCircuitBreaker {
    max_restarts: u32,
    window: Duration,
    restart_times: VecDeque<Instant>,
    total_restarts: u32,
}

impl RestartCircuitBreaker {
    pub fn new(max_restarts: u32, window: Duration) -> Self {
        Self {
            max_restarts,
            window,
            restart_times: VecDeque::new(),
            total_restarts: 0,
        }
    }

    /// Discards timestamps strictly older than `window` relative to `now`.
    pub fn prune(&mut self, now: Instant) {
        while let Some(&t) = self.restart_times.front() {
            if now.saturating_duration_since(t) > self.window {
                self.restart_times.pop_front();
            } else {
                break;
            }
        }
    }

    /// Returns the number of automatic restarts still inside the sliding window.
    pub fn active_count(&mut self, now: Instant) -> u32 {
        self.prune(now);
        self.restart_times.len() as u32
    }

    /// Returns `true` if another automatic restart at `now` would trip the
    /// circuit breaker.
    pub fn is_tripped(&mut self, now: Instant) -> bool {
        self.prune(now);
        self.restart_times.len() >= self.max_restarts as usize
    }

    /// Attempts to record an automatic restart at `now`.
    ///
    /// Returns `true` if the restart is allowed (and recorded), or `false` if
    /// the circuit breaker has tripped.
    pub fn try_record(&mut self, now: Instant) -> bool {
        self.prune(now);
        if self.restart_times.len() >= self.max_restarts as usize {
            return false;
        }
        self.restart_times.push_back(now);
        self.total_restarts = self.total_restarts.saturating_add(1);
        true
    }

    /// Clears the sliding-window history (used on explicit manual recovery from
    /// a circuit-broken `Failed` state) while preserving `total_restarts`.
    pub fn reset_window(&mut self) {
        self.restart_times.clear();
    }

    pub fn total_restarts(&self) -> u32 {
        self.total_restarts
    }

    pub fn max_restarts(&self) -> u32 {
        self.max_restarts
    }

    pub fn window(&self) -> Duration {
        self.window
    }
}

/// Decision emitted by [`HangDetector::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HangAction {
    Healthy,
    Warning { consecutive_hung: u32 },
    Restart { consecutive_hung: u32 },
}

/// Pure window-responsiveness hang detector.
///
/// Ignores probes during startup `grace` and never false-triggers on headless
/// processes that have never shown a visible window (`saw_window == false`).
#[derive(Debug, Clone)]
pub struct HangDetector {
    grace: Duration,
    threshold: u32,
    saw_window: bool,
    consecutive_hung: u32,
}

impl HangDetector {
    pub fn new(grace: Duration, threshold: u32) -> Self {
        Self {
            grace,
            threshold: threshold.max(1),
            saw_window: false,
            consecutive_hung: 0,
        }
    }

    pub fn reset(&mut self) {
        self.saw_window = false;
        self.consecutive_hung = 0;
    }

    pub fn saw_window(&self) -> bool {
        self.saw_window
    }

    pub fn consecutive_hung(&self) -> u32 {
        self.consecutive_hung
    }

    pub fn observe(&mut self, responsiveness: Responsiveness, uptime: Duration) -> HangAction {
        if uptime < self.grace {
            self.consecutive_hung = 0;
            return HangAction::Healthy;
        }

        match responsiveness {
            Responsiveness::Responsive => {
                self.saw_window = true;
                self.consecutive_hung = 0;
                return HangAction::Healthy;
            }
            Responsiveness::NoWindow => {
                if !self.saw_window {
                    return HangAction::Healthy;
                }
                self.consecutive_hung = self.consecutive_hung.saturating_add(1);
            }
            Responsiveness::Hung => {
                self.saw_window = true;
                self.consecutive_hung = self.consecutive_hung.saturating_add(1);
            }
        }

        if self.consecutive_hung >= self.threshold {
            HangAction::Restart {
                consecutive_hung: self.consecutive_hung,
            }
        } else {
            HangAction::Warning {
                consecutive_hung: self.consecutive_hung,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn guard() -> MemoryGuard {
        MemoryGuard::new(
            100 * MB,
            200 * MB,
            3,
            Duration::from_secs(10),
            Duration::from_secs(30),
        )
    }

    #[test]
    fn normal_memory_stays_normal() {
        let now = Instant::now();
        let mut g = guard();
        assert_eq!(
            g.observe(80 * MB, Duration::from_secs(30), now, true),
            GuardAction::Normal
        );
        assert_eq!(g.consecutive_high(), 0);
    }

    #[test]
    fn grace_period_prevents_restart_and_trim_while_tracking_high_samples() {
        let now = Instant::now();
        let mut g = guard();
        assert_eq!(
            g.observe(250 * MB, Duration::from_secs(2), now, true),
            GuardAction::Soft
        );
        assert_eq!(g.consecutive_high(), 1);
        assert_eq!(
            g.observe(250 * MB, Duration::from_secs(5), now, true),
            GuardAction::Soft
        );
        assert_eq!(g.consecutive_high(), 2);
        assert_eq!(
            g.observe(250 * MB, Duration::from_secs(9), now, true),
            GuardAction::Soft
        );
        assert_eq!(g.consecutive_high(), 3);
        // Normal memory inside grace period returns Normal and resets high count.
        assert_eq!(
            g.observe(50 * MB, Duration::from_secs(9), now, true),
            GuardAction::Normal
        );
        assert_eq!(g.consecutive_high(), 0);
    }

    #[test]
    fn hard_limit_requires_sustained_samples() {
        let now = Instant::now();
        let mut g = guard();
        let up = Duration::from_secs(30);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.consecutive_high(), 1);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.consecutive_high(), 2);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Restart);
        assert_eq!(g.consecutive_high(), 3);
    }

    #[test]
    fn dip_below_hard_limit_resets_counter() {
        let now = Instant::now();
        let mut g = guard();
        let up = Duration::from_secs(30);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.consecutive_high(), 2);
        assert_eq!(g.observe(150 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.consecutive_high(), 0);
        assert_eq!(g.observe(210 * MB, up, now, false), GuardAction::Soft);
        assert_eq!(g.consecutive_high(), 1);
    }

    #[test]
    fn trim_is_throttled_and_respects_trim_enabled() {
        let now = Instant::now();
        let mut g = guard();
        let up = Duration::from_secs(30);

        // Disabled trim produces Soft even when interval has elapsed.
        assert_eq!(g.observe(150 * MB, up, now, false), GuardAction::Soft);

        // First enabled observation trims immediately.
        assert_eq!(g.observe(150 * MB, up, now, true), GuardAction::Trim);
        // Within cooldown (< 30s) returns Soft.
        assert_eq!(
            g.observe(150 * MB, up, now + Duration::from_secs(29), true),
            GuardAction::Soft
        );
        // At/after cooldown (>= 30s) trims again.
        assert_eq!(
            g.observe(150 * MB, up, now + Duration::from_secs(30), true),
            GuardAction::Trim
        );
        // Reset allows an immediate trim again.
        g.reset();
        assert_eq!(
            g.observe(150 * MB, up, now + Duration::from_secs(31), true),
            GuardAction::Trim
        );
    }

    #[test]
    fn update_limits_enforces_hard_gt_soft_and_clears_counter() {
        let now = Instant::now();
        let mut g = guard();
        let up = Duration::from_secs(30);
        g.observe(210 * MB, up, now, false);
        g.observe(210 * MB, up, now, false);
        assert_eq!(g.consecutive_high(), 2);

        g.update_limits(300 * MB, 250 * MB);
        assert_eq!(g.soft_limit(), 300 * MB);
        assert_eq!(g.hard_limit(), 300 * MB + 1);
        assert_eq!(g.consecutive_high(), 0);
        assert_eq!(g.observe(210 * MB, up, now, true), GuardAction::Normal);
    }

    #[test]
    fn circuit_breaker_trips_at_limit_and_recovers_after_window_expiry() {
        let t0 = Instant::now();
        let mut cb = RestartCircuitBreaker::new(3, Duration::from_secs(60));

        assert!(cb.try_record(t0));
        assert!(cb.try_record(t0 + Duration::from_secs(10)));
        assert!(cb.try_record(t0 + Duration::from_secs(20)));
        assert_eq!(cb.active_count(t0 + Duration::from_secs(20)), 3);
        assert_eq!(cb.total_restarts(), 3);

        // 4th restart within window must trip.
        assert!(cb.is_tripped(t0 + Duration::from_secs(59)));
        assert!(!cb.try_record(t0 + Duration::from_secs(60)));
        assert_eq!(cb.total_restarts(), 3);

        // At t0 + 61s, the first timestamp (t0) has aged out (> 60s).
        assert_eq!(cb.active_count(t0 + Duration::from_secs(61)), 2);
        assert!(!cb.is_tripped(t0 + Duration::from_secs(61)));
        assert!(cb.try_record(t0 + Duration::from_secs(61)));
        assert_eq!(cb.active_count(t0 + Duration::from_secs(61)), 3);
        assert_eq!(cb.total_restarts(), 4);

        // After all timestamps expire, window count returns to 0 while total stays 4.
        assert_eq!(cb.active_count(t0 + Duration::from_secs(200)), 0);
        assert_eq!(cb.total_restarts(), 4);
    }

    #[test]
    fn circuit_breaker_zero_max_always_trips_and_reset_window_keeps_total() {
        let now = Instant::now();
        let mut cb_zero = RestartCircuitBreaker::new(0, Duration::from_secs(60));
        assert!(cb_zero.is_tripped(now));
        assert!(!cb_zero.try_record(now));
        assert_eq!(cb_zero.total_restarts(), 0);

        let mut cb = RestartCircuitBreaker::new(1, Duration::from_secs(60));
        assert!(cb.try_record(now));
        assert!(cb.is_tripped(now));
        cb.reset_window();
        assert!(!cb.is_tripped(now));
        assert_eq!(cb.total_restarts(), 1);
    }

    #[test]
    fn hang_detector_requires_two_consecutive_samples_after_grace_and_ignores_headless() {
        let mut detector = HangDetector::new(Duration::from_secs(10), HANG_SAMPLES_TO_RESTART);

        // Headless process without any window stays healthy forever.
        for sec in 0..30 {
            assert_eq!(
                detector.observe(Responsiveness::NoWindow, Duration::from_secs(sec)),
                HangAction::Healthy
            );
        }
        assert!(!detector.saw_window());

        // Hung probes during startup grace period are ignored.
        assert_eq!(
            detector.observe(Responsiveness::Hung, Duration::from_secs(5)),
            HangAction::Healthy
        );
        assert_eq!(detector.consecutive_hung(), 0);

        // After grace: 1st Hung warns, Responsive resets, then 2 consecutive Hung restarts.
        assert_eq!(
            detector.observe(Responsiveness::Hung, Duration::from_secs(15)),
            HangAction::Warning {
                consecutive_hung: 1
            }
        );
        assert_eq!(
            detector.observe(Responsiveness::Responsive, Duration::from_secs(17)),
            HangAction::Healthy
        );
        assert_eq!(detector.consecutive_hung(), 0);
        assert!(detector.saw_window());

        assert_eq!(
            detector.observe(Responsiveness::Hung, Duration::from_secs(19)),
            HangAction::Warning {
                consecutive_hung: 1
            }
        );
        assert_eq!(
            detector.observe(Responsiveness::Hung, Duration::from_secs(21)),
            HangAction::Restart {
                consecutive_hung: 2
            }
        );
    }
}
