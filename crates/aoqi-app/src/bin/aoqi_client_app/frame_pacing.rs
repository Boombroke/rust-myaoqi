//! Rolling main swapchain intervals, sampled only after queue.present returns.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use aoqi_protocol::PresentStats;

#[derive(Clone, Copy)]
struct Submission {
    at: Instant,
    swf: u64,
    output: u64,
}

#[derive(Default)]
pub(super) struct FramePacing {
    submissions: VecDeque<Submission>,
}

impl FramePacing {
    pub fn reset(&mut self) {
        self.submissions.clear();
    }

    fn expire(&mut self, now: Instant) {
        // Retain the interval straddling the start of the window, including a
        // single slow frame even if the stall itself lasted longer than 5 s.
        while self
            .submissions
            .get(1)
            .is_some_and(|s| now.duration_since(s.at) >= Duration::from_secs(5))
        {
            self.submissions.pop_front();
        }
    }

    pub fn record(&mut self, at: Instant, (swf, output): (u64, u64)) {
        if self
            .submissions
            .back()
            .is_some_and(|last| swf < last.swf || output < last.output)
        {
            self.reset();
        }
        self.expire(at);
        if self.submissions.len() >= 2048 {
            self.submissions.pop_front();
        }
        self.submissions.push_back(Submission { at, swf, output });
    }

    pub fn sample(&mut self, now: Instant) -> PresentStats {
        self.expire(now);
        let Some(first) = self.submissions.front() else {
            return PresentStats::default();
        };
        let last = self.submissions.back().unwrap();
        let seconds = last.at.duration_since(first.at).as_secs_f32();
        if seconds <= 0.0 {
            return PresentStats::default();
        }
        let mut intervals = self
            .submissions
            .iter()
            .zip(self.submissions.iter().skip(1))
            .map(|(a, b)| b.at.duration_since(a.at).as_secs_f32() * 1000.0)
            .collect::<Vec<_>>();
        intervals.sort_unstable_by(f32::total_cmp);
        let n = intervals.len();
        let percentile = |p| intervals[(n * p + 99usize) / 100 - 1];
        PresentStats {
            interval_count: n as u32,
            elapsed_ms: seconds * 1000.0,
            present_fps: n as f32 / seconds,
            output_fps: (last.output - first.output) as f32 / seconds,
            swf_fps: (last.swf - first.swf) as f32 / seconds,
            p95_ms: percentile(95),
            p99_ms: percentile(99),
            max_ms: intervals[n - 1],
            over_50_ms: intervals.iter().filter(|&&ms| ms > 50.0).count() as u32,
            over_100_ms: intervals.iter().filter(|&&ms| ms > 100.0).count() as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_do_not_count_as_swf_or_engine_output_and_reset_breaks_the_chain() {
        let mut meter = FramePacing::default();
        let start = Instant::now();
        for (ms, counts) in [(0, (8, 10)), (20, (8, 11)), (40, (8, 11)), (200, (9, 12))] {
            meter.record(start + Duration::from_millis(ms), counts);
        }
        let now = start + Duration::from_millis(200);
        let s = meter.sample(now);
        assert_eq!((s.present_fps, s.swf_fps, s.output_fps), (15.0, 5.0, 10.0));
        assert_eq!((s.p95_ms, s.p99_ms, s.max_ms), (160.0, 160.0, 160.0));
        assert_eq!((s.over_50_ms, s.over_100_ms), (1, 1));
        meter.reset();
        meter.record(now, (9, 12));
        assert_eq!(meter.sample(now).interval_count, 0);
    }

    #[test]
    fn stalls_expire_and_engine_replacement_cannot_underflow_counters() {
        let mut meter = FramePacing::default();
        let start = Instant::now();
        let now = start + Duration::from_secs(6);
        meter.record(start, (1, 1));
        meter.record(now, (2, 2));
        assert_eq!(meter.sample(now).over_100_ms, 1);
        assert_eq!(meter.sample(now + Duration::from_secs(5)).interval_count, 0);
        meter.record(now + Duration::from_secs(6), (0, 0));
        assert_eq!(meter.sample(now + Duration::from_secs(6)).interval_count, 0);
    }
}
