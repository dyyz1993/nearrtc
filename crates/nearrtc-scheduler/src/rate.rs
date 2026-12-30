//! Per-path paced send budget. Feedback windows are disjoint and use the
//! receiver clock. A constant clock offset cancels in the delay difference.
//! Start a new controller after a route or clock change.

use crate::{AdaptiveController, PolicyDecision, PolicyInput};

#[derive(Clone, Copy, Debug)]
pub struct DeliveryFeedback {
    /// Monotonic sender time at feedback arrival.
    pub now_us: u64,
    pub interval_us: u64,
    pub rtt_us: u64,
    /// Newly delivered bytes, excluding duplicates.
    pub received_bytes: u64,
    pub received_packets: u32,
    pub lost_packets: u32,
    /// Minimum (arrival - send) across received packets, not absolute latency.
    pub min_transit_us: Option<i64>,
}

#[derive(Debug)]
pub struct RateController {
    min: u64,
    max: u64,
    target: u64,
    last_us: Option<u64>,
    floor: Option<i64>,
    queue_us: u64,
    burst_video: bool,
    elevated_us: u64,
    last_cut: Option<u64>,
    ceiling: Option<f64>,
    loss: f64,
    loss_cap: Option<f64>,
}

impl RateController {
    pub fn new(min_bps: u64, start_bps: u64, max_bps: u64) -> Self {
        assert!(min_bps > 0 && min_bps <= max_bps);
        Self {
            min: min_bps,
            max: max_bps,
            target: start_bps.clamp(min_bps, max_bps),
            last_us: None,
            floor: None,
            queue_us: 0,
            burst_video: false,
            elevated_us: 0,
            last_cut: None,
            ceiling: None,
            loss: 0.0,
            loss_cap: None,
        }
    }

    /// For burst-paced video on jittery paths. Confirm small queues for
    /// one RTT before cutting. This can delay backoff on shallow buffers.
    pub fn for_burst_video(min_bps: u64, start_bps: u64, max_bps: u64) -> Self {
        Self {
            burst_video: true,
            ..Self::new(min_bps, start_bps, max_bps)
        }
    }

    pub fn target_bps(&self) -> u64 {
        self.target
    }

    pub fn queue_us(&self) -> Option<u64> {
        self.floor.map(|_| self.queue_us)
    }

    /// Ignore empty, inconsistent and replayed windows. A fully lost window
    /// must be reported explicitly; silence alone may be an idle desktop.
    pub fn update(&mut self, f: DeliveryFeedback) -> u64 {
        let count = u64::from(f.received_packets) + u64::from(f.lost_packets);
        if count == 0
            || f.interval_us == 0
            || self.last_us.is_some_and(|t| f.now_us <= t)
            || (f.received_packets > 0) != f.min_transit_us.is_some()
            || (f.received_packets > 0) != (f.received_bytes > 0)
        {
            return self.target;
        }
        self.last_us = Some(f.now_us);
        let old_queue = self.queue_us;
        if let Some(delay) = f.min_transit_us {
            let floor = delay.min(self.floor.unwrap_or(delay));
            self.floor = Some(floor);
            self.queue_us = delay.abs_diff(floor);
        }
        let delivered = f.received_bytes as f64 * 8e6 / f.interval_us as f64;
        let rate = self.target as f64;
        let loss = f.lost_packets as f64 / count as f64;
        self.loss += 0.25 * (loss - self.loss);
        if self.loss < 0.04 {
            self.loss_cap = None;
        }
        let horizon = f.rtt_us.max(f.interval_us);
        let cooling = self.last_cut.is_some_and(|t| f.now_us - t < horizon);
        // Once the queue starts draining, feedback still describes traffic
        // sent before the cut. Avoid compounding reductions every report.
        let growing = self.queue_us > old_queue.saturating_add(2_000);
        // A 60 Hz sender can bunch a frame's worth of work. Tolerate one
        // frame of transient delay, but react immediately beyond two.
        const FRAME_US: u64 = 1_000_000 / 60;
        self.elevated_us = if f.received_packets > 0 && self.queue_us > FRAME_US {
            self.elevated_us.saturating_add(f.interval_us)
        } else {
            0
        };
        let congested = if self.burst_video {
            self.queue_us > 2 * FRAME_US || self.elevated_us >= horizon
        } else {
            self.queue_us > 12_000 || (self.queue_us > 4_000 && growing)
        };
        let probe_limit = if self.burst_video {
            FRAME_US / 2
        } else {
            3_000
        };
        let startup_loss_limit = if self.burst_video { 0.04 } else { 0.02 };
        let next = if (f.received_packets == 0 || self.loss > 0.4) && !cooling {
            self.last_cut = Some(f.now_us);
            rate * 0.5
        } else if f.received_packets > 0
            && congested
            && (!cooling || delivered < rate * 0.6)
            && (growing || delivered < rate * 1.04)
        {
            self.ceiling = Some(delivered);
            self.last_cut = Some(f.now_us);
            // A sharp drop leaves roughly one RTT of excess traffic in
            // flight. Reserve service to drain it before probing again.
            let excess = rate / delivered.max(1.0) - 1.0;
            delivered.min(rate) * (0.90 - excess.max(0.0)).max(0.12)
        } else if self.queue_us <= probe_limit
            && old_queue > probe_limit
            && self.loss < 0.04
            && (!self.burst_video || self.ceiling.is_some())
        {
            // Return from the drain rate without repeating slow start.
            rate.max(0.9 * self.ceiling.unwrap_or(rate))
        } else if self.loss > 0.08 && self.loss_cap.is_none() && !cooling {
            // Back off once per loss episode. While the queue stays flat,
            // do not repeatedly halve for the same background erasure rate.
            // Keep the pre-loss ceiling until clean feedback returns.
            self.loss_cap = Some(rate);
            self.last_cut = Some(f.now_us);
            rate * (1.0 - self.loss.min(0.4))
        } else if cooling || self.queue_us > probe_limit || delivered < 0.80 * rate {
            rate
        } else if delivered > rate * 1.25
            && self.ceiling.is_none()
            && self.loss < startup_loss_limit
        {
            // A bursting media pacer can demonstrate spare capacity before
            // one full RTT of probing. Only trust it while the queue is flat
            // and before the first saturation event.
            (delivered * 0.95).min(rate * 1.4)
        } else {
            // Probe slowly near the last saturated delivery rate. Once above
            // it, accelerate again to discover newly available capacity.
            let near = self
                .ceiling
                .is_some_and(|c| rate > 0.94 * c && rate < 1.05 * c);
            let gain = if near { 0.025 } else { 0.32 };
            rate * (1.0 + gain * f.interval_us as f64 / horizon.max(100_000) as f64)
        };
        let bounded = next.min(self.loss_cap.unwrap_or(self.max as f64));
        self.target = (bounded.round() as u64).clamp(self.min, self.max);
        self.target
    }

    /// Apply the pacing cap in addition to the user's and path's limits.
    /// None means even the minimum tier cannot fit; do not send it anyway.
    pub fn media_plan(
        &self,
        controller: &mut AdaptiveController,
        now_ms: u64,
        input: &PolicyInput,
    ) -> Option<PolicyDecision> {
        let budget = input.user_budget_bps.min(self.target);
        let decision = controller.decide_at(
            now_ms,
            &PolicyInput {
                user_budget_bps: budget,
                ..*input
            },
        );
        (decision.total_bitrate_bps <= budget.min(decision.effective_capacity_bps))
            .then_some(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(index: u64, transit: i64) -> DeliveryFeedback {
        DeliveryFeedback {
            now_us: index * 50_000,
            interval_us: 50_000,
            rtt_us: 120_000,
            received_bytes: 25_000,
            received_packets: 20,
            lost_packets: 0,
            min_transit_us: Some(transit),
        }
    }

    fn controller() -> RateController {
        RateController::new(300_000, 4_000_000, 16_000_000)
    }

    #[test]
    fn demonstrated_burst_headroom_accelerates_startup_only_on_flat_queues() {
        let mut rate = controller();
        let burst = DeliveryFeedback {
            received_bytes: 37_500,
            ..sample(1, 0)
        };
        assert_eq!(rate.update(burst), 5_600_000);
        let queue = DeliveryFeedback {
            received_bytes: 60_000,
            ..sample(2, 8_000)
        };
        assert!(rate.update(queue) < 5_600_000);
    }

    #[test]
    fn distinguishes_jitter_from_a_standing_queue() {
        let mut rate = RateController::for_burst_video(300_000, 4_000_000, 16_000_000);
        let first = rate.update(sample(1, 0));
        let burst = DeliveryFeedback {
            received_bytes: 42_000,
            ..sample(2, 19_000)
        };
        assert_eq!(rate.update(burst), first);
        assert_eq!(rate.update(sample(3, 19_000)), first);
        assert!(rate.update(sample(4, 19_000)) < first);
    }

    #[test]
    fn video_drain_is_immediate_above_two_frames_and_resets_after_jitter() {
        let mut rate = RateController::for_burst_video(300_000, 4_000_000, 16_000_000);
        rate.update(sample(1, 0));
        for i in 2..8 {
            let before = rate.target_bps();
            let delay = if i % 3 == 0 { 0 } else { 18_000 };
            assert!(rate.update(sample(i, delay)) >= before);
        }
        let before = rate.target_bps();
        assert!(rate.update(sample(8, 40_000)) < before);
    }

    #[test]
    fn ignores_bad_or_replayed_windows() {
        let mut rate = controller();
        let initial = rate.update(sample(2, 0));
        for f in [
            sample(2, 50_000),
            sample(1, -50_000),
            DeliveryFeedback {
                interval_us: 0,
                ..sample(3, 0)
            },
            DeliveryFeedback {
                min_transit_us: None,
                ..sample(4, 0)
            },
            DeliveryFeedback {
                received_bytes: 0,
                ..sample(5, 0)
            },
        ] {
            assert_eq!(rate.update(f), initial);
            assert_eq!(rate.queue_us(), Some(0));
        }
    }

    #[test]
    fn responds_to_queue_growth_not_clock_offset() {
        let mut a = controller();
        let mut b = controller();
        for (i, delay) in [0, 500, 20_000, 12_000, 0].into_iter().enumerate() {
            let before = a.target_bps();
            let after = a.update(sample(i as u64, delay - 700_000));
            assert_eq!(after, b.update(sample(i as u64, delay + 90_000)));
            assert_eq!(a.queue_us(), Some(delay as u64));
            match i {
                0 => assert!(after > before),
                2 => assert!(after < before),
                3 => assert_eq!(after, before),
                4 => assert!(after > before),
                _ => {}
            }
        }
    }

    #[test]
    fn sharp_drop_drains_then_recovers() {
        let mut rate = controller();
        rate.update(sample(1, 0));
        let drain = rate.update(DeliveryFeedback {
            received_bytes: 6_250,
            ..sample(2, 40_000)
        });
        assert!(drain < 1_000_000);
        let recovered = rate.update(sample(3, 0));
        assert!(recovered > drain && recovered <= 1_000_000);
    }

    #[test]
    fn steady_erasure_does_not_collapse_rate_but_blackout_does() {
        let mut rate = controller();
        for i in 0..100 {
            rate.update(DeliveryFeedback {
                lost_packets: 5,
                ..sample(i, 0)
            });
        }
        assert!(rate.target_bps() > 2_000_000);
        for i in 100..150 {
            rate.update(DeliveryFeedback {
                received_bytes: 0,
                received_packets: 0,
                lost_packets: 10,
                min_transit_us: None,
                ..sample(i, 0)
            });
        }
        assert_eq!(rate.target_bps(), 300_000);
    }

    #[test]
    fn media_budget_cannot_be_bypassed_by_minimum_tier() {
        let mut media = AdaptiveController::new(0);
        let rate = RateController::new(300_000, 12_000_000, 16_000_000);
        let mut input = PolicyInput::default();
        let plan = rate.media_plan(&mut media, 0, &input).unwrap();
        assert!(plan.total_bitrate_bps <= rate.target_bps());
        input.user_budget_bps = 200_000;
        assert!(rate.media_plan(&mut media, 50, &input).is_none());
    }
}
