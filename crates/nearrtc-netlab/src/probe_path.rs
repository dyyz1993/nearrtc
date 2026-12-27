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
//! [`PathProber`] is the socket-level machinery both runners share: one
//! bounded nonce table over any number of registered paths, due-probe
//! sending, reply draining, lost-probe declaration and the per-path
//! sample views. [`run_probe_against`] drives one path with it;
//! [`run_probe_pair`] drives two — a Direct and a Relay endpoint — and
//! folds every fresh sample and stale declaration into one
//! [`HealthTracker`], runs [`DirectFirstPolicy`] per traffic class and
//! records the class migrations the policy decisions produce. That is the
//! live counterpart of the simulator's migration list.
//!
//! Impairment is a *sender-side withhold* ([`ProbeImpairment`]): probes
//! counted as sent but never written to the wire. It models one-way loss
//! without kernel support; it is not `sch_netem` and not a second
//! physical host.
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

use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};
use nearrtc_scheduler::{
    DirectFirstPolicy, HealthConfig, HealthTracker, HealthTransition, Migration, MigrationTracker,
    ProbeConfig, ProbeScheduler, ProbeStats, ReasonCode,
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

/// Sender-side impairment applied to outgoing probes: a *withhold* of the
/// affected probes, so they count as sent but never reach the wire and are
/// declared lost after [`ProbeRunConfig::rtt_timeout_ms`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeImpairment {
    /// Every probe goes to the wire.
    None,
    /// Withhold every Nth probe (1-based nonce).
    EveryNth(u32),
    /// Withhold every probe.
    All,
}

impl ProbeImpairment {
    /// Whether the probe with this 1-based nonce is withheld.
    fn withholds(self, nonce: u64) -> bool {
        match self {
            ProbeImpairment::None => false,
            ProbeImpairment::All => true,
            ProbeImpairment::EveryNth(every) => every > 0 && nonce % u64::from(every) == 0,
        }
    }
}

/// A probe in flight, awaiting its reply or its timeout.
#[derive(Clone, Copy, Debug)]
struct PendingProbe {
    path: PathId,
    sent_ms: u64,
}

/// Socket-level probe machinery shared by every runner in this module.
///
/// One instance keeps a bounded nonce table over any number of registered
/// paths, so a reply is matched to the path whose probe it answers. The
/// estimation itself stays in the
/// [`ProbeScheduler`](nearrtc_scheduler::ProbeScheduler): this type only
/// gets outcomes into it and hands the per-path sample views back out.
/// [`ProbeImpairment`] withholds probes before the wire; withheld probes
/// still occupy the nonce table and are declared lost like any other
/// silence.
pub struct PathProber {
    scheduler: ProbeScheduler,
    pending: BTreeMap<u64, PendingProbe>,
    next_nonce: u64,
    rtt_timeout_ms: u64,
    send_cap: Option<u64>,
    impairment: ProbeImpairment,
    withheld: u64,
    late_replies: u64,
}

impl PathProber {
    /// A prober with the given scheduler configuration and per-probe
    /// timeout, with no send cap and no impairment.
    pub fn new(config: ProbeConfig, rtt_timeout_ms: u64) -> PathProber {
        PathProber {
            scheduler: ProbeScheduler::new(config),
            pending: BTreeMap::new(),
            next_nonce: 1,
            rtt_timeout_ms,
            send_cap: None,
            impairment: ProbeImpairment::None,
            withheld: 0,
            late_replies: 0,
        }
    }

    /// Caps the probes sent per path (`None` means unlimited).
    pub fn with_send_cap(mut self, cap: u64) -> PathProber {
        self.send_cap = Some(cap);
        self
    }

    /// Applies a sender-side impairment.
    pub fn with_impairment(mut self, impairment: ProbeImpairment) -> PathProber {
        self.impairment = impairment;
        self
    }

    /// The estimator the outcomes flow into.
    pub fn scheduler(&self) -> &ProbeScheduler {
        &self.scheduler
    }

    /// Registers a path; idempotent and kind-preserving.
    pub fn register(&mut self, id: PathId, kind: PathKind, now_ms: u64) {
        self.scheduler.register(id, kind, now_ms);
    }

    /// Sends every due probe of every registered path, each to the
    /// address `dest_of` names for it, until a configured send cap is
    /// reached.
    pub fn send_due(
        &mut self,
        socket: &UdpSocket,
        dest_of: impl Fn(PathId) -> SocketAddr,
        now_ms: u64,
    ) -> io::Result<()> {
        for id in self.scheduler.due_paths(now_ms) {
            let already_sent = self.scheduler.stats(id).map(|s| s.sent).unwrap_or(0);
            if self.send_cap.is_some_and(|cap| already_sent >= cap) {
                continue;
            }
            let nonce = self.next_nonce;
            self.next_nonce += 1;
            let on_wire = !self.impairment.withholds(nonce);
            if !on_wire {
                self.withheld += 1;
            }
            self.scheduler.mark_sent(id, now_ms);
            let datagram = Datagram {
                seq: nonce,
                deadline_ms: 0,
                class: 0,
                retransmit: false,
                probe: true,
                payload: nonce.to_be_bytes().to_vec(),
            };
            if on_wire {
                socket.send_to(&datagram.encode(), dest_of(id))?;
            }
            self.pending.insert(
                nonce,
                PendingProbe {
                    path: id,
                    sent_ms: now_ms,
                },
            );
        }
        Ok(())
    }

    /// Drains the replies already queued on `socket`, matching each one by
    /// nonce to the path and send time of its probe. Non-probe datagrams,
    /// unknown payloads and replies matching nothing outstanding are
    /// counted, never fatal.
    pub fn drain_replies(&mut self, socket: &UdpSocket, now_ms: u64) -> io::Result<()> {
        let mut buf = [0u8; 2048];
        loop {
            match socket.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let Ok(datagram) = Datagram::decode(&buf[..n]) else {
                        continue;
                    };
                    if !datagram.probe || datagram.payload.len() != 8 {
                        continue;
                    }
                    let nonce =
                        u64::from_be_bytes(datagram.payload[..8].try_into().expect("8 bytes"));
                    if let Some(outstanding) = self.pending.remove(&nonce) {
                        let rtt_ms = u32::try_from(now_ms.saturating_sub(outstanding.sent_ms))
                            .unwrap_or(u32::MAX);
                        self.scheduler.on_reply(outstanding.path, rtt_ms, now_ms);
                    } else {
                        self.late_replies += 1;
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
        Ok(())
    }

    /// Declares every probe silent for at least the configured timeout
    /// lost, for its own path.
    pub fn declare_lost(&mut self, now_ms: u64) {
        let rtt_timeout_ms = self.rtt_timeout_ms;
        let lost: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now_ms.saturating_sub(p.sent_ms) >= rtt_timeout_ms)
            .map(|(nonce, _)| *nonce)
            .collect();
        for nonce in lost {
            let outstanding = self.pending.remove(&nonce).expect("just listed");
            self.scheduler.on_timeout(outstanding.path, now_ms);
        }
    }

    /// The fresh sample view of one path, if the path ever answered.
    pub fn sample(&self, id: PathId, now_ms: u64) -> Option<PathMetrics> {
        self.scheduler.sample(id, now_ms)
    }

    /// The stale-declaration view of one path, once its silence reached
    /// the configured bound.
    pub fn stale_sample(&self, id: PathId, now_ms: u64) -> Option<PathMetrics> {
        self.scheduler.stale_sample(id, now_ms)
    }

    /// Counters for one path.
    pub fn stats(&self, id: PathId) -> Option<ProbeStats> {
        self.scheduler.stats(id)
    }

    /// Probes still awaiting a reply or timeout, across all paths.
    pub fn outstanding(&self) -> usize {
        self.pending.len()
    }

    /// Probes withheld by the impairment so far.
    pub fn withheld(&self) -> u64 {
        self.withheld
    }

    /// Replies that matched no outstanding probe.
    pub fn late_replies(&self) -> u64 {
        self.late_replies
    }
}

/// The probe configuration [`run_probe_against`] and [`run_probe_pair`]
/// derive from their run configs: one cadence for probing and steady
/// state, a 5x failed cadence with bounded doubling backoff, and the
/// given window and staleness bound.
fn prober_config(interval_ms: u64, window: usize, stale_after_ms: u64) -> ProbeConfig {
    ProbeConfig {
        interval_ms: interval_ms.max(1),
        probing_interval_ms: interval_ms.max(1),
        failed_interval_ms: interval_ms.max(1).saturating_mul(5),
        backoff_multiplier: 2,
        max_backoff_ms: stale_after_ms.max(1),
        failed_after_timeouts: 3,
        window,
        stale_after_ms,
    }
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

    let impairment = if config.drop_all {
        ProbeImpairment::All
    } else if let Some(every) = config.drop_every {
        ProbeImpairment::EveryNth(every)
    } else {
        ProbeImpairment::None
    };
    let mut prober = PathProber::new(
        prober_config(config.interval_ms, config.window, config.stale_after_ms),
        config.rtt_timeout_ms,
    )
    .with_send_cap(u64::from(config.count))
    .with_impairment(impairment);
    prober.register(PROBE_PATH, PathKind::Direct, 0);

    let mut tracker = HealthTracker::new(HealthConfig {
        stale_after_ms: config.stale_after_ms,
        ..HealthConfig::default()
    });
    tracker.register(PROBE_PATH, PathKind::Direct);

    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;
    let mut transitions = Vec::new();

    let hard_deadline_ms = config
        .stale_after_ms
        .saturating_add(u64::from(config.count).saturating_mul(config.interval_ms))
        .saturating_add(config.rtt_timeout_ms)
        .saturating_add(1_000);

    loop {
        let now = now_ms();
        prober.send_due(&client, |_| dest, now)?;
        prober.drain_replies(&client, now)?;

        // Declare lost probes: silence for a full probe timeout.
        let now = now_ms();
        prober.declare_lost(now);

        // Fold fresh samples, stale declarations and tracker sweeps.
        let now = now_ms();
        if let Some(metrics) = prober.sample(PROBE_PATH, now) {
            if let Some(transition) = tracker.observe(&metrics, now) {
                transitions.push(transition);
            }
        }
        if let Some(metrics) = prober.stale_sample(PROBE_PATH, now) {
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
        let accounted = prober
            .stats(PROBE_PATH)
            .map(|s| s.sent >= u64::from(config.count))
            .unwrap_or(false)
            && prober.outstanding() == 0;
        let settled = matches!(
            tracker.path(PROBE_PATH).map(|p| p.state),
            Some(PathState::Healthy | PathState::Degraded | PathState::Failed)
        );
        let failed = tracker.path(PROBE_PATH).map(|p| p.state) == Some(PathState::Failed);
        let now = now_ms();
        if (accounted && settled) || failed || now > hard_deadline_ms {
            let final_sample = prober.sample(PROBE_PATH, now);
            let stats = prober.stats(PROBE_PATH);
            return Ok(ProbeRunReport {
                sent: stats.map(|s| s.sent).unwrap_or(0),
                replies: stats.map(|s| s.replies).unwrap_or(0),
                timeouts: stats.map(|s| s.timeouts).unwrap_or(0),
                dropped_by_impairment: prober.withheld(),
                late_replies: prober.late_replies(),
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

/// Path id [`run_probe_pair`] probes as the Direct path.
pub const MIGRATE_DIRECT_PATH: PathId = PathId(1);
/// Path id [`run_probe_pair`] probes as the Relay path.
pub const MIGRATE_RELAY_PATH: PathId = PathId(2);

/// The traffic classes [`run_probe_pair`] decides for, in schema order.
const PAIR_CLASSES: [TrafficClass; 5] = [
    TrafficClass::Control,
    TrafficClass::Audio,
    TrafficClass::VideoKey,
    TrafficClass::VideoDelta,
    TrafficClass::Bulk,
];

/// One configuration for [`run_probe_pair`].
///
/// The defaults are tuned for one clean outage-and-recovery lab run: the
/// Direct fails on loss, every class migrates to the Relay, and it comes
/// back in a single wave. Two choices do that, and both are declared here
/// rather than hidden: the loss-degraded band is collapsed
/// (`degraded_loss_ppm` equals `failed_loss_ppm`), so a loss outage steps
/// `healthy -> failed -> healthy` with no usable degraded phase in
/// between, and the min-dwell window is long enough that the recovery is
/// gated by the hysteresis run of good samples rather than racing it.
/// A wider degraded band would let tolerant classes drift back to a
/// degraded Direct early ([`DirectFirstPolicy`] keeps that path warm by
/// design); this slice's migration run wants the one-wave return instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairProbeConfig {
    /// How long the run lasts, in milliseconds of the loop's own clock.
    pub duration_ms: u64,
    /// Probe cadence for both paths.
    pub interval_ms: u64,
    /// Silence after which a sent probe is declared lost.
    pub rtt_timeout_ms: u64,
    /// Bounded outcome window of the estimator.
    pub window: usize,
    /// Silence after which a path is declared stale.
    pub stale_after_ms: u64,
    /// Health configuration: staleness bound, min dwell, the Direct
    /// recovery hysteresis and the loss thresholds.
    pub health: HealthConfig,
}

impl Default for PairProbeConfig {
    fn default() -> Self {
        PairProbeConfig {
            duration_ms: 6_000,
            interval_ms: 20,
            rtt_timeout_ms: 250,
            window: 32,
            stale_after_ms: 1_000,
            health: HealthConfig {
                stale_after_ms: 1_000,
                min_dwell_ms: 2_000,
                direct_recovery_hysteresis_ms: 500,
                degraded_loss_ppm: HealthConfig::default().failed_loss_ppm,
                ..HealthConfig::default()
            },
        }
    }
}

/// Counters, final state and health transitions of one probed path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairPathStats {
    pub sent: u64,
    pub replies: u64,
    pub timeouts: u64,
    /// Final tracker state of the path.
    pub final_state: Option<PathState>,
    /// Every health transition of the run, in order.
    pub transitions: Vec<HealthTransition>,
}

/// Result of one two-path probe run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairProbeReport {
    /// Wall duration of the run in milliseconds.
    pub duration_ms: u64,
    /// The Direct path.
    pub direct: PairPathStats,
    /// The Relay path.
    pub relay: PairPathStats,
    /// Every class migration the policy decisions produced, in order.
    pub migrations: Vec<Migration>,
    /// The last decision per class, in schema class order. `None` means
    /// the last tick with a decision had no usable path for the class.
    pub final_decisions: Vec<(TrafficClass, Option<PathId>)>,
}

/// Probes a Direct and a Relay endpoint concurrently over loopback UDP
/// and reports the health transitions and the class migrations the
/// policy produces.
///
/// Both paths are probed from one socket at the configured cadence; every
/// fresh sample and stale declaration of both paths is folded into one
/// [`HealthTracker`], and [`DirectFirstPolicy`] decides per traffic class
/// which path the class rides. Decisions stay closed during the initial
/// handshake: until every registered path has answered once — or the run
/// passed the staleness bound, so a never-answering path stops blocking —
/// no class is pinned to whichever endpoint happened to reply first. The
/// decision stream is folded through a [`MigrationTracker`], so a Direct
/// that fails or goes stale shows up as one migration per class the tick
/// the decision changes, and a return to the Direct only happens after
/// the tracker's recovery hysteresis has accepted it. This is the live
/// counterpart of the simulator's deterministic migration list; unlike
/// the simulator it is timed by a real network, so the *order* of events
/// is what is deterministic, not the exact milliseconds.
pub fn run_probe_pair(
    direct_dest: SocketAddr,
    relay_dest: SocketAddr,
    config: PairProbeConfig,
) -> io::Result<PairProbeReport> {
    let client = UdpSocket::bind("127.0.0.1:0")?;
    client.set_read_timeout(Some(Duration::from_millis(2)))?;

    let mut prober = PathProber::new(
        prober_config(config.interval_ms, config.window, config.stale_after_ms),
        config.rtt_timeout_ms,
    );
    prober.register(MIGRATE_DIRECT_PATH, PathKind::Direct, 0);
    prober.register(MIGRATE_RELAY_PATH, PathKind::Relay, 0);

    let mut tracker = HealthTracker::new(config.health);
    tracker.register(MIGRATE_DIRECT_PATH, PathKind::Direct);
    tracker.register(MIGRATE_RELAY_PATH, PathKind::Relay);

    let policy = DirectFirstPolicy;
    let mut migrations = MigrationTracker::new();
    let mut migration_log: Vec<Migration> = Vec::new();
    let mut transitions: Vec<HealthTransition> = Vec::new();
    let mut final_decisions: Vec<(TrafficClass, Option<PathId>)> =
        PAIR_CLASSES.iter().map(|class| (*class, None)).collect();

    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;

    loop {
        let now = now_ms();
        if now >= config.duration_ms {
            break;
        }
        prober.send_due(
            &client,
            |id| {
                if id == MIGRATE_DIRECT_PATH {
                    direct_dest
                } else {
                    relay_dest
                }
            },
            now,
        )?;
        prober.drain_replies(&client, now)?;

        let now = now_ms();
        prober.declare_lost(now);

        // Fold fresh samples and stale declarations of both paths, then
        // decide per class.
        let now = now_ms();
        let mut samples: Vec<PathMetrics> = Vec::with_capacity(2);
        for id in [MIGRATE_DIRECT_PATH, MIGRATE_RELAY_PATH] {
            if let Some(metrics) = prober.sample(id, now) {
                if let Some(transition) = tracker.observe(&metrics, now) {
                    transitions.push(transition);
                }
                samples.push(metrics);
            }
            if let Some(metrics) = prober.stale_sample(id, now) {
                if let Some(transition) = tracker.observe(&metrics, now) {
                    transitions.push(transition);
                }
            }
        }
        for transition in tracker.sweep(now) {
            transitions.push(transition);
        }

        // Initial-handshake gate: no decisions until every path answered
        // once, or the staleness bound says a silent path stops blocking.
        let handshake_open = now >= config.stale_after_ms.max(1)
            || [MIGRATE_DIRECT_PATH, MIGRATE_RELAY_PATH].iter().all(|id| {
                prober
                    .stats(*id)
                    .map(|stats| stats.replies > 0)
                    .unwrap_or(false)
            });
        if !handshake_open {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        for class in PAIR_CLASSES {
            if let Some(decision) = policy.select(&samples, class, &tracker, now) {
                if let Some(migration) = migrations.observe(class, &decision, now) {
                    migration_log.push(migration);
                }
                if let Some(slot) = final_decisions.iter_mut().find(|(c, _)| *c == class) {
                    slot.1 = Some(decision.primary);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let duration_ms = now_ms();
    let path_stats = |id: PathId| PairPathStats {
        sent: prober.stats(id).map(|s| s.sent).unwrap_or(0),
        replies: prober.stats(id).map(|s| s.replies).unwrap_or(0),
        timeouts: prober.stats(id).map(|s| s.timeouts).unwrap_or(0),
        final_state: tracker.path(id).map(|p| p.state),
        transitions: transitions.iter().filter(|t| t.id == id).copied().collect(),
    };
    Ok(PairProbeReport {
        duration_ms,
        direct: path_stats(MIGRATE_DIRECT_PATH),
        relay: path_stats(MIGRATE_RELAY_PATH),
        migrations: migration_log,
        final_decisions,
    })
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

    /// An echo server whose answering can be switched off mid-run: the
    /// loop keeps draining the socket, so probes sent while it is silent
    /// are genuinely lost. That is a stand-in for a link outage — no
    /// `sch_netem` and no second host.
    struct SwitchableEcho {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        answering: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl SwitchableEcho {
        fn bind() -> io::Result<SwitchableEcho> {
            let socket = UdpSocket::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))?;
            let addr = socket.local_addr()?;
            let stop = Arc::new(AtomicBool::new(false));
            let answering = Arc::new(AtomicBool::new(true));
            let worker = {
                let stop = Arc::clone(&stop);
                let answering = Arc::clone(&answering);
                std::thread::spawn(move || {
                    socket
                        .set_read_timeout(Some(Duration::from_millis(20)))
                        .ok();
                    let mut buf = [0u8; 2048];
                    while !stop.load(Ordering::SeqCst) {
                        match socket.recv_from(&mut buf) {
                            Ok((n, from)) => {
                                if answering.load(Ordering::SeqCst) {
                                    if let Ok(datagram) = Datagram::decode(&buf[..n]) {
                                        if datagram.probe {
                                            let _ = socket.send_to(&datagram.encode(), from);
                                        }
                                    }
                                }
                            }
                            Err(_) => continue,
                        }
                    }
                })
            };
            Ok(SwitchableEcho {
                addr,
                stop,
                answering,
                worker: Some(worker),
            })
        }

        fn local_addr(&self) -> SocketAddr {
            self.addr
        }

        fn stop(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn pair_config(duration_ms: u64) -> PairProbeConfig {
        PairProbeConfig {
            duration_ms,
            interval_ms: 20,
            rtt_timeout_ms: 200,
            window: 16,
            stale_after_ms: 500,
            health: HealthConfig {
                stale_after_ms: 500,
                min_dwell_ms: 100,
                direct_recovery_hysteresis_ms: 200,
                degraded_loss_ppm: 200_000,
                ..HealthConfig::default()
            },
        }
    }

    #[test]
    fn two_healthy_paths_stay_direct_and_migrate_nothing() {
        let direct = EchoServer::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))
            .expect("bind direct echo");
        let relay = EchoServer::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))
            .expect("bind relay echo");
        let report = run_probe_pair(direct.local_addr(), relay.local_addr(), pair_config(600))
            .expect("pair run");
        assert!(
            report.direct.replies > 0 && report.relay.replies > 0,
            "{report:?}"
        );
        assert_eq!(report.direct.final_state, Some(PathState::Healthy));
        assert_eq!(report.relay.final_state, Some(PathState::Healthy));
        assert!(
            report.migrations.is_empty(),
            "a healthy Direct must not migrate: {report:?}"
        );
        assert_eq!(
            report.final_decisions,
            PAIR_CLASSES
                .iter()
                .map(|class| (*class, Some(MIGRATE_DIRECT_PATH)))
                .collect::<Vec<_>>()
        );
        direct.stop();
        relay.stop();
    }

    #[test]
    fn an_outage_migrates_every_class_to_the_relay_and_back_after_hysteresis() {
        let direct = SwitchableEcho::bind().expect("bind switchable echo");
        let relay = EchoServer::bind(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0))
            .expect("bind relay echo");

        // A worker switches the Direct path off and on again, so the run
        // covers outage, migration, recovery and return.
        let outage = Arc::clone(&direct.answering);
        let switcher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            outage.store(false, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1_100));
            outage.store(true, Ordering::SeqCst);
        });

        let report = run_probe_pair(direct.local_addr(), relay.local_addr(), pair_config(3_200))
            .expect("pair run");
        switcher.join().expect("switcher");

        // Detection: the silent Direct failed.
        assert_eq!(report.direct.final_state, Some(PathState::Healthy));
        let failed = report
            .direct
            .transitions
            .iter()
            .find(|t| t.to == PathState::Failed)
            .expect("the Direct must fail during the outage");
        assert!(
            matches!(
                failed.reason,
                Reason::LossFailed | Reason::SampleStaleFailed
            ),
            "loss or staleness must fail it, got {:?}",
            failed.reason
        );

        // Migration out: exactly one Direct-to-Relay migration per class,
        // all on the same tick, after the failure.
        let out: Vec<&Migration> = report
            .migrations
            .iter()
            .filter(|m| m.from == MIGRATE_DIRECT_PATH && m.to == MIGRATE_RELAY_PATH)
            .collect();
        assert_eq!(
            out.len(),
            PAIR_CLASSES.len(),
            "one migration per class: {report:?}"
        );
        assert_eq!(
            out.iter().map(|m| m.class).collect::<Vec<_>>(),
            PAIR_CLASSES
        );
        let out_at = out[0].at_ms;
        assert!(
            out.iter().all(|m| m.at_ms == out_at),
            "all classes move together"
        );
        assert!(out
            .iter()
            .all(|m| m.reason == Reason::DirectUnavailableRelayFallback));
        assert!(
            out_at >= failed.at_ms,
            "traffic moved at {out_at} before detection at {}",
            failed.at_ms
        );

        // Migration back: exactly one Relay-to-Direct return per class,
        // only after the hysteresis-gated recovery.
        let recovered = report
            .direct
            .transitions
            .iter()
            .find(|t| t.reason == Reason::DirectRecovered)
            .expect("the Direct must recover");
        let back: Vec<&Migration> = report
            .migrations
            .iter()
            .filter(|m| m.from == MIGRATE_RELAY_PATH && m.to == MIGRATE_DIRECT_PATH)
            .collect();
        assert_eq!(
            back.len(),
            PAIR_CLASSES.len(),
            "one return per class: {report:?}"
        );
        let back_at = back[0].at_ms;
        assert!(back.iter().all(|m| m.at_ms == back_at));
        assert!(
            back_at >= recovered.at_ms,
            "traffic returned at {back_at} before the hysteresis recovery at {}",
            recovered.at_ms
        );

        // Nothing else happened, and every class ended on the Direct.
        assert_eq!(report.migrations.len(), 2 * PAIR_CLASSES.len());
        assert_eq!(
            report.final_decisions,
            PAIR_CLASSES
                .iter()
                .map(|class| (*class, Some(MIGRATE_DIRECT_PATH)))
                .collect::<Vec<_>>()
        );
        assert_eq!(report.relay.final_state, Some(PathState::Healthy));

        direct.stop();
        relay.stop();
    }
}
