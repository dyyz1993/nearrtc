//! Workload models: deterministic traffic generators over the simulator
//! clock. This is issue 20, the screen-scroll/variable-bitrate workload.
//!
//! A workload answers "what does the sender emit, when, and how much".
//! Every generator yields [`WorkloadPacket`]s — `(t_ms, TrafficClass,
//! bytes, deadline)` as a named struct — for a run of `duration_ms`,
//! with `t_ms` ascending, `t_ms < duration_ms`, and the absolute
//! deadline `t_ms + deadline_ms`. Everything is computed from the
//! generator's parameters and its seed: the module never touches
//! `std::time`, never reads a clock and performs no I/O, so the same
//! seed and parameters always produce the identical stream.
//!
//! The four generators, and the parameters `workloads.json` names for
//! each:
//!
//! - [`ConstantRate`] — audio-like: one packet every `1000 /
//!   packets_per_sec` ms (`t_ms = k * 1000 / packets_per_sec`, so the
//!   rate is exact for any `packets_per_sec`), `packet_bytes` payload
//!   each. The pattern is fully determined by the parameters; the seed
//!   is carried for interface uniformity and unused.
//! - [`VariableBitrate`] — video-like: one frame every
//!   `frame_interval_ms`. A seeded [`SplitMix64`] draw gives every
//!   `segment_ms` window a target rate in `[min_kbps, max_kbps]`; the
//!   rate at a frame is the linear interpolation of its two surrounding
//!   targets, so the bitrate moves smoothly rather than stepping. Every
//!   `keyframe_interval_ms` the frame is a keyframe: its bytes are
//!   multiplied by `keyframe_factor` and it carries `keyframe_class`
//!   instead of `class`.
//! - [`ScreenScroll`] — the screen-sharing pattern: idle for
//!   `idle_ms`, then a dense burst of one packet every
//!   `burst_interval_ms` for `burst_ms`, repeating until the run ends.
//!   The pattern is fully determined by the parameters; the seed is
//!   carried for interface uniformity and unused.
//! - [`IdleToBurst`] — a single idle-to-burst transition for
//!   latency-recovery measurement: complete silence until `idle_ms`,
//!   then one packet every `burst_interval_ms` until the run ends. The
//!   seed is carried for interface uniformity and unused.
//!
//! [`WorkloadSpec`] is one `workloads.json` entry: an `id` the bench
//! CLI's `--workload` flag looks up, an optional `description`, and the
//! generator with its parameters. The file is the one source of the
//! parameters; the module only parses and documents them. The bench
//! folds a stream into a [`WorkloadMask`] — the per-tick traffic
//! presence the matrix run uses to replace the default pattern (every
//! class emitting every tick) with the workload's.

use core::fmt;
use std::path::PathBuf;

use nearrtc_core::TrafficClass;
use nearrtc_scheduler::SplitMix64;

use crate::events::class_from_str;
use crate::fixtures::scenarios_dir;
use crate::json::{Json, JsonError};

/// The workloads-file schema this crate understands.
pub const WORKLOAD_SCHEMA_VERSION: u64 = 1;

/// The generator names a `workloads.json` entry may carry, in
/// declaration order.
pub const WORKLOAD_GENERATORS: [&str; 4] = [
    "constant_rate",
    "variable_bitrate",
    "screen_scroll",
    "idle_to_burst",
];

/// One packet a workload emits: the `(t_ms, TrafficClass, bytes,
/// deadline)` tuple as a named struct. The deadline is absolute, on the
/// same monotonic clock as `t_ms`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkloadPacket {
    /// Milliseconds since the run's monotonic start.
    pub t_ms: u64,
    /// Traffic class the packet belongs to.
    pub class: TrafficClass,
    /// Payload bytes.
    pub bytes: u32,
    /// Absolute deadline: the packet is useless to the receiver after
    /// this time (`t_ms + the generator's relative deadline`).
    pub deadline_ms: u64,
}

/// Audio-like traffic at a fixed packet rate.
///
/// The k-th packet sits at `t_ms = k * 1000 / packets_per_sec`, which
/// keeps the rate exact for every `packets_per_sec` (50 pps gives one
/// packet every 20 ms) and needs no floating point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConstantRate {
    /// The class every packet carries.
    pub class: TrafficClass,
    /// Packets per second of stream time.
    pub packets_per_sec: u32,
    /// Payload bytes per packet.
    pub packet_bytes: u32,
    /// Relative deadline added to every packet's `t_ms`.
    pub deadline_ms: u32,
    /// Kept for interface uniformity; the pattern is fixed by the
    /// parameters and the seed is not consumed.
    pub seed: u64,
}

impl ConstantRate {
    /// The packets of a `duration_ms` run.
    pub fn packets(&self, duration_ms: u64) -> Vec<WorkloadPacket> {
        let pps = u64::from(self.packets_per_sec.max(1));
        let mut out = Vec::new();
        let mut k = 0u64;
        loop {
            let t_ms = k * 1000 / pps;
            if t_ms >= duration_ms {
                break;
            }
            out.push(self.packet(t_ms));
            k += 1;
        }
        out
    }

    fn packet(&self, t_ms: u64) -> WorkloadPacket {
        WorkloadPacket {
            t_ms,
            class: self.class,
            bytes: self.packet_bytes,
            deadline_ms: t_ms.saturating_add(u64::from(self.deadline_ms)),
        }
    }
}

/// Video-like traffic: a smoothly varying bitrate with keyframe bursts.
///
/// Every `segment_ms` window has a target rate drawn from
/// `[min_kbps, max_kbps]` by a [`SplitMix64`] seeded from `seed`; the
/// rate inside a window is the linear interpolation of its two
/// surrounding targets. A frame's payload is the rate at its `t_ms`
/// integrated over `frame_interval_ms`, rounded down to whole bytes
/// (never below one), and a keyframe multiplies that by
/// `keyframe_factor`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VariableBitrate {
    /// The class of a delta frame.
    pub class: TrafficClass,
    /// The class of a keyframe.
    pub keyframe_class: TrafficClass,
    /// Lower bound of the target bitrate, in kbit/s.
    pub min_kbps: u32,
    /// Upper bound of the target bitrate, in kbit/s.
    pub max_kbps: u32,
    /// Length of one rate target window, in ms.
    pub segment_ms: u32,
    /// Time between frames, in ms.
    pub frame_interval_ms: u32,
    /// Time between keyframes, in ms.
    pub keyframe_interval_ms: u32,
    /// Keyframe payload factor over the interpolated frame size.
    pub keyframe_factor: u32,
    /// Relative deadline added to every frame's `t_ms`.
    pub deadline_ms: u32,
    /// Seeds the per-segment target-rate draws.
    pub seed: u64,
}

impl VariableBitrate {
    /// The frames of a `duration_ms` run.
    pub fn packets(&self, duration_ms: u64) -> Vec<WorkloadPacket> {
        let targets = self.segment_targets(duration_ms);
        let interval = u64::from(self.frame_interval_ms.max(1));
        let segment = u64::from(self.segment_ms.max(1));
        let keyframe = u64::from(self.keyframe_interval_ms.max(1));
        let mut out = Vec::new();
        let mut t_ms = 0u64;
        while t_ms < duration_ms {
            let rate_kbps = self.rate_at(t_ms, segment, &targets);
            // kbit/s * ms / 8 = bytes, floored; a frame is never empty.
            let bytes = (rate_kbps * interval / 8).max(1);
            let keyframe = t_ms % keyframe == 0;
            let bytes = if keyframe {
                bytes.saturating_mul(u64::from(self.keyframe_factor.max(1)))
            } else {
                bytes
            };
            out.push(WorkloadPacket {
                t_ms,
                class: if keyframe {
                    self.keyframe_class
                } else {
                    self.class
                },
                bytes: u32::try_from(bytes.min(u64::from(u32::MAX))).unwrap_or(u32::MAX),
                deadline_ms: t_ms.saturating_add(u64::from(self.deadline_ms)),
            });
            t_ms += interval;
        }
        out
    }

    /// One target rate per segment, plus the closing target the last
    /// segment interpolates towards: `duration_ms / segment_ms + 2`
    /// draws, deterministic in `seed`.
    fn segment_targets(&self, duration_ms: u64) -> Vec<u64> {
        let segment = u64::from(self.segment_ms.max(1));
        let count = duration_ms / segment + 2;
        let mut rng = SplitMix64::new(self.seed);
        let span = u64::from(self.max_kbps).saturating_sub(u64::from(self.min_kbps)) + 1;
        let min = u64::from(self.min_kbps);
        (0..count).map(|_| min + rng.next_below(span)).collect()
    }

    /// The interpolated target rate in kbit/s at `t_ms`.
    fn rate_at(&self, t_ms: u64, segment: u64, targets: &[u64]) -> u64 {
        let index = (t_ms / segment) as usize;
        let a = targets[index.min(targets.len() - 1)];
        let b = targets[(index + 1).min(targets.len() - 1)];
        let frac = t_ms % segment;
        if b >= a {
            a + (b - a) * frac / segment
        } else {
            a - (a - b) * frac / segment
        }
    }
}

/// Screen-sharing traffic: long idle spans, then dense bursts.
///
/// The run is a repetition of the cycle `[idle_ms idle][burst_ms
/// burst]`. Inside a burst one packet is emitted every
/// `burst_interval_ms`; the idle spans emit nothing at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenScroll {
    /// The class every packet carries.
    pub class: TrafficClass,
    /// Idle span at the head of every cycle, in ms.
    pub idle_ms: u32,
    /// Burst length that follows the idle span, in ms.
    pub burst_ms: u32,
    /// Time between packets inside a burst, in ms.
    pub burst_interval_ms: u32,
    /// Payload bytes per packet.
    pub packet_bytes: u32,
    /// Relative deadline added to every packet's `t_ms`.
    pub deadline_ms: u32,
    /// Kept for interface uniformity; the pattern is fixed by the
    /// parameters and the seed is not consumed.
    pub seed: u64,
}

impl ScreenScroll {
    /// The packets of a `duration_ms` run.
    pub fn packets(&self, duration_ms: u64) -> Vec<WorkloadPacket> {
        let idle = u64::from(self.idle_ms.max(1));
        let burst = u64::from(self.burst_ms.max(1));
        let interval = u64::from(self.burst_interval_ms.max(1));
        let cycle = idle + burst;
        let mut out = Vec::new();
        let mut cycle_start = 0u64;
        while cycle_start < duration_ms {
            let mut offset = 0u64;
            while offset < burst {
                let t_ms = cycle_start + idle + offset;
                if t_ms >= duration_ms {
                    break;
                }
                out.push(WorkloadPacket {
                    t_ms,
                    class: self.class,
                    bytes: self.packet_bytes,
                    deadline_ms: t_ms.saturating_add(u64::from(self.deadline_ms)),
                });
                offset += interval;
            }
            cycle_start += cycle;
        }
        out
    }
}

/// A single idle-to-burst transition, for latency-recovery measurement.
///
/// Complete silence until `idle_ms`, then one packet every
/// `burst_interval_ms` until the run ends. The transition happens once;
/// there is no second idle span to recover into.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdleToBurst {
    /// The class every packet carries.
    pub class: TrafficClass,
    /// The silent lead-in, in ms.
    pub idle_ms: u32,
    /// Time between packets once the burst has started, in ms.
    pub burst_interval_ms: u32,
    /// Payload bytes per packet.
    pub packet_bytes: u32,
    /// Relative deadline added to every packet's `t_ms`.
    pub deadline_ms: u32,
    /// Kept for interface uniformity; the pattern is fixed by the
    /// parameters and the seed is not consumed.
    pub seed: u64,
}

impl IdleToBurst {
    /// The packets of a `duration_ms` run.
    pub fn packets(&self, duration_ms: u64) -> Vec<WorkloadPacket> {
        let idle = u64::from(self.idle_ms.max(1));
        let interval = u64::from(self.burst_interval_ms.max(1));
        let mut out = Vec::new();
        let mut t_ms = idle;
        while t_ms < duration_ms {
            out.push(WorkloadPacket {
                t_ms,
                class: self.class,
                bytes: self.packet_bytes,
                deadline_ms: t_ms.saturating_add(u64::from(self.deadline_ms)),
            });
            t_ms += interval;
        }
        out
    }
}

/// One workload generator, named as its `workloads.json` entry names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkloadGenerator {
    /// Audio-like constant rate.
    ConstantRate(ConstantRate),
    /// Video-like variable bitrate with keyframe bursts.
    VariableBitrate(VariableBitrate),
    /// Screen-sharing idle-to-burst cycles.
    ScreenScroll(ScreenScroll),
    /// A single idle-to-burst transition.
    IdleToBurst(IdleToBurst),
}

impl WorkloadGenerator {
    /// The generator's `workloads.json` name.
    pub fn name(&self) -> &'static str {
        match self {
            WorkloadGenerator::ConstantRate(_) => "constant_rate",
            WorkloadGenerator::VariableBitrate(_) => "variable_bitrate",
            WorkloadGenerator::ScreenScroll(_) => "screen_scroll",
            WorkloadGenerator::IdleToBurst(_) => "idle_to_burst",
        }
    }

    /// The class the generator's regular traffic carries (the keyframe
    /// class of a variable-bitrate burst is its own).
    pub fn class(&self) -> TrafficClass {
        match self {
            WorkloadGenerator::ConstantRate(g) => g.class,
            WorkloadGenerator::VariableBitrate(g) => g.class,
            WorkloadGenerator::ScreenScroll(g) => g.class,
            WorkloadGenerator::IdleToBurst(g) => g.class,
        }
    }

    /// The packets of a `duration_ms` run.
    pub fn packets(&self, duration_ms: u64) -> Vec<WorkloadPacket> {
        match self {
            WorkloadGenerator::ConstantRate(g) => g.packets(duration_ms),
            WorkloadGenerator::VariableBitrate(g) => g.packets(duration_ms),
            WorkloadGenerator::ScreenScroll(g) => g.packets(duration_ms),
            WorkloadGenerator::IdleToBurst(g) => g.packets(duration_ms),
        }
    }

    /// The same generator with its seed replaced, so one `workloads.json`
    /// entry can drive every run of a cell (each run seeds it with its
    /// own `base_seed + run_index`).
    pub fn seeded(&self, seed: u64) -> WorkloadGenerator {
        match self {
            WorkloadGenerator::ConstantRate(g) => {
                WorkloadGenerator::ConstantRate(ConstantRate { seed, ..*g })
            }
            WorkloadGenerator::VariableBitrate(g) => {
                WorkloadGenerator::VariableBitrate(VariableBitrate { seed, ..*g })
            }
            WorkloadGenerator::ScreenScroll(g) => {
                WorkloadGenerator::ScreenScroll(ScreenScroll { seed, ..*g })
            }
            WorkloadGenerator::IdleToBurst(g) => {
                WorkloadGenerator::IdleToBurst(IdleToBurst { seed, ..*g })
            }
        }
    }
}

/// One named workload: a `workloads.json` entry ready to generate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkloadSpec {
    /// The id the bench CLI's `--workload` flag looks up.
    pub id: String,
    /// The entry's own description, when the file names one.
    pub description: Option<String>,
    /// The generator and its parameters.
    pub generator: WorkloadGenerator,
}

impl WorkloadSpec {
    /// The stream this spec produces for `seed` over a `duration_ms`
    /// run. The name is the spec id.
    pub fn stream(&self, seed: u64, duration_ms: u64) -> WorkloadStream {
        WorkloadStream::new(
            self.id.clone(),
            self.generator.seeded(seed).packets(duration_ms),
        )
    }
}

/// The packets one workload emits for one run, ascending in `t_ms`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkloadStream {
    /// The workload id the stream was generated from.
    pub name: String,
    /// Every packet, ascending in `t_ms`.
    pub packets: Vec<WorkloadPacket>,
}

impl WorkloadStream {
    /// Builds a stream from its packets, sorted ascending in `t_ms`
    /// (generators already emit them in order; the sort only makes the
    /// invariant hold by construction).
    pub fn new(name: impl Into<String>, mut packets: Vec<WorkloadPacket>) -> WorkloadStream {
        packets.sort_by_key(|p| p.t_ms);
        WorkloadStream {
            name: name.into(),
            packets,
        }
    }

    /// How many packets the stream carries.
    pub fn len(&self) -> usize {
        self.packets.len()
    }

    /// Whether the stream is empty.
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// Total payload bytes of the stream.
    pub fn total_bytes(&self) -> u64 {
        self.packets.iter().map(|p| u64::from(p.bytes)).sum()
    }

    /// The longest span with no packet at all. An empty stream reports
    /// the whole span; a stream starting at `t > 0` counts its silent
    /// lead-in.
    pub fn longest_idle_span(&self, duration_ms: u64) -> u64 {
        let mut longest = self.packets.first().map_or(duration_ms, |p| p.t_ms);
        for pair in self.packets.windows(2) {
            longest = longest.max(pair[1].t_ms - pair[0].t_ms);
        }
        longest
    }

    /// The shortest span between consecutive packets, or `None` when
    /// fewer than two packets exist. A dense burst shows up as a small
    /// minimum.
    pub fn shortest_gap(&self) -> Option<u64> {
        self.packets
            .windows(2)
            .map(|pair| pair[1].t_ms - pair[0].t_ms)
            .min()
    }

    /// Folds the stream onto the simulator's tick grid: for every tick
    /// and class with at least one packet in `[tick, tick + tick_ms)`,
    /// one [`TickTraffic`] carrying the folded packet count and bytes.
    /// This is the workload the matrix run replaces the default pattern
    /// with. The result is sorted by `(t_ms, class priority)`.
    pub fn mask(&self, tick_ms: u64, duration_ms: u64) -> WorkloadMask {
        assert!(tick_ms > 0, "tick_ms must be positive");
        let mut traffic: Vec<TickTraffic> = Vec::new();
        for packet in &self.packets {
            let t_ms = packet.t_ms.min(duration_ms.saturating_sub(1)) / tick_ms * tick_ms;
            match traffic.last_mut() {
                Some(last) if last.t_ms == t_ms && last.class == packet.class => {
                    last.packets += 1;
                    last.bytes += u64::from(packet.bytes);
                }
                _ => traffic.push(TickTraffic {
                    t_ms,
                    class: packet.class,
                    packets: 1,
                    bytes: u64::from(packet.bytes),
                }),
            }
        }
        traffic.sort_by_key(|t| (t.t_ms, t.class.priority()));
        WorkloadMask {
            name: self.name.clone(),
            traffic,
        }
    }
}

/// The workload traffic one tick window carries for one class: what the
/// bench folds into the tick's decision event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TickTraffic {
    /// Start of the tick window, on the simulator's tick grid.
    pub t_ms: u64,
    /// The class with traffic in this window.
    pub class: TrafficClass,
    /// Packets the stream emitted into the window.
    pub packets: u64,
    /// Payload bytes those packets carried.
    pub bytes: u64,
}

/// A [`WorkloadStream`] folded onto the simulator's tick grid: the
/// per-tick traffic presence a matrix run uses to decide whether a
/// tick's class had packets at all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkloadMask {
    /// The workload id the mask was folded from.
    pub name: String,
    /// One entry per (tick, class) with traffic, sorted by
    /// `(t_ms, class priority)`.
    pub traffic: Vec<TickTraffic>,
}

impl WorkloadMask {
    /// Whether the tick starting at `t_ms` has traffic of `class`.
    pub fn has_traffic(&self, t_ms: u64, class: TrafficClass) -> bool {
        self.traffic_at(t_ms, class).is_some()
    }

    /// The folded traffic of the tick starting at `t_ms` for `class`,
    /// or `None` when the workload emits nothing there.
    pub fn traffic_at(&self, t_ms: u64, class: TrafficClass) -> Option<&TickTraffic> {
        self.traffic
            .binary_search_by_key(&(t_ms, class.priority()), |t| (t.t_ms, t.class.priority()))
            .ok()
            .map(|index| &self.traffic[index])
    }
}

/// Path of the checked-in workloads file:
/// `<workspace>/network-lab/scenarios/workloads.json`.
pub fn workloads_path() -> PathBuf {
    scenarios_dir().join("workloads.json")
}

/// Why a workloads file could not be loaded or parsed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkloadError {
    /// The file could not be read.
    Io(String),
    /// The file is not well-formed JSON.
    Json(JsonError),
    /// The file's root is not an object.
    NotAnObject,
    /// `schema_version` is not [`WORKLOAD_SCHEMA_VERSION`].
    SchemaVersion { found: u64 },
    /// An object is missing a required key.
    MissingKey {
        context: &'static str,
        field: &'static str,
    },
    /// A value has the wrong JSON type or shape.
    BadType {
        context: &'static str,
        field: String,
        expected: &'static str,
    },
    /// A value is of the right shape but outside its domain.
    BadValue {
        context: &'static str,
        field: String,
        message: String,
    },
    /// The file carries a key the schema does not define.
    UnknownKey { context: &'static str, key: String },
    /// The `generator` name is not one of [`WORKLOAD_GENERATORS`].
    UnknownGenerator(String),
    /// A `class` name is not one of the traffic-class wire names.
    UnknownClass(String),
    /// Two entries declare the same id.
    DuplicateId(String),
    /// The `workloads` array is empty: there is nothing to select.
    NoWorkloads,
}

impl fmt::Display for WorkloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkloadError::Io(msg) => write!(f, "cannot read workloads file: {msg}"),
            WorkloadError::Json(e) => write!(f, "workloads file is not valid JSON: {e}"),
            WorkloadError::NotAnObject => write!(f, "workloads file root must be a JSON object"),
            WorkloadError::SchemaVersion { found } => write!(
                f,
                "workloads file schema_version {found} is not {WORKLOAD_SCHEMA_VERSION}"
            ),
            WorkloadError::MissingKey { context, field } => {
                write!(f, "{context} is missing required key `{field}`")
            }
            WorkloadError::BadType {
                context,
                field,
                expected,
            } => write!(f, "{context}.`{field}` must be {expected}"),
            WorkloadError::BadValue {
                context,
                field,
                message,
            } => write!(f, "{context}.`{field}` {message}"),
            WorkloadError::UnknownKey { context, key } => {
                write!(f, "unknown key `{key}` in {context}")
            }
            WorkloadError::UnknownGenerator(name) => write!(
                f,
                "unknown workload generator `{name}` (expected one of {})",
                WORKLOAD_GENERATORS.join(", ")
            ),
            WorkloadError::UnknownClass(name) => {
                write!(f, "unknown traffic class `{name}`")
            }
            WorkloadError::DuplicateId(id) => write!(f, "two workloads declare id {id}"),
            WorkloadError::NoWorkloads => write!(f, "workloads file names no workloads"),
        }
    }
}

impl std::error::Error for WorkloadError {}

impl From<JsonError> for WorkloadError {
    fn from(e: JsonError) -> WorkloadError {
        WorkloadError::Json(e)
    }
}

/// Loads and parses the workloads file at `path`.
pub fn load_workloads(path: &std::path::Path) -> Result<Vec<WorkloadSpec>, WorkloadError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| WorkloadError::Io(format!("{}: {e}", path.display())))?;
    parse_workloads(&crate::json::parse(&text)?)
}

/// Parses a parsed workloads-file document: the schema version and the
/// workload entries, in file order.
pub fn parse_workloads(root: &Json) -> Result<Vec<WorkloadSpec>, WorkloadError> {
    const CONTEXT: &str = "workloads file";
    let pairs = root.as_object().ok_or(WorkloadError::NotAnObject)?;
    let mut schema_version: Option<u64> = None;
    let mut workloads_json: Option<&Json> = None;
    for (key, value) in pairs {
        match key.as_str() {
            "schema_version" => {
                schema_version = Some(value.as_u64().ok_or(WorkloadError::BadType {
                    context: CONTEXT,
                    field: "schema_version".to_string(),
                    expected: "an unsigned integer",
                })?);
            }
            "workloads" => workloads_json = Some(value),
            other => {
                return Err(WorkloadError::UnknownKey {
                    context: CONTEXT,
                    key: other.to_string(),
                });
            }
        }
    }
    let found = schema_version.ok_or(WorkloadError::MissingKey {
        context: CONTEXT,
        field: "schema_version",
    })?;
    if found != WORKLOAD_SCHEMA_VERSION {
        return Err(WorkloadError::SchemaVersion { found });
    }
    let workloads_value = workloads_json.ok_or(WorkloadError::MissingKey {
        context: CONTEXT,
        field: "workloads",
    })?;
    let entries = workloads_value.as_array().ok_or(WorkloadError::BadType {
        context: CONTEXT,
        field: "workloads".to_string(),
        expected: "an array",
    })?;

    let mut specs = Vec::with_capacity(entries.len());
    for entry in entries {
        let spec = parse_spec(entry)?;
        if specs.iter().any(|seen: &WorkloadSpec| seen.id == spec.id) {
            return Err(WorkloadError::DuplicateId(spec.id));
        }
        specs.push(spec);
    }
    if specs.is_empty() {
        return Err(WorkloadError::NoWorkloads);
    }
    Ok(specs)
}

/// The workload spec for `id`, if a loaded spec carries it.
pub fn spec_by_id<'a>(specs: &'a [WorkloadSpec], id: &str) -> Option<&'a WorkloadSpec> {
    specs.iter().find(|spec| spec.id == id)
}

/// The keys one `workloads.json` entry may carry: the common three,
/// the optional description, and the generator's own parameters.
fn allowed_keys(generator: &str) -> &'static [&'static str] {
    match generator {
        "constant_rate" => &[
            "id",
            "description",
            "generator",
            "class",
            "packets_per_sec",
            "packet_bytes",
            "deadline_ms",
        ],
        "variable_bitrate" => &[
            "id",
            "description",
            "generator",
            "class",
            "keyframe_class",
            "min_kbps",
            "max_kbps",
            "segment_ms",
            "frame_interval_ms",
            "keyframe_interval_ms",
            "keyframe_factor",
            "deadline_ms",
        ],
        "screen_scroll" => &[
            "id",
            "description",
            "generator",
            "class",
            "idle_ms",
            "burst_ms",
            "burst_interval_ms",
            "packet_bytes",
            "deadline_ms",
        ],
        "idle_to_burst" => &[
            "id",
            "description",
            "generator",
            "class",
            "idle_ms",
            "burst_interval_ms",
            "packet_bytes",
            "deadline_ms",
        ],
        other => unreachable!("generator name {other} is validated by the caller"),
    }
}

/// Parses one `workloads` entry into a [`WorkloadSpec`]. Unknown keys
/// and unknown key combinations are rejected; every parameter is range
/// checked here so the generators can assume valid inputs.
fn parse_spec(entry: &Json) -> Result<WorkloadSpec, WorkloadError> {
    const CONTEXT: &str = "workloads entry";
    let pairs = entry.as_object().ok_or(WorkloadError::BadType {
        context: CONTEXT,
        field: "entry".to_string(),
        expected: "an object",
    })?;

    let id = string_field(pairs, "id")?;
    let description = match pairs.iter().find(|(key, _)| key == "description") {
        Some((_, value)) => Some(
            value
                .as_str()
                .ok_or(WorkloadError::BadType {
                    context: CONTEXT,
                    field: "description".to_string(),
                    expected: "a string",
                })?
                .to_string(),
        ),
        None => None,
    };
    let generator_name = string_field(pairs, "generator")?;
    if !WORKLOAD_GENERATORS.contains(&generator_name) {
        return Err(WorkloadError::UnknownGenerator(generator_name.to_string()));
    }
    let allowed = allowed_keys(generator_name);
    for (key, _) in pairs {
        if !allowed.contains(&key.as_str()) {
            return Err(WorkloadError::UnknownKey {
                context: CONTEXT,
                key: key.clone(),
            });
        }
    }

    let class = class_field(pairs, "class")?;
    let deadline_ms = uint_field(pairs, "deadline_ms")?;
    if deadline_ms == 0 {
        return Err(WorkloadError::BadValue {
            context: CONTEXT,
            field: "deadline_ms".to_string(),
            message: "must be at least 1".to_string(),
        });
    }
    let generator = match generator_name {
        "constant_rate" => WorkloadGenerator::ConstantRate(ConstantRate {
            class,
            packets_per_sec: positive(pairs, "packets_per_sec")?,
            packet_bytes: positive(pairs, "packet_bytes")?,
            deadline_ms,
            seed: 0,
        }),
        "variable_bitrate" => {
            let min_kbps = positive(pairs, "min_kbps")?;
            let max_kbps = positive(pairs, "max_kbps")?;
            if max_kbps < min_kbps {
                return Err(WorkloadError::BadValue {
                    context: CONTEXT,
                    field: "max_kbps".to_string(),
                    message: format!("must be at least min_kbps ({min_kbps})"),
                });
            }
            WorkloadGenerator::VariableBitrate(VariableBitrate {
                class,
                keyframe_class: class_field(pairs, "keyframe_class")?,
                min_kbps,
                max_kbps,
                segment_ms: positive(pairs, "segment_ms")?,
                frame_interval_ms: positive(pairs, "frame_interval_ms")?,
                keyframe_interval_ms: positive(pairs, "keyframe_interval_ms")?,
                keyframe_factor: positive(pairs, "keyframe_factor")?,
                deadline_ms,
                seed: 0,
            })
        }
        "screen_scroll" => WorkloadGenerator::ScreenScroll(ScreenScroll {
            class,
            idle_ms: positive(pairs, "idle_ms")?,
            burst_ms: positive(pairs, "burst_ms")?,
            burst_interval_ms: positive(pairs, "burst_interval_ms")?,
            packet_bytes: positive(pairs, "packet_bytes")?,
            deadline_ms,
            seed: 0,
        }),
        "idle_to_burst" => WorkloadGenerator::IdleToBurst(IdleToBurst {
            class,
            idle_ms: positive(pairs, "idle_ms")?,
            burst_interval_ms: positive(pairs, "burst_interval_ms")?,
            packet_bytes: positive(pairs, "packet_bytes")?,
            deadline_ms,
            seed: 0,
        }),
        other => unreachable!("generator name {other} is validated above"),
    };
    Ok(WorkloadSpec {
        id: id.to_string(),
        description,
        generator,
    })
}

/// A required string field.
fn string_field<'a>(
    pairs: &'a [(String, Json)],
    field: &'static str,
) -> Result<&'a str, WorkloadError> {
    pairs
        .iter()
        .find(|(key, _)| key == field)
        .map(|(_, value)| value)
        .ok_or(WorkloadError::MissingKey {
            context: "workloads entry",
            field,
        })?
        .as_str()
        .ok_or(WorkloadError::BadType {
            context: "workloads entry",
            field: field.to_string(),
            expected: "a string",
        })
}

/// A required unsigned field.
fn uint_field(pairs: &[(String, Json)], field: &'static str) -> Result<u32, WorkloadError> {
    pairs
        .iter()
        .find(|(key, _)| key == field)
        .map(|(_, value)| value)
        .ok_or(WorkloadError::MissingKey {
            context: "workloads entry",
            field,
        })?
        .as_u32()
        .ok_or(WorkloadError::BadType {
            context: "workloads entry",
            field: field.to_string(),
            expected: "an unsigned integer",
        })
}

/// A required unsigned field that must be at least 1.
fn positive(pairs: &[(String, Json)], field: &'static str) -> Result<u32, WorkloadError> {
    let value = uint_field(pairs, field)?;
    if value == 0 {
        return Err(WorkloadError::BadValue {
            context: "workloads entry",
            field: field.to_string(),
            message: "must be at least 1".to_string(),
        });
    }
    Ok(value)
}

/// A required traffic-class field, named by its wire name.
fn class_field(
    pairs: &[(String, Json)],
    field: &'static str,
) -> Result<TrafficClass, WorkloadError> {
    let name = string_field(pairs, field)?;
    class_from_str(name).ok_or_else(|| WorkloadError::UnknownClass(name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parameters of the checked-in `workloads.json`, as structs, so
    /// the generator tests run against the same numbers the file names.
    fn constant_rate() -> ConstantRate {
        ConstantRate {
            class: TrafficClass::Audio,
            packets_per_sec: 50,
            packet_bytes: 120,
            deadline_ms: 50,
            seed: 7,
        }
    }

    fn variable_bitrate(seed: u64) -> VariableBitrate {
        VariableBitrate {
            class: TrafficClass::VideoDelta,
            keyframe_class: TrafficClass::VideoKey,
            min_kbps: 500,
            max_kbps: 2500,
            segment_ms: 2_000,
            frame_interval_ms: 40,
            keyframe_interval_ms: 2_000,
            keyframe_factor: 5,
            deadline_ms: 200,
            seed,
        }
    }

    fn screen_scroll() -> ScreenScroll {
        ScreenScroll {
            class: TrafficClass::VideoDelta,
            idle_ms: 4_000,
            burst_ms: 500,
            burst_interval_ms: 16,
            packet_bytes: 1_200,
            deadline_ms: 100,
            seed: 7,
        }
    }

    fn idle_to_burst() -> IdleToBurst {
        IdleToBurst {
            class: TrafficClass::VideoKey,
            idle_ms: 8_000,
            burst_interval_ms: 16,
            packet_bytes: 1_200,
            deadline_ms: 200,
            seed: 7,
        }
    }

    const DURATION_MS: u64 = crate::run::SIM_DURATION_MS;

    #[test]
    fn generator_names_round_trip() {
        let generators = [
            WorkloadGenerator::ConstantRate(constant_rate()),
            WorkloadGenerator::VariableBitrate(variable_bitrate(7)),
            WorkloadGenerator::ScreenScroll(screen_scroll()),
            WorkloadGenerator::IdleToBurst(idle_to_burst()),
        ];
        assert_eq!(WORKLOAD_GENERATORS.len(), generators.len());
        for generator in &generators {
            assert!(
                WORKLOAD_GENERATORS.contains(&generator.name()),
                "{}",
                generator.name()
            );
            assert!(generator.packets(DURATION_MS).len() > 1);
        }
    }

    #[test]
    fn constant_rate_hits_its_exact_rate_and_deadlines() {
        let packets = constant_rate().packets(DURATION_MS);
        // 50 pps over 20 s: exactly 1000 packets, one every 20 ms.
        assert_eq!(packets.len(), 1000);
        for (k, packet) in packets.iter().enumerate() {
            assert_eq!(packet.t_ms, k as u64 * 20, "packet {k} at k*1000/pps");
            assert_eq!(packet.class, TrafficClass::Audio);
            assert_eq!(packet.bytes, 120);
            assert_eq!(packet.deadline_ms, packet.t_ms + 50);
        }
        // And the seed does not move a fully determined pattern.
        let other = ConstantRate {
            seed: 99,
            ..constant_rate()
        };
        assert_eq!(other.packets(DURATION_MS), packets);
    }

    #[test]
    fn same_seed_gives_identical_streams_and_a_new_seed_moves_the_bitrate() {
        for generator in [
            WorkloadGenerator::ConstantRate(constant_rate()),
            WorkloadGenerator::VariableBitrate(variable_bitrate(7)),
            WorkloadGenerator::ScreenScroll(screen_scroll()),
            WorkloadGenerator::IdleToBurst(idle_to_burst()),
        ] {
            let a = generator.packets(DURATION_MS);
            let b = generator.packets(DURATION_MS);
            assert_eq!(a, b, "{} must replay identically", generator.name());
            assert_eq!(
                generator.seeded(7).packets(DURATION_MS),
                a,
                "seeded() must not disturb the stream when the seed is the same"
            );
        }
        let a = WorkloadStream::new("variable_bitrate", variable_bitrate(1).packets(DURATION_MS));
        let b = WorkloadStream::new("variable_bitrate", variable_bitrate(2).packets(DURATION_MS));
        assert_ne!(a, b, "a new seed must drive new rate targets");
    }

    #[test]
    fn variable_bitrate_stays_in_range_moves_smoothly_and_bursts_keyframes() {
        let generator = variable_bitrate(7);
        let packets = generator.packets(DURATION_MS);
        assert_eq!(
            packets.len() as u64,
            DURATION_MS / 40,
            "one frame per interval"
        );
        let min_frame = u64::from(generator.min_kbps) * 40 / 8;
        let max_frame = u64::from(generator.max_kbps) * 40 / 8;
        let mut keyframes = 0;
        let mut deltas = 0;
        for (index, packet) in packets.iter().enumerate() {
            assert_eq!(packet.deadline_ms, packet.t_ms + 200);
            let keyframe = packet.t_ms % u64::from(generator.keyframe_interval_ms) == 0;
            assert_eq!(index % 50 == 0, keyframe, "keyframes at t % 2000 == 0");
            if keyframe {
                keyframes += 1;
                assert_eq!(packet.class, TrafficClass::VideoKey);
                assert!(
                    u64::from(packet.bytes) >= min_frame,
                    "a keyframe is at least one plain frame: {}",
                    packet.bytes
                );
                assert!(
                    u64::from(packet.bytes) <= max_frame * 5,
                    "a keyframe is factor 5 at most: {}",
                    packet.bytes
                );
            } else {
                deltas += 1;
                assert_eq!(packet.class, TrafficClass::VideoDelta);
                let plain = u64::from(packet.bytes);
                assert!(
                    (min_frame..=max_frame).contains(&plain),
                    "delta frame {plain} outside the bitrate window"
                );
            }
        }
        assert_eq!(keyframes, 10, "one keyframe every 2 s of 20 s");
        assert_eq!(deltas, packets.len() - keyframes);
        // Smoothness: the rate moves at most across the full bitrate
        // window per segment, so between two frames 40 ms apart the
        // payload moves at most that slope's share.
        let slope_per_frame = (u64::from(generator.max_kbps - generator.min_kbps)) * 1000 / 8
            * u64::from(generator.frame_interval_ms)
            / u64::from(generator.segment_ms);
        for pair in packets.windows(2) {
            if pair[0].class == TrafficClass::VideoDelta
                && pair[1].class == TrafficClass::VideoDelta
            {
                let step = u64::from(pair[0].bytes.abs_diff(pair[1].bytes));
                assert!(
                    step <= slope_per_frame + 1,
                    "bitrate jumped {} bytes between frames (slope {slope_per_frame})",
                    pair[0].bytes.abs_diff(pair[1].bytes)
                );
            }
        }
    }

    #[test]
    fn screen_scroll_idles_then_bursts_densely() {
        let generator = screen_scroll();
        let stream = WorkloadStream::new("screen_scroll", generator.packets(DURATION_MS));
        // The stream opens with the idle span: no packet before the
        // first burst.
        let first = stream.packets[0].t_ms;
        assert_eq!(first, u64::from(generator.idle_ms));
        assert!(
            stream.longest_idle_span(DURATION_MS) >= u64::from(generator.idle_ms),
            "the idle span must be measurable: {}",
            stream.longest_idle_span(DURATION_MS)
        );
        // Inside a burst packets come one interval apart; the longest
        // gap is at least a full idle span plus the burst remainder.
        assert_eq!(
            stream.shortest_gap(),
            Some(u64::from(generator.burst_interval_ms)),
            "burst packets are one interval apart"
        );
        assert!(
            stream.longest_idle_span(DURATION_MS) > u64::from(generator.burst_ms),
            "an idle span is longer than a burst"
        );
        assert!(stream.total_bytes() > 0);
        // Four full cycles fit into the 20 s run.
        let bursts = stream
            .packets
            .windows(2)
            .filter(|pair| pair[1].t_ms - pair[0].t_ms > u64::from(generator.burst_ms))
            .count();
        assert_eq!(bursts, 3, "three in-stream burst starts, four bursts total");
        // Same seed, same pattern.
        assert_eq!(
            generator.packets(DURATION_MS),
            generator.packets(DURATION_MS)
        );
    }

    #[test]
    fn idle_to_burst_transitions_once_and_stays_dense() {
        let generator = idle_to_burst();
        let packets = generator.packets(DURATION_MS);
        assert!(
            packets
                .iter()
                .all(|p| p.t_ms >= u64::from(generator.idle_ms)),
            "nothing is emitted during the idle lead-in"
        );
        assert_eq!(packets[0].t_ms, u64::from(generator.idle_ms));
        // After the one transition the burst never gaps again.
        for pair in packets.windows(2) {
            assert_eq!(
                pair[1].t_ms - pair[0].t_ms,
                u64::from(generator.burst_interval_ms),
                "the burst is dense until the run ends"
            );
        }
        assert_eq!(
            packets.last().unwrap().deadline_ms,
            packets.last().unwrap().t_ms + 200
        );
    }

    #[test]
    fn the_mask_folds_the_stream_onto_the_tick_grid() {
        let stream = WorkloadStream::new("screen_scroll", screen_scroll().packets(DURATION_MS));
        let mask = stream.mask(crate::run::SIM_TICK_MS, DURATION_MS);
        assert_eq!(mask.name, "screen_scroll");
        assert!(!mask.traffic.is_empty());
        // Sorted by (t_ms, class priority), every entry on the grid.
        for pair in mask.traffic.windows(2) {
            assert!(pair[0].t_ms <= pair[1].t_ms);
            if pair[0].t_ms == pair[1].t_ms {
                assert!(pair[0].class.priority() < pair[1].class.priority());
            }
            assert_eq!(pair[0].t_ms % crate::run::SIM_TICK_MS, 0);
        }
        // The fold preserves the stream: same packets, same bytes.
        assert_eq!(
            mask.traffic.iter().map(|t| t.packets).sum::<u64>(),
            stream.len() as u64
        );
        assert_eq!(
            mask.traffic.iter().map(|t| t.bytes).sum::<u64>(),
            stream.total_bytes()
        );
        // One class per tick here, so every folded tick is that class.
        let first = &mask.traffic[0];
        assert_eq!(
            first.t_ms, 4_000,
            "the idle lead-in leaves the first ticks empty"
        );
        assert!(mask.has_traffic(4_000, first.class));
        assert!(mask.traffic_at(4_000, first.class).is_some());
        assert!(
            !mask.has_traffic(0, TrafficClass::Audio),
            "idle ticks stay empty"
        );
        // The 500 ms burst spans two 250 ms tick windows: 16 packets
        // each (offsets 0..=240 ms, then 256..=496 ms).
        assert_eq!(first.packets, 16, "one tick window of the burst");
        assert_eq!(first.bytes, 16 * 1200);
        let second = &mask.traffic[1];
        assert_eq!(second.t_ms, 4_250);
        assert_eq!(second.class, first.class);
        assert_eq!(second.packets, 16);
        // One class per tick here, so every folded tick is that class.
        assert!(mask.traffic.iter().all(|t| t.class == first.class));
    }

    #[test]
    fn the_checked_in_workloads_file_loads_and_selects_by_id() {
        let specs = load_workloads(&workloads_path())
            .unwrap_or_else(|e| panic!("checked-in workloads should load: {e}"));
        assert_eq!(specs.len(), 4);
        for (index, name) in WORKLOAD_GENERATORS.iter().enumerate() {
            assert_eq!(specs[index].id, *name, "file order is declaration order");
            assert_eq!(specs[index].generator.name(), *name);
        }
        let screen = spec_by_id(&specs, "screen_scroll").expect("screen_scroll entry");
        assert_eq!(screen.generator.name(), "screen_scroll");
        assert!(screen.description.is_some(), "entries carry descriptions");
        let stream = screen.stream(4206, DURATION_MS);
        assert_eq!(stream.name, "screen_scroll");
        assert_eq!(
            stream.packets,
            screen.generator.seeded(4206).packets(DURATION_MS)
        );
        assert!(spec_by_id(&specs, "nope").is_none());
    }

    #[test]
    fn a_workloads_file_from_a_temp_dir_round_trips() {
        let dir = crate::tests::temp_dir("workloads");
        let path = dir.join("workloads.json");
        std::fs::write(
            &path,
            r#"{
              "schema_version": 1,
              "workloads": [
                {
                  "id": "constant_rate",
                  "description": "audio-like",
                  "generator": "constant_rate",
                  "class": "audio",
                  "packets_per_sec": 50,
                  "packet_bytes": 120,
                  "deadline_ms": 50
                },
                {
                  "id": "screen_scroll",
                  "generator": "screen_scroll",
                  "class": "video_delta",
                  "idle_ms": 4000,
                  "burst_ms": 500,
                  "burst_interval_ms": 16,
                  "packet_bytes": 1200,
                  "deadline_ms": 100
                }
              ]
            }"#,
        )
        .unwrap();
        let specs = load_workloads(&path).unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].description.as_deref(), Some("audio-like"));
        assert_eq!(specs[1].description, None);
        let generator = &specs[0].generator;
        assert!(
            matches!(generator, WorkloadGenerator::ConstantRate(g) if g.packets_per_sec == 50),
            "{generator:?}"
        );
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn malformed_workloads_documents_are_rejected() {
        let entry = |body: &str| format!(r#"{{"schema_version":1,"workloads":[{body}]}}"#);
        let good_constant = r#"{"id":"w","generator":"constant_rate","class":"audio","packets_per_sec":50,
                "packet_bytes":120,"deadline_ms":50}"#;
        let cases: Vec<(String, String)> = vec![
            (
                r#"{"schema_version":1,"workloads":[]}"#.to_string(),
                "names no workloads".to_string(),
            ),
            (
                r#"{"schema_version":2,"workloads":[]}"#.to_string(),
                "schema_version 2".to_string(),
            ),
            (
                r#"{"schema_version":1}"#.to_string(),
                "missing required key `workloads`".to_string(),
            ),
            (
                r#"{"schema_version":1,"workloads":[],"extra":0}"#.to_string(),
                "unknown key `extra`".to_string(),
            ),
            (
                entry(r#"{"id":"w","generator":"nope","class":"audio","deadline_ms":50}"#),
                "unknown workload generator `nope`".to_string(),
            ),
            (
                entry(
                    r#"{"generator":"constant_rate","class":"audio","packets_per_sec":50,
                         "packet_bytes":120,"deadline_ms":50}"#,
                ),
                "missing required key `id`".to_string(),
            ),
            (
                entry(
                    r#"{"id":"w","generator":"constant_rate","class":"video_x",
                         "packets_per_sec":50,"packet_bytes":120,"deadline_ms":50}"#,
                ),
                "unknown traffic class `video_x`".to_string(),
            ),
            (
                entry(
                    r#"{"id":"w","generator":"constant_rate","class":"audio",
                         "packets_per_sec":0,"packet_bytes":120,"deadline_ms":50}"#,
                ),
                "`packets_per_sec` must be at least 1".to_string(),
            ),
            (
                entry(
                    r#"{"id":"w","generator":"constant_rate","class":"audio",
                         "packets_per_sec":50,"packet_bytes":120,"deadline_ms":50,"bogus":1}"#,
                ),
                "unknown key `bogus`".to_string(),
            ),
            (
                entry(
                    r#"{"id":"w","generator":"screen_scroll","class":"audio","idle_ms":4000,
                         "burst_ms":500,"burst_interval_ms":16,"packet_bytes":1200,
                         "deadline_ms":100,"keyframe_factor":2}"#,
                ),
                "unknown key `keyframe_factor`".to_string(),
            ),
            (
                entry(
                    r#"{"id":"w","generator":"variable_bitrate","class":"video_delta",
                         "keyframe_class":"video_key","min_kbps":2500,"max_kbps":500,
                         "segment_ms":2000,"frame_interval_ms":40,
                         "keyframe_interval_ms":2000,"keyframe_factor":5,"deadline_ms":200}"#,
                ),
                "must be at least min_kbps (2500)".to_string(),
            ),
            (
                format!(r#"{{"schema_version":1,"workloads":[{good_constant},{good_constant}]}}"#),
                "two workloads declare id w".to_string(),
            ),
        ];
        for (text, expected) in cases {
            let value = crate::json::parse(&text).unwrap_or_else(|e| {
                panic!("the fixture itself must parse; the loader reports the rest: {e}")
            });
            let err = parse_workloads(&value).unwrap_err();
            assert!(
                err.to_string().contains(&expected),
                "{text} -> {err} (wanted {expected:?})"
            );
        }
    }

    #[test]
    fn a_broken_document_surfaces_as_a_json_error() {
        let dir = crate::tests::temp_dir("workloads-broken");
        let path = dir.join("workloads.json");
        std::fs::write(&path, r#"{"schema_version":1,"workloads":[{"id":}"#).unwrap();
        let err = load_workloads(&path).unwrap_err();
        assert!(
            err.to_string().contains("not valid JSON"),
            "broken document -> {err}"
        );
        let missing = dir.join("absent.json");
        assert!(matches!(
            load_workloads(&missing),
            Err(WorkloadError::Io(_))
        ));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn root_and_entry_shapes_are_checked() {
        assert_eq!(
            parse_workloads(&Json::Null),
            Err(WorkloadError::NotAnObject)
        );
        assert_eq!(
            parse_workloads(&Json::object(vec![("schema_version", Json::number(1))])),
            Err(WorkloadError::MissingKey {
                context: "workloads file",
                field: "workloads"
            })
        );
        let entry_not_object = Json::object(vec![
            ("schema_version", Json::number(1)),
            ("workloads", Json::Array(vec![Json::Str("w".into())])),
        ]);
        assert!(parse_workloads(&entry_not_object)
            .unwrap_err()
            .to_string()
            .contains("must be an object"));
    }
}
