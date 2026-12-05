//! Bitrate adaptation for browser streams: turns str0m's send-side bandwidth
//! estimate (Google congestion control over TWCC feedback) into encoder targets.
//!
//! The user's bitrate is the ceiling. Below it the encoder follows the estimate,
//! leaving headroom for audio, RTP overhead and the pacer: str0m paces at 1.1× the
//! estimate, so a frame encoded at the full estimate would take a whole frame
//! interval to leave. Cuts apply at once; raises wait until the last change has
//! settled and grow by a bounded step, so one optimistic estimate can't flood a link.

use std::time::{Duration, Instant};

/// Share of the estimate the video encoder gets.
const VIDEO_SHARE: f64 = 0.8;
/// Lowest target; below this the picture is too poor to be worth keeping up.
pub const MIN_KBPS: u32 = 500;
/// Ignore changes smaller than this fraction of the current target.
const DEADBAND: f64 = 0.1;
/// Minimum time between cuts, so a burst of estimates doesn't reopen encoders repeatedly.
const CUT_INTERVAL: Duration = Duration::from_millis(500);
/// Minimum time after any change before raising.
const RAISE_INTERVAL: Duration = Duration::from_secs(2);
/// Largest single raise.
const RAISE_STEP: f64 = 1.25;

pub struct RateControl {
    max: u32,
    current: u32,
    changed: Instant,
    /// The latest estimate. str0m reports a steady one only every few seconds, so
    /// [`RateControl::poll`] re-applies it as the hold-off timers expire.
    estimate: Option<u64>,
}

impl RateControl {
    pub fn new(max_kbps: u32, now: Instant) -> Self {
        Self { max: max_kbps.max(MIN_KBPS), current: max_kbps.max(MIN_KBPS), changed: now, estimate: None }
    }

    #[cfg(test)]
    fn current(&self) -> u32 {
        self.current
    }

    /// Feed a bandwidth estimate; returns the new encoder target when it should change.
    pub fn on_estimate(&mut self, estimate_kbps: u64, now: Instant) -> Option<u32> {
        self.estimate = Some(estimate_kbps);
        self.poll(now)
    }

    /// Returns the new encoder target when the latest estimate calls for one now.
    pub fn poll(&mut self, now: Instant) -> Option<u32> {
        let estimate_kbps = self.estimate?;
        let want = ((estimate_kbps as f64 * VIDEO_SHARE) as u64).clamp(MIN_KBPS as u64, self.max as u64) as u32;
        let cur = self.current as f64;
        let since = now.saturating_duration_since(self.changed);
        let next = if (want as f64) < cur * (1.0 - DEADBAND) && since >= CUT_INTERVAL {
            want
        } else if (want as f64) > cur * (1.0 + DEADBAND) && since >= RAISE_INTERVAL {
            want.min((cur * RAISE_STEP) as u32)
        } else if want == self.max && self.current != self.max && since >= RAISE_INTERVAL {
            // Close the last gap to the ceiling even inside the deadband.
            want.min((cur * RAISE_STEP) as u32)
        } else {
            return None;
        };
        self.current = next;
        self.changed = now;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_estimate_within_limits() {
        let t0 = Instant::now();
        let mut rc = RateControl::new(20_000, t0);
        // Plenty of bandwidth: stay at the user's ceiling.
        assert_eq!(rc.on_estimate(100_000, t0 + Duration::from_secs(1)), None);
        // Congestion: cut straight to 80 % of the estimate.
        assert_eq!(rc.on_estimate(10_000, t0 + Duration::from_secs(2)), Some(8_000));
        // A second cut right after is held back...
        assert_eq!(rc.on_estimate(5_000, t0 + Duration::from_millis(2_200)), None);
        // ...until the cut interval passes.
        assert_eq!(rc.on_estimate(5_000, t0 + Duration::from_millis(2_600)), Some(4_000));
        // Never below the floor.
        assert_eq!(rc.on_estimate(100, t0 + Duration::from_secs(4)), Some(MIN_KBPS));
    }

    #[test]
    fn raises_slowly_back_to_the_ceiling() {
        let t0 = Instant::now();
        let mut rc = RateControl::new(10_000, t0);
        assert_eq!(rc.on_estimate(5_000, t0 + Duration::from_secs(1)), Some(4_000));
        // Recovery: not within 2 s of the cut.
        assert_eq!(rc.on_estimate(100_000, t0 + Duration::from_secs(2)), None);
        // Then 25 % steps, each 2 s apart, without needing new estimates.
        let mut t = t0 + Duration::from_secs(3);
        let mut steps = vec![];
        assert_eq!(rc.poll(t - Duration::from_millis(100)), None);
        while let Some(k) = rc.poll(t) {
            steps.push(k);
            assert_eq!(rc.poll(t + Duration::from_secs(1)), None);
            t += Duration::from_secs(2);
        }
        assert_eq!(steps, [5_000, 6_250, 7_812, 9_765, 10_000]);
        assert_eq!(rc.current(), 10_000);
    }

    #[test]
    fn small_wobbles_are_ignored() {
        let t0 = Instant::now();
        let mut rc = RateControl::new(10_000, t0);
        assert_eq!(rc.on_estimate(11_500, t0 + Duration::from_secs(5)), None, "80 % of 11.5 Mbps is 9.2 Mbps: within 10 %");
    }
}
