#![forbid(unsafe_code)]

//! Real loopback UDP path probing.
//!
//! An echo server answers [`Datagram`] probe datagrams byte-for-byte; the
//! prober sends sequenced probes with an 8-byte nonce, matches replies by
//! nonce and folds every outcome into the deterministic
//! [`ProbeScheduler`](nearrtc_scheduler::ProbeScheduler) of
//! `nearrtc-scheduler`. Fresh samples and stale declarations are observed
//! by a [`HealthTracker`](nearrtc_scheduler::HealthTracker), so the health
//! state machine sees exactly what it would see from a real path.
//!
//! Impairment is a *sender-side withhold*: probes counted as sent but
//! never written to the wire. It models one-way loss without kernel
//! support; it is not `sch_netem` and not a second physical host.
//!
//! The wall clock is used only as the monotonic millisecond counter the
//! socket loop needs; all scheduler and tracker time flows through that
//! explicit counter.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nearrtc_core::{PathId, PathKind, PathState};
use nearrtc_scheduler::{
    HealthConfig, HealthTracker, HealthTransition, ProbeConfig, ProbeScheduler, ReasonCode,
};

use crate::udp_path::Datagram;

/// Path id the prober reports on.
pub const PROBE_PATH: PathId = PathId(1);

/// One configuration for [`run_probe_against`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeRunConfig {
    /// Probes to send.
    pub count: u32,
    /// Cadence between probes.
    pub interval_ms: u64,
    /// Silence after which a sent probe is declared lost.
    pub rtt_timeout_ms: u64,
    /// Bounded outcome window of the estimator.
    pub window: usize,
    /// Silence after which the path is declared stale.
    pub stale_after_ms: u64,
    /// Withhold every Nth probe (1-based nonce).
    pub drop_every: Option<u32>,
    /// Withhold every probe.
    pub drop_all: bool,
}

impl Default for ProbeRunConfig {
    fn default() -> Self {
        ProbeRunConfig {
            count: 200,
            interval_ms: 20,
            rtt_timeout_ms: 250,
            window: 1024,
            stale_after_ms: 5_000,
            drop_every: None,
            drop_all: false,
        }
    }
}

/// Result of one probe run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProbeRunReport {
    /// Probes attempted (impaired drops included).
    pub sent: u64,
    /// Probes answered.
    pub replies: u64,
    /// Probes declared lost.
    pub timeouts: u64,
    /// Sent probes withheld by the sender-side impairment.
    pub dropped_by_impairment: u64,
    /// Replies that matched no outstanding probe.
    pub late_replies: u64,
    /// Final-window RTT P50, if the path ever answered.
    pub rtt_p50_ms: Option<u32>,
    /// Final-window RTT P95, if the path ever answered.
    pub rtt_p95_ms: Option<u32>,
    /// Final-window loss in parts per million, if the path ever answered.
    pub loss_ppm: Option<u32>,
    /// Final tracker state of the probed path.
    pub state: Option<PathState>,
    /// Reason of the last health transition, if any.
    pub reason: Option<ReasonCode>,
    /// Every health transition of the run, in order.
    pub transitions: Vec<HealthTransition>,
    /// Wall duration of the run in milliseconds.
    pub duration_ms: u64,
}

/// Stable snake_case name of a [`PathState`], safe to emit in logs.
pub fn path_state_str(state: PathState) -> &'static str {
    match state {
        PathState::Probing => "probing",
        PathState::Healthy => "healthy",
        PathState::Degraded => "degraded",
        PathState::Failed => "failed",
        PathState::Draining => "draining",
    }
}

/// A loopback UDP echo server for probe datagrams.
///
/// Every incoming [`Datagram`] with the probe flag set is echoed back
/// byte-for-byte; everything else is ignored. The worker re-checks its stop
/// flag at most one read timeout after [`EchoServer::stop`], and `drop`
/// signals the same flag without waiting.
pub struct EchoServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl EchoServer {
    /// Binds an echo server on `addr` (port 0 picks an ephemeral port).
    pub fn bind(addr: SocketAddr) -> io::Result<EchoServer> {
        let socket = UdpSocket::bind(addr)?;
        let bound = socket.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || echo_loop(socket, stop))
        };
        Ok(EchoServer {
            addr: bound,
            stop,
            worker: Some(worker),
        })
    }

    /// The address probes must target.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals the worker and waits for it to exit.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for EchoServer {
    fn drop(&mut self) {
        // Signal and detach: the worker exits within one read timeout.
        self.stop.store(true, Ordering::SeqCst);
        drop(self.worker.take());
    }
}

fn echo_loop(socket: UdpSocket, stop: Arc<AtomicBool>) {
    let mut buf = [0u8; 2048];
    let _ = socket.set_read_timeout(Some(Duration::from_millis(20)));
    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(datagram) = Datagram::decode(&buf[..n]) {
                    if datagram.probe {
                        let _ = socket.send_to(&datagram.encode(), from);
                    }
                }
            }
            // Read timeout or transient error: re-check the stop flag.
            Err(_) => continue,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingProbe {
    sent_ms: u64,
}

/// Runs a probe session against a running echo server at `dest`.
///
/// The loop sends due probes at the configured cadence, drains replies,
/// declares lost probes at [`ProbeRunConfig::rtt_timeout_ms`], folds every
/// fresh sample and stale declaration into a [`HealthTracker`], and stops
/// when the path settles: either every probe is accounted for and the path
/// reached a terminal health state, or the path failed outright — a failed
/// path is not probed any further, and a path that never answers fails
/// stale after [`ProbeRunConfig::stale_after_ms`] even though `count` is
/// only partially spent. A hard deadline bounds the whole run.
pub fn run_probe_against(dest: SocketAddr, config: ProbeRunConfig) -> io::Result<ProbeRunReport> {
    let client = UdpSocket::bind("127.0.0.1:0")?;
    client.set_read_timeout(Some(Duration::from_millis(2)))?;

    let mut scheduler = ProbeScheduler::new(ProbeConfig {
        interval_ms: config.interval_ms.max(1),
        probing_interval_ms: config.interval_ms.max(1),
        failed_interval_ms: config.interval_ms.max(1).saturating_mul(5),
        backoff_multiplier: 2,
        max_backoff_ms: config.stale_after_ms.max(1),
        failed_after_timeouts: 3,
        window: config.window,
        stale_after_ms: config.stale_after_ms,
    });
    scheduler.register(PROBE_PATH, PathKind::Direct, 0);

    let mut tracker = HealthTracker::new(HealthConfig {
        stale_after_ms: config.stale_after_ms,
        ..HealthConfig::default()
    });
    tracker.register(PROBE_PATH, PathKind::Direct);

    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;

    let mut pending: BTreeMap<u64, PendingProbe> = BTreeMap::new();
    let mut next_nonce = 1u64;
    let mut transitions = Vec::new();
    let mut dropped_by_impairment = 0u64;
    let mut late_replies = 0u64;
    let mut buf = [0u8; 2048];

    let hard_deadline_ms = config
        .stale_after_ms
        .saturating_add(u64::from(config.count).saturating_mul(config.interval_ms))
        .saturating_add(config.rtt_timeout_ms)
        .saturating_add(1_000);

    loop {
        let now = now_ms();

        // Send every due probe until the count is spent.
        for id in scheduler.due_paths(now) {
            let already_sent = scheduler.stats(id).map(|s| s.sent).unwrap_or(0);
            if already_sent >= u64::from(config.count) {
                continue;
            }
            let nonce = next_nonce;
            next_nonce += 1;
            let on_wire = !config.drop_all
                && !matches!(config.drop_every, Some(every) if every > 0 && nonce % u64::from(every) == 0);
            if !on_wire {
                dropped_by_impairment += 1;
            }
            scheduler.mark_sent(id, now);
            let datagram = Datagram {
                seq: nonce,
                deadline_ms: 0,
                class: 0,
                retransmit: false,
                probe: true,
                payload: nonce.to_be_bytes().to_vec(),
            };
            if on_wire {
                client.send_to(&datagram.encode(), dest)?;
            }
            pending.insert(nonce, PendingProbe { sent_ms: now });
        }

        // Drain replies that are already on the socket.
        loop {
            match client.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let Ok(datagram) = Datagram::decode(&buf[..n]) else {
                        continue;
                    };
                    if !datagram.probe || datagram.payload.len() != 8 {
                        continue;
                    }
                    let nonce =
                        u64::from_be_bytes(datagram.payload[..8].try_into().expect("8 bytes"));
                    if let Some(outstanding) = pending.remove(&nonce) {
                        let rtt_ms = u32::try_from(now.saturating_sub(outstanding.sent_ms))
                            .unwrap_or(u32::MAX);
                        scheduler.on_reply(PROBE_PATH, rtt_ms, now);
                    } else {
                        late_replies += 1;
                    }
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(err) => return Err(err),
            }
        }

        // Declare lost probes: silence for a full probe timeout.
        let now = now_ms();
        let lost: Vec<u64> = pending
            .iter()
            .filter(|(_, p)| now.saturating_sub(p.sent_ms) >= config.rtt_timeout_ms)
            .map(|(nonce, _)| *nonce)
            .collect();
        for nonce in lost {
            pending.remove(&nonce);
            scheduler.on_timeout(PROBE_PATH, now);
        }

        // Fold fresh samples, stale declarations and tracker sweeps.
        let now = now_ms();
        if let Some(metrics) = scheduler.sample(PROBE_PATH, now) {
            if let Some(transition) = tracker.observe(&metrics, now) {
                transitions.push(transition);
            }
        }
        if let Some(metrics) = scheduler.stale_sample(PROBE_PATH, now) {
            if let Some(transition) = tracker.observe(&metrics, now) {
                transitions.push(transition);
            }
        }
        for transition in tracker.sweep(now) {
            transitions.push(transition);
        }

        // Stop when the path settled: every probe accounted for with a
        // terminal state, or the path failed outright, or the hard
        // deadline passed.
        let accounted = scheduler
            .stats(PROBE_PATH)
            .map(|s| s.sent >= u64::from(config.count))
            .unwrap_or(false)
            && pending.is_empty();
        let settled = matches!(
            tracker.path(PROBE_PATH).map(|p| p.state),
            Some(PathState::Healthy | PathState::Degraded | PathState::Failed)
        );
        let failed = tracker.path(PROBE_PATH).map(|p| p.state) == Some(PathState::Failed);
        let now = now_ms();
        if (accounted && settled) || failed || now > hard_deadline_ms {
            let final_sample = scheduler.sample(PROBE_PATH, now);
            let stats = scheduler.stats(PROBE_PATH);
            return Ok(ProbeRunReport {
                sent: stats.map(|s| s.sent).unwrap_or(0),
                replies: stats.map(|s| s.replies).unwrap_or(0),
                timeouts: stats.map(|s| s.timeouts).unwrap_or(0),
                dropped_by_impairment,
                late_replies,
                rtt_p50_ms: final_sample.as_ref().and_then(|m| m.rtt_p50_ms),
                rtt_p95_ms: final_sample.as_ref().and_then(|m| m.rtt_p95_ms),
                loss_ppm: final_sample.as_ref().and_then(|m| m.loss_ppm),
                state: tracker.path(PROBE_PATH).map(|p| p.state),
                reason: transitions.last().map(|t| t.reason),
                transitions,
                duration_ms: now,
            });
        }
    }
}

/// Convenience wrapper: binds a loopback echo server, probes it, stops it.
pub fn run_probe(config: ProbeRunConfig) -> io::Result<ProbeRunReport> {
    let server = EchoServer::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))?;
    let dest = server.local_addr();
    let report = run_probe_against(dest, config);
    server.stop();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearrtc_scheduler::ReasonCode as Reason;

    #[test]
    fn echo_server_answers_probe_datagrams_and_ignores_payloads() {
        let server = EchoServer::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))
            .expect("bind echo server");
        let client = UdpSocket::bind("127.0.0.1:0").expect("bind client");
        client
            .set_read_timeout(Some(Duration::from_millis(1_000)))
            .expect("read timeout");

        let probe = Datagram {
            seq: 9,
            deadline_ms: 0,
            class: 0,
            retransmit: false,
            probe: true,
            payload: 0xdead_beefu64.to_be_bytes().to_vec(),
        };
        client
            .send_to(&probe.encode(), server.local_addr())
            .expect("send probe");
        let mut buf = [0u8; 512];
        let (n, _) = client.recv_from(&mut buf).expect("echo reply");
        assert_eq!(Datagram::decode(&buf[..n]).expect("decode echo"), probe);

        // Non-probe datagrams are not echoed.
        let plain = Datagram {
            probe: false,
            ..probe
        };
        client
            .send_to(&plain.encode(), server.local_addr())
            .expect("send plain");
        let wait = client.recv_from(&mut buf);
        match wait {
            Err(err) => {
                assert!(
                    err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut,
                    "unexpected error {err}"
                );
            }
            Ok((n, _)) => panic!("non-probe datagram was echoed: {n} bytes"),
        }
        server.stop();
    }

    #[test]
    fn clean_loopback_run_confirms_every_probe() {
        let report = run_probe(ProbeRunConfig {
            count: 100,
            interval_ms: 10,
            stale_after_ms: 1_000,
            ..ProbeRunConfig::default()
        })
        .expect("probe run");
        assert_eq!(report.sent, 100);
        assert!(
            report.replies >= 98,
            "at most 2 probes may vanish: {report:?}"
        );
        assert_eq!(report.dropped_by_impairment, 0);
        assert_eq!(report.state, Some(PathState::Healthy));
        assert_eq!(report.reason, Some(Reason::FreshSamplesConfirmed));
        assert_eq!(report.loss_ppm, Some(0));
        assert!(report.rtt_p50_ms.is_some());
    }

    #[test]
    fn every_25th_lost_probe_is_degraded_with_exact_window_loss() {
        let report = run_probe(ProbeRunConfig {
            count: 100,
            interval_ms: 10,
            stale_after_ms: 1_000,
            drop_every: Some(25),
            ..ProbeRunConfig::default()
        })
        .expect("probe run");
        assert_eq!(report.replies, 96, "4 of 100 probes withheld");
        assert_eq!(report.dropped_by_impairment, 4);
        assert_eq!(
            report.loss_ppm,
            Some(40_000),
            "final window covers the whole run"
        );
        assert_eq!(report.state, Some(PathState::Degraded));
        assert_eq!(report.reason, Some(Reason::LossDegraded));
    }

    #[test]
    fn every_4th_lost_probe_fails_the_path() {
        let report = run_probe(ProbeRunConfig {
            count: 100,
            interval_ms: 10,
            stale_after_ms: 1_000,
            drop_every: Some(4),
            ..ProbeRunConfig::default()
        })
        .expect("probe run");
        // The run stops as soon as the path fails; the window at that point
        // already carries the loss that failed it.
        assert!(report.sent < u64::from(u32::MAX) && report.sent >= 1);
        assert!(
            report.loss_ppm.is_some_and(|loss| loss >= 200_000),
            "{report:?}"
        );
        assert_eq!(report.state, Some(PathState::Failed));
        assert_eq!(report.reason, Some(Reason::LossFailed));
    }

    #[test]
    fn an_all_drop_path_fails_stale_within_stale_after_ms() {
        let report = run_probe(ProbeRunConfig {
            count: 100,
            interval_ms: 10,
            stale_after_ms: 1_000,
            drop_all: true,
            ..ProbeRunConfig::default()
        })
        .expect("probe run");
        assert_eq!(report.replies, 0, "no replies at all");
        assert!(report.sent >= 1, "at least one probe attempt was made");
        assert_eq!(report.dropped_by_impairment, report.sent);
        assert_eq!(report.state, Some(PathState::Failed));
        let failed = report
            .transitions
            .iter()
            .find(|t| t.to == PathState::Failed)
            .expect("path must fail");
        assert_eq!(failed.reason, Reason::SampleStaleFailed);
        assert!(
            failed.at_ms <= 1_000 + 250,
            "declaration at {} ms must land within stale_after_ms + one timeout",
            failed.at_ms
        );
    }
}
