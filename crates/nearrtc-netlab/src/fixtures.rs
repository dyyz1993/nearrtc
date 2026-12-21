//! Scenario fixtures: checked-in topology configuration under
//! `network-lab/scenarios/`.
//!
//! A fixture describes one direction's path set as the core model wants
//! it: at most one Direct path (`PathId(0)`) and at most
//! [`MAX_RELAY_PATHS`] relays (`PathId(1..=N)`). Every measurement is
//! optional; an absent measurement is loaded as `None`, never as zero.
//!
//! Fixture schema (version 1):
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "scenario_id": "M01",
//!   "description": "optional string",
//!   "seed": 1234,
//!   "direct": {
//!     "enabled": true,
//!     "metrics": { "...": 0 },
//!     "impairment": { "profile": "N03", "fail_windows": [] }
//!   },
//!   "relays": [ { "id": 1, "metrics": { "...": 0 }, "impairment": {} } ],
//!   "shared_bottleneck_groups": [ { "group": 1, "paths": [1, 2] } ]
//! }
//! ```
//!
//! `direct.enabled` names the Direct lifecycle: `true`/`false` keep their
//! plain always-on/disabled meaning, and the M05-M10 scenarios add the
//! string variants `"recovering"` (Direct starts down and recovers),
//! `"intermittent"` (Direct flaps) and `"asymmetric"` (uplink/downlink
//! mismatch). A string variant keeps the Direct path present; `false`, or
//! an absent `direct` key, removes it.
//!
//! Everything added for the M05-M10 scenarios is optional and additive:
//!
//! - `impairment` (on Direct and on any relay) names the N00-N07 profile
//!   of [`docs/NETWORK_TEST_MATRIX.md`](../../../docs/NETWORK_TEST_MATRIX.md)
//!   the path runs under and declares its failure windows and, optionally,
//!   when samples stop arriving. The scheduler simulator does not consume
//!   these windows yet; a harness applies them with `netem-apply.sh`.
//! - `shared_bottleneck_groups` declares the groups the per-path
//!   `shared_bottleneck_group` metric feeds to the scheduler's
//!   bottleneck accounting. When the block is present it must agree
//!   exactly with the per-path tags: every declared path carries the
//!   matching tag and every tagged path is declared. Tagging without the
//!   block stays allowed (relay-10 does exactly that).
//!
//! The `relay-1/2/4/10` fixtures predate all of this and load unchanged.
//!
//! Validation rejects malformed JSON, a `schema_version` other than 1,
//! more than [`MAX_RELAY_PATHS`] relays, duplicate or out-of-range relay
//! ids, ids that are not exactly `1..=N`, unknown keys and wrong value
//! types. Relay ids are returned in ascending order.

use core::fmt;
use std::path::{Path, PathBuf};

use nearrtc_core::{
    Confidence, ModelError, PathId, PathKind, PathMetrics, PathState, SessionPaths, MAX_RELAY_PATHS,
};

use crate::json::{Json, JsonError};

/// The fixture schema this crate understands.
pub const FIXTURE_SCHEMA_VERSION: u64 = 1;

/// How the fixture configures the Direct path: the variants
/// `direct.enabled` may name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectMode {
    /// No Direct path: the `direct` key is absent or `enabled` is `false`.
    Disabled,
    /// Plain always-on Direct: `enabled` is `true`.
    Always,
    /// Direct starts down and recovers mid-run: `enabled` is
    /// `"recovering"` (M06).
    Recovering,
    /// Direct flaps up and down: `enabled` is `"intermittent"` (M07).
    Intermittent,
    /// Direct runs with an uplink/downlink mismatch: `enabled` is
    /// `"asymmetric"` (M10).
    Asymmetric,
}

impl DirectMode {
    /// Whether the scenario carries a Direct path ([`PathId(0)`]).
    pub fn present(self) -> bool {
        self != DirectMode::Disabled
    }
}

/// One declared failure window: the path fails from `from_ms` inclusive
/// until `until_ms` exclusive, then returns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImpairmentWindow {
    /// First millisecond the path is down.
    pub from_ms: u64,
    /// First millisecond the path is back.
    pub until_ms: u64,
}

/// A path's declared impairment: the matrix profile it runs under, its
/// failure windows and when its samples stop arriving.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Impairment {
    /// The N00-N07 profile of `docs/NETWORK_TEST_MATRIX.md` the fixture
    /// references, when it names one. N05-N07 stay symbolic: the fixture
    /// names them, the netem scripts realize them.
    pub profile: Option<String>,
    /// Failure windows, ascending, non-overlapping and non-empty.
    pub fail_windows: Vec<ImpairmentWindow>,
    /// From this time on the path stops sampling and goes stale.
    pub stale_from_ms: Option<u64>,
}

/// One declared shared-bottleneck group: the label and the path ids that
/// compete for the same link. This mirrors the per-path
/// `shared_bottleneck_group` metric the scheduler's bottleneck module
/// groups by; the two must agree exactly when the declaration is present.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharedBottleneckGroup {
    /// The group label paths are tagged with.
    pub group: u16,
    /// Member path ids, ascending. `PathId(0)` is Direct.
    pub paths: Vec<PathId>,
}

/// One loaded scenario fixture: the send-set topology of a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scenario {
    /// Scenario identifier from the fixture, e.g. `M01`.
    pub scenario_id: String,
    /// Free-form description, absent when the fixture omits it.
    pub description: Option<String>,
    /// Deterministic run seed, absent when the fixture omits it.
    pub seed: Option<u64>,
    /// The Direct lifecycle the fixture names.
    pub direct_mode: DirectMode,
    /// The Direct path when [`Scenario::direct_mode`] names a present
    /// mode, else `None`.
    pub direct: Option<PathMetrics>,
    /// Relay paths, ascending by [`PathId`].
    pub relays: Vec<PathMetrics>,
    /// Declared impairment blocks as `(path, impairment)`, ascending by
    /// [`PathId`]; only paths that declare one appear.
    pub impairments: Vec<(PathId, Impairment)>,
    /// Declared shared-bottleneck groups, ascending by group id; empty
    /// when the fixture declares none.
    pub shared_bottleneck_groups: Vec<SharedBottleneckGroup>,
}

impl Scenario {
    /// All paths of the scenario: Direct first, then the relays.
    pub fn paths(&self) -> Vec<PathMetrics> {
        self.direct
            .iter()
            .chain(self.relays.iter())
            .cloned()
            .collect()
    }

    /// Number of relay paths configured by the fixture.
    pub fn relay_count(&self) -> usize {
        self.relays.len()
    }

    /// The impairment block declared for `path`, if any.
    pub fn impairment_for(&self, path: PathId) -> Option<&Impairment> {
        self.impairments
            .iter()
            .find(|(id, _)| *id == path)
            .map(|(_, impairment)| impairment)
    }

    /// Builds the core session path set from the fixture. Relays are
    /// already validated, so this fails only if the core model and the
    /// fixture validator ever disagree.
    pub fn session_paths(&self) -> Result<SessionPaths, ModelError> {
        SessionPaths::new(self.direct.clone(), self.relays.clone())
    }
}

/// Why a fixture could not be loaded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FixtureError {
    /// The file could not be read.
    Io(String),
    /// The file is not well-formed JSON.
    Json(JsonError),
    /// The top-level value is not an object.
    NotAnObject,
    /// A required key is missing from `context`.
    MissingField {
        context: &'static str,
        field: &'static str,
    },
    /// `schema_version` is present but not [`FIXTURE_SCHEMA_VERSION`].
    WrongSchemaVersion { expected: u64, found: u64 },
    /// `context` holds a key the schema does not define.
    UnknownKey { context: &'static str, key: String },
    /// A value has the wrong JSON type.
    BadType {
        context: &'static str,
        field: String,
        expected: &'static str,
    },
    /// `state` is not a known [`PathState`] name.
    UnknownState(String),
    /// `confidence` is not a known [`Confidence`] name.
    UnknownConfidence(String),
    /// More than [`MAX_RELAY_PATHS`] relays were supplied.
    TooManyRelays { count: usize },
    /// The same relay id appears more than once.
    DuplicateRelayId(u16),
    /// A relay id is outside `1..=[MAX_RELAY_PATHS]`; id 0 is reserved
    /// for the Direct path.
    RelayIdOutOfRange { found: u64 },
    /// Relay ids are not exactly `1..=N` without gaps.
    RelayIdGap { expected: u16, found: u16 },
    /// `direct.enabled` is a string that names no [`DirectMode`].
    UnknownDirectMode(String),
    /// An `impairment.profile` names no row of [`IMPAIRMENT_PROFILES`].
    UnknownImpairmentProfile(String),
    /// An impairment window is empty (`until_ms <= from_ms`).
    InvalidImpairmentWindow { from_ms: u64, until_ms: u64 },
    /// Two impairment windows overlap after ascending sort.
    OverlappingImpairmentWindows {
        previous_until_ms: u64,
        next_from_ms: u64,
    },
    /// The same shared-bottleneck group id is declared twice.
    DuplicateBottleneckGroup(u16),
    /// A shared-bottleneck declaration names a path the fixture does not
    /// have (out of range, or Direct while Direct is disabled).
    UnknownBottleneckPath { path: u64 },
    /// The group declaration and the per-path
    /// `shared_bottleneck_group` tags disagree: `declared` is the group
    /// the path was declared under (`None` when the path is tagged but
    /// never declared) and `tagged` the tag the path carries (`None` when
    /// it carries none).
    BottleneckDeclarationMismatch {
        path: u16,
        declared: Option<u16>,
        tagged: Option<u16>,
    },
    /// The core model rejected the assembled path set.
    Model(ModelError),
}

/// The N00-N07 profile names an `impairment.profile` may reference. The
/// rows live in `docs/NETWORK_TEST_MATRIX.md`; N05-N07 stay symbolic there
/// (`tests/netem_profiles.rs` enforces that), so a fixture only names
/// them and the netem scripts realize them.
pub const IMPAIRMENT_PROFILES: [&str; 8] = ["N00", "N01", "N02", "N03", "N04", "N05", "N06", "N07"];

impl fmt::Display for FixtureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FixtureError::Io(msg) => write!(f, "cannot read fixture: {msg}"),
            FixtureError::Json(e) => write!(f, "fixture is not valid JSON: {e}"),
            FixtureError::NotAnObject => {
                write!(f, "fixture root must be a JSON object")
            }
            FixtureError::MissingField { context, field } => {
                write!(f, "{context} is missing required key `{field}`")
            }
            FixtureError::WrongSchemaVersion { expected, found } => write!(
                f,
                "unsupported fixture schema_version {found} (expected {expected})"
            ),
            FixtureError::UnknownKey { context, key } => {
                write!(f, "unknown key `{key}` in {context}")
            }
            FixtureError::BadType {
                context,
                field,
                expected,
            } => {
                write!(f, "{context}.`{field}` must be {expected}")
            }
            FixtureError::UnknownState(name) => {
                write!(f, "unknown path state `{name}`")
            }
            FixtureError::UnknownConfidence(name) => {
                write!(f, "unknown confidence `{name}`")
            }
            FixtureError::TooManyRelays { count } => {
                write!(f, "too many relay paths: {count} > {MAX_RELAY_PATHS}")
            }
            FixtureError::DuplicateRelayId(id) => {
                write!(f, "duplicate relay id {id}")
            }
            FixtureError::RelayIdOutOfRange { found } => write!(
                f,
                "relay id {found} out of range: relays are 1..={MAX_RELAY_PATHS}, 0 is Direct"
            ),
            FixtureError::RelayIdGap { expected, found } => write!(
                f,
                "relay ids must be contiguous 1..=N: expected id {expected}, found {found}"
            ),
            FixtureError::UnknownDirectMode(name) => {
                write!(
                    f,
                    "unknown direct mode `{name}` (expected true, false, \
                     \"recovering\", \"intermittent\" or \"asymmetric\")"
                )
            }
            FixtureError::UnknownImpairmentProfile(name) => write!(
                f,
                "unknown impairment profile `{name}` (expected one of {IMPAIRMENT_PROFILES:?})"
            ),
            FixtureError::InvalidImpairmentWindow { from_ms, until_ms } => write!(
                f,
                "impairment window {from_ms}..{until_ms} is empty: until_ms must exceed from_ms"
            ),
            FixtureError::OverlappingImpairmentWindows {
                previous_until_ms,
                next_from_ms,
            } => write!(
                f,
                "impairment windows overlap: a window starts at {next_from_ms} \
                 before the previous one ends at {previous_until_ms}"
            ),
            FixtureError::DuplicateBottleneckGroup(id) => {
                write!(f, "shared-bottleneck group {id} is declared twice")
            }
            FixtureError::UnknownBottleneckPath { path } => write!(
                f,
                "shared-bottleneck group names path {path}, which the fixture has no \
                 Direct or relay path for"
            ),
            FixtureError::BottleneckDeclarationMismatch {
                path,
                declared,
                tagged,
            } => write!(
                f,
                "shared-bottleneck wiring disagrees on path {path}: declared {declared:?}, \
                 tagged {tagged:?}"
            ),
            FixtureError::Model(e) => write!(f, "fixture rejected by model: {e}"),
        }
    }
}

impl std::error::Error for FixtureError {}

/// Directory holding the checked-in scenario fixtures:
/// `<workspace>/network-lab/scenarios`.
pub fn scenarios_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../network-lab/scenarios")
}

/// Path of the `relay-N.json` fixture for `N` relay paths.
pub fn relay_fixture_path(relay_count: u16) -> PathBuf {
    scenario_fixture_path(&format!("relay-{relay_count}"))
}

/// Path of a named scenario fixture, e.g. `m05.json` for `"m05"`.
pub fn scenario_fixture_path(name: &str) -> PathBuf {
    scenarios_dir().join(format!("{name}.json"))
}

/// Loads and validates a fixture file.
pub fn load_scenario_file(path: &Path) -> Result<Scenario, FixtureError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| FixtureError::Io(format!("{}: {e}", path.display())))?;
    parse_scenario(&text)
}

/// Loads the `relay-{1,2,4,10}.json` fixture for `relay_count` relays.
pub fn load_relay_scenario(relay_count: u16) -> Result<Scenario, FixtureError> {
    load_scenario_file(&relay_fixture_path(relay_count))
}

/// Parses fixture text into a validated [`Scenario`].
pub fn parse_scenario(text: &str) -> Result<Scenario, FixtureError> {
    let root = crate::json::parse(text).map_err(FixtureError::Json)?;
    scenario_from_json(&root)
}

/// Builds a validated [`Scenario`] from an already-parsed JSON document.
pub fn scenario_from_json(root: &Json) -> Result<Scenario, FixtureError> {
    let pairs = root.as_object().ok_or(FixtureError::NotAnObject)?;
    scenario_from_pairs(pairs)
}

fn scenario_from_pairs(pairs: &[(String, Json)]) -> Result<Scenario, FixtureError> {
    let mut schema_version: Option<u64> = None;
    let mut scenario_id: Option<String> = None;
    let mut description: Option<String> = None;
    let mut seed: Option<u64> = None;
    let mut direct: Option<Option<PathMetrics>> = None;
    let mut direct_mode: Option<DirectMode> = None;
    let mut direct_impairment: Option<Option<Impairment>> = None;
    let mut relays: Option<Vec<PathMetrics>> = None;
    let mut relay_impairments: Vec<(PathId, Impairment)> = Vec::new();
    let mut declared_groups: Option<Vec<(u16, Vec<u64>)>> = None;

    for (key, value) in pairs {
        match key.as_str() {
            "schema_version" => schema_version = Some(as_u64(value, "scenario", key)?),
            "scenario_id" => scenario_id = Some(as_str(value, "scenario", key)?.to_string()),
            "description" => description = Some(as_str(value, "scenario", key)?.to_string()),
            "seed" => seed = Some(as_u64(value, "scenario", key)?),
            "direct" => {
                let (metrics, mode, impairment) = direct_from_json(value)?;
                direct = Some(metrics);
                direct_mode = Some(mode);
                direct_impairment = Some(impairment);
            }
            "relays" => {
                let (paths, impairments) = relays_from_json(value)?;
                relays = Some(paths);
                relay_impairments = impairments;
            }
            "shared_bottleneck_groups" => {
                declared_groups = Some(shared_bottleneck_groups_from_json(value)?);
            }
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "scenario",
                    key: other.to_string(),
                });
            }
        }
    }

    let schema_version = schema_version.ok_or(FixtureError::MissingField {
        context: "scenario",
        field: "schema_version",
    })?;
    if schema_version != FIXTURE_SCHEMA_VERSION {
        return Err(FixtureError::WrongSchemaVersion {
            expected: FIXTURE_SCHEMA_VERSION,
            found: schema_version,
        });
    }
    let scenario_id = scenario_id.ok_or(FixtureError::MissingField {
        context: "scenario",
        field: "scenario_id",
    })?;
    let relays = relays.ok_or(FixtureError::MissingField {
        context: "scenario",
        field: "relays",
    })?;

    // An absent `direct` key is the same as `enabled: false`.
    let direct = direct.flatten();
    let direct_mode = direct_mode.unwrap_or(DirectMode::Disabled);

    // Impairment blocks, ascending by path id: Direct first, then relays.
    let mut impairments: Vec<(PathId, Impairment)> = Vec::new();
    if let Some(impairment) = direct_impairment.flatten() {
        impairments.push((PathId(0), impairment));
    }
    impairments.extend(relay_impairments);
    impairments.sort_by_key(|(id, _)| id.0);

    // A present group declaration must name paths the fixture actually
    // has, and must agree exactly with the per-path tags; absent, the
    // tags stand alone.
    let mut shared_bottleneck_groups = Vec::new();
    if let Some(declared_groups) = declared_groups {
        for (group, paths) in declared_groups {
            for path in &paths {
                let known = if *path == 0 {
                    direct.is_some()
                } else {
                    *path <= relays.len() as u64
                };
                if !known {
                    return Err(FixtureError::UnknownBottleneckPath { path: *path });
                }
            }
            shared_bottleneck_groups.push(SharedBottleneckGroup {
                group,
                paths: paths.into_iter().map(|id| PathId(id as u16)).collect(),
            });
        }
        validate_bottleneck_wiring(&shared_bottleneck_groups, direct.as_ref(), &relays)?;
    }

    Ok(Scenario {
        scenario_id,
        description,
        seed,
        direct_mode,
        direct,
        relays,
        impairments,
        shared_bottleneck_groups,
    })
}

/// Reads `direct.enabled`: a boolean or one of the lifecycle variant
/// strings.
fn direct_mode_from_json(value: &Json) -> Result<DirectMode, FixtureError> {
    if let Some(flag) = value.as_bool() {
        return Ok(if flag {
            DirectMode::Always
        } else {
            DirectMode::Disabled
        });
    }
    let name = value.as_str().ok_or(FixtureError::BadType {
        context: "direct",
        field: "enabled".to_string(),
        expected: "a boolean or a mode string",
    })?;
    match name {
        "recovering" => Ok(DirectMode::Recovering),
        "intermittent" => Ok(DirectMode::Intermittent),
        "asymmetric" => Ok(DirectMode::Asymmetric),
        other => Err(FixtureError::UnknownDirectMode(other.to_string())),
    }
}

fn direct_from_json(
    value: &Json,
) -> Result<(Option<PathMetrics>, DirectMode, Option<Impairment>), FixtureError> {
    let pairs = as_object(value, "scenario", "direct")?;
    let mut enabled: Option<DirectMode> = None;
    let mut metrics: Option<&Json> = None;
    let mut impairment: Option<&Json> = None;
    for (key, item) in pairs {
        match key.as_str() {
            "enabled" => enabled = Some(direct_mode_from_json(item)?),
            "metrics" => metrics = Some(item),
            "impairment" => impairment = Some(item),
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "direct",
                    key: other.to_string(),
                });
            }
        }
    }
    let mode = enabled.ok_or(FixtureError::MissingField {
        context: "direct",
        field: "enabled",
    })?;
    if !mode.present() {
        // Metrics and impairment on a disabled Direct are ignored.
        return Ok((None, mode, None));
    }
    let metrics = metrics_for(PathId(0), PathKind::Direct, metrics)?;
    let impairment = impairment.map(impairment_from_json).transpose()?;
    Ok((Some(metrics), mode, impairment))
}

fn relays_from_json(
    value: &Json,
) -> Result<(Vec<PathMetrics>, Vec<(PathId, Impairment)>), FixtureError> {
    let items = value.as_array().ok_or(FixtureError::BadType {
        context: "scenario",
        field: "relays".to_string(),
        expected: "an array",
    })?;
    if items.len() > MAX_RELAY_PATHS {
        return Err(FixtureError::TooManyRelays { count: items.len() });
    }

    let mut parsed: Vec<(u16, PathMetrics, Option<Impairment>)> = Vec::with_capacity(items.len());
    for item in items {
        parsed.push(relay_from_json(item)?);
    }
    // Canonical order: ascending PathId.
    parsed.sort_by_key(|(id, _, _)| *id);

    // Duplicates are reported before gaps: a repeated id also shifts the
    // expected sequence, but the duplicate is the primary defect.
    for window in parsed.windows(2) {
        if window[0].0 == window[1].0 {
            return Err(FixtureError::DuplicateRelayId(window[0].0));
        }
    }

    let mut relays = Vec::with_capacity(parsed.len());
    let mut impairments = Vec::new();
    for (index, (id, metrics, impairment)) in parsed.iter().enumerate() {
        let expected = (index + 1) as u16;
        if *id != expected {
            return Err(FixtureError::RelayIdGap {
                expected,
                found: *id,
            });
        }
        relays.push(metrics.clone());
        if let Some(impairment) = impairment {
            impairments.push((PathId(*id), impairment.clone()));
        }
    }
    Ok((relays, impairments))
}

fn relay_from_json(value: &Json) -> Result<(u16, PathMetrics, Option<Impairment>), FixtureError> {
    let pairs = as_object(value, "scenario", "relays").map_err(|_| FixtureError::BadType {
        context: "scenario",
        field: "relays".to_string(),
        expected: "an array of objects",
    })?;
    let mut id: Option<u64> = None;
    let mut metrics: Option<&Json> = None;
    let mut impairment: Option<&Json> = None;
    for (key, item) in pairs {
        match key.as_str() {
            "id" => id = Some(as_u64(item, "relay", key)?),
            "metrics" => metrics = Some(item),
            "impairment" => impairment = Some(item),
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "relay",
                    key: other.to_string(),
                });
            }
        }
    }
    let id = id.ok_or(FixtureError::MissingField {
        context: "relay",
        field: "id",
    })?;
    if id == 0 || id > MAX_RELAY_PATHS as u64 {
        return Err(FixtureError::RelayIdOutOfRange { found: id });
    }
    let metrics = metrics_for(PathId(id as u16), PathKind::Relay, metrics)?;
    let impairment = impairment.map(impairment_from_json).transpose()?;
    Ok((id as u16, metrics, impairment))
}

/// Reads one `impairment` block: an optional profile reference, optional
/// failure windows and an optional staleness time.
fn impairment_from_json(value: &Json) -> Result<Impairment, FixtureError> {
    let pairs = as_object(value, "impairment", "impairment")?;
    let mut impairment = Impairment::default();
    for (key, item) in pairs {
        match key.as_str() {
            "profile" => {
                let name = as_str(item, "impairment", key)?;
                if !IMPAIRMENT_PROFILES.contains(&name) {
                    return Err(FixtureError::UnknownImpairmentProfile(name.to_string()));
                }
                impairment.profile = Some(name.to_string());
            }
            "fail_windows" => {
                let items = item.as_array().ok_or(FixtureError::BadType {
                    context: "impairment",
                    field: "fail_windows".to_string(),
                    expected: "a non-empty array of window objects",
                })?;
                for window in items {
                    let pairs = window.as_object().ok_or(FixtureError::BadType {
                        context: "impairment",
                        field: "fail_windows".to_string(),
                        expected: "an array of window objects",
                    })?;
                    let mut from_ms: Option<u64> = None;
                    let mut until_ms: Option<u64> = None;
                    for (wkey, wvalue) in pairs {
                        match wkey.as_str() {
                            "from_ms" => from_ms = Some(as_u64(wvalue, "impairment window", wkey)?),
                            "until_ms" => {
                                until_ms = Some(as_u64(wvalue, "impairment window", wkey)?)
                            }
                            other => {
                                return Err(FixtureError::UnknownKey {
                                    context: "impairment window",
                                    key: other.to_string(),
                                });
                            }
                        }
                    }
                    let from_ms = from_ms.ok_or(FixtureError::MissingField {
                        context: "impairment window",
                        field: "from_ms",
                    })?;
                    let until_ms = until_ms.ok_or(FixtureError::MissingField {
                        context: "impairment window",
                        field: "until_ms",
                    })?;
                    impairment
                        .fail_windows
                        .push(ImpairmentWindow { from_ms, until_ms });
                }
                if impairment.fail_windows.is_empty() {
                    return Err(FixtureError::BadType {
                        context: "impairment",
                        field: "fail_windows".to_string(),
                        expected: "a non-empty array of window objects",
                    });
                }
            }
            "stale_from_ms" => impairment.stale_from_ms = Some(as_u64(item, "impairment", key)?),
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "impairment",
                    key: other.to_string(),
                });
            }
        }
    }
    // Windows are stored ascending and must be disjoint.
    impairment
        .fail_windows
        .sort_by_key(|w| (w.from_ms, w.until_ms));
    let mut previous_until: Option<u64> = None;
    for window in &impairment.fail_windows {
        if window.until_ms <= window.from_ms {
            return Err(FixtureError::InvalidImpairmentWindow {
                from_ms: window.from_ms,
                until_ms: window.until_ms,
            });
        }
        if let Some(prev) = previous_until {
            if window.from_ms < prev {
                return Err(FixtureError::OverlappingImpairmentWindows {
                    previous_until_ms: prev,
                    next_from_ms: window.from_ms,
                });
            }
        }
        previous_until = Some(window.until_ms);
    }
    Ok(impairment)
}

/// Reads the scenario-level `shared_bottleneck_groups` declaration as
/// `(group, raw path ids)` pairs, ascending by group id. Path ids stay
/// raw: range checks need the assembled path set and run once relays and
/// Direct are known.
fn shared_bottleneck_groups_from_json(value: &Json) -> Result<Vec<(u16, Vec<u64>)>, FixtureError> {
    let items = value.as_array().ok_or(FixtureError::BadType {
        context: "scenario",
        field: "shared_bottleneck_groups".to_string(),
        expected: "a non-empty array of group objects",
    })?;
    if items.is_empty() {
        return Err(FixtureError::BadType {
            context: "scenario",
            field: "shared_bottleneck_groups".to_string(),
            expected: "a non-empty array of group objects",
        });
    }

    let mut parsed: Vec<(u16, Vec<u64>)> = Vec::with_capacity(items.len());
    for item in items {
        let pairs = item.as_object().ok_or(FixtureError::BadType {
            context: "scenario",
            field: "shared_bottleneck_groups".to_string(),
            expected: "an array of group objects",
        })?;
        let mut group: Option<u16> = None;
        let mut paths: Option<Vec<u64>> = None;
        for (key, value) in pairs {
            match key.as_str() {
                "group" => {
                    let id = as_u64(value, "shared_bottleneck_groups", key)?;
                    group = Some(u16::try_from(id).map_err(|_| FixtureError::BadType {
                        context: "shared_bottleneck_groups",
                        field: "group".to_string(),
                        expected: "a u16",
                    })?);
                }
                "paths" => {
                    let items = value.as_array().ok_or(FixtureError::BadType {
                        context: "shared_bottleneck_groups",
                        field: "paths".to_string(),
                        expected: "a non-empty array of distinct path ids",
                    })?;
                    if items.is_empty() {
                        return Err(FixtureError::BadType {
                            context: "shared_bottleneck_groups",
                            field: "paths".to_string(),
                            expected: "a non-empty array of distinct path ids",
                        });
                    }
                    let mut ids = Vec::with_capacity(items.len());
                    for id in items {
                        ids.push(as_u64(id, "shared_bottleneck_groups", "paths")?);
                    }
                    paths = Some(ids);
                }
                other => {
                    return Err(FixtureError::UnknownKey {
                        context: "shared_bottleneck_groups",
                        key: other.to_string(),
                    });
                }
            }
        }
        let group = group.ok_or(FixtureError::MissingField {
            context: "shared_bottleneck_groups",
            field: "group",
        })?;
        let paths = paths.ok_or(FixtureError::MissingField {
            context: "shared_bottleneck_groups",
            field: "paths",
        })?;
        parsed.push((group, paths));
    }

    // Canonical order: ascending group id, duplicates rejected.
    parsed.sort_by_key(|(group, _)| *group);
    for window in parsed.windows(2) {
        if window[0].0 == window[1].0 {
            return Err(FixtureError::DuplicateBottleneckGroup(window[0].0));
        }
    }

    let mut groups = Vec::with_capacity(parsed.len());
    for (group, paths) in parsed {
        let mut ids: Vec<u64> = paths;
        ids.sort_unstable();
        for window in ids.windows(2) {
            if window[0] == window[1] {
                return Err(FixtureError::BadType {
                    context: "shared_bottleneck_groups",
                    field: "paths".to_string(),
                    expected: "a non-empty array of distinct path ids",
                });
            }
        }
        groups.push((group, ids));
    }
    Ok(groups)
}

/// Checks a present `shared_bottleneck_groups` declaration against the
/// per-path `shared_bottleneck_group` tags: every declared path must
/// carry the matching tag and every tagged path must be declared.
fn validate_bottleneck_wiring(
    groups: &[SharedBottleneckGroup],
    direct: Option<&PathMetrics>,
    relays: &[PathMetrics],
) -> Result<(), FixtureError> {
    if groups.is_empty() {
        return Ok(());
    }

    // The tag a path carries, if the path exists at all.
    let tag_of = |path: PathId| -> Option<Option<u16>> {
        if path.0 == 0 {
            direct.map(|d| d.shared_bottleneck_group)
        } else {
            relays
                .get(path.0 as usize - 1)
                .map(|r| r.shared_bottleneck_group)
        }
    };

    let mut declared: Vec<PathId> = Vec::new();
    for group in groups {
        for &path in &group.paths {
            if tag_of(path).is_none() {
                return Err(FixtureError::UnknownBottleneckPath {
                    path: u64::from(path.0),
                });
            }
            let tagged = tag_of(path).expect("path existence checked above");
            if tagged != Some(group.group) {
                return Err(FixtureError::BottleneckDeclarationMismatch {
                    path: path.0,
                    declared: Some(group.group),
                    tagged,
                });
            }
            declared.push(path);
        }
    }
    declared.sort_by_key(|path| path.0);
    declared.dedup();

    for path in direct.into_iter().chain(relays.iter()) {
        if let Some(tagged) = path.shared_bottleneck_group {
            if !declared.contains(&path.id) {
                return Err(FixtureError::BottleneckDeclarationMismatch {
                    path: path.id.0,
                    declared: None,
                    tagged: Some(tagged),
                });
            }
        }
    }
    Ok(())
}

/// Builds [`PathMetrics`] for one path slot; measurements absent from the
/// fixture stay `None`, and `send_queue_bytes` starts at zero.
fn metrics_for(
    id: PathId,
    kind: PathKind,
    metrics: Option<&Json>,
) -> Result<PathMetrics, FixtureError> {
    let mut m = PathMetrics {
        id,
        kind,
        state: PathState::Probing,
        rtt_p50_ms: None,
        rtt_p95_ms: None,
        jitter_p95_ms: None,
        loss_ppm: None,
        reorder_rate_ppm: None,
        estimated_rate_bps: None,
        send_queue_bytes: 0,
        last_ack_age_ms: None,
        shared_bottleneck_group: None,
        sample_ts_ms: None,
        confidence: None,
    };
    let Some(metrics) = metrics else {
        return Ok(m);
    };
    let pairs = as_object(metrics, "path", "metrics")?;
    for (key, value) in pairs {
        let field = key.as_str();
        match field {
            "state" => m.state = state_from_json(value)?,
            "confidence" => m.confidence = confidence_from_json(value)?,
            "rtt_p50_ms" => m.rtt_p50_ms = Some(as_u32(value, "metrics", field)?),
            "rtt_p95_ms" => m.rtt_p95_ms = Some(as_u32(value, "metrics", field)?),
            "jitter_p95_ms" => m.jitter_p95_ms = Some(as_u32(value, "metrics", field)?),
            "loss_ppm" => m.loss_ppm = Some(as_u32(value, "metrics", field)?),
            "reorder_rate_ppm" => m.reorder_rate_ppm = Some(as_u32(value, "metrics", field)?),
            "estimated_rate_bps" => m.estimated_rate_bps = Some(as_u64(value, "metrics", field)?),
            "send_queue_bytes" => m.send_queue_bytes = as_u64(value, "metrics", field)?,
            "last_ack_age_ms" => m.last_ack_age_ms = Some(as_u32(value, "metrics", field)?),
            "shared_bottleneck_group" => {
                let group = as_u32(value, "metrics", field)?;
                m.shared_bottleneck_group =
                    Some(u16::try_from(group).map_err(|_| FixtureError::BadType {
                        context: "metrics",
                        field: field.to_string(),
                        expected: "a u16",
                    })?);
            }
            "sample_ts_ms" => m.sample_ts_ms = Some(as_u64(value, "metrics", field)?),
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "metrics",
                    key: other.to_string(),
                });
            }
        }
    }
    Ok(m)
}

fn state_from_json(value: &Json) -> Result<PathState, FixtureError> {
    let name = as_str(value, "metrics", "state")?;
    match name {
        "probing" => Ok(PathState::Probing),
        "healthy" => Ok(PathState::Healthy),
        "degraded" => Ok(PathState::Degraded),
        "failed" => Ok(PathState::Failed),
        "draining" => Ok(PathState::Draining),
        other => Err(FixtureError::UnknownState(other.to_string())),
    }
}

fn confidence_from_json(value: &Json) -> Result<Option<Confidence>, FixtureError> {
    let name = as_str(value, "metrics", "confidence")?;
    match name {
        "low" => Ok(Some(Confidence::Low)),
        "medium" => Ok(Some(Confidence::Medium)),
        "high" => Ok(Some(Confidence::High)),
        other => Err(FixtureError::UnknownConfidence(other.to_string())),
    }
}

fn as_bool(value: &Json, context: &'static str, field: &str) -> Result<bool, FixtureError> {
    value.as_bool().ok_or_else(|| FixtureError::BadType {
        context,
        field: field.to_string(),
        expected: "a boolean",
    })
}

fn as_str<'a>(
    value: &'a Json,
    context: &'static str,
    field: &str,
) -> Result<&'a str, FixtureError> {
    value.as_str().ok_or_else(|| FixtureError::BadType {
        context,
        field: field.to_string(),
        expected: "a string",
    })
}

fn as_u64(value: &Json, context: &'static str, field: &str) -> Result<u64, FixtureError> {
    value.as_u64().ok_or_else(|| FixtureError::BadType {
        context,
        field: field.to_string(),
        expected: "an unsigned integer",
    })
}

fn as_u32(value: &Json, context: &'static str, field: &str) -> Result<u32, FixtureError> {
    value.as_u32().ok_or_else(|| FixtureError::BadType {
        context,
        field: field.to_string(),
        expected: "a u32",
    })
}

fn as_object<'a>(
    value: &'a Json,
    context: &'static str,
    field: &str,
) -> Result<&'a [(String, Json)], FixtureError> {
    value.as_object().ok_or_else(|| FixtureError::BadType {
        context,
        field: field.to_string(),
        expected: "an object",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relay(id: u64) -> Json {
        Json::object(vec![("id", Json::number(id))])
    }

    fn fixture_json(schema_version: &str, relays: &[Json]) -> String {
        let relay_text: Vec<String> = relays.iter().map(|r| r.to_json_string()).collect();
        format!(
            r#"{{"schema_version":{schema_version},"scenario_id":"M01","relays":[{}]}}"#,
            relay_text.join(",")
        )
    }

    fn fixture(schema_version: &str, relays: &[Json]) -> Scenario {
        parse_scenario(&fixture_json(schema_version, relays)).unwrap()
    }

    fn err_of(text: &str) -> FixtureError {
        parse_scenario(text).unwrap_err()
    }

    #[test]
    fn loads_all_checked_in_fixtures() {
        for (relay_count, scenario_id) in [(1, "M01"), (2, "M02"), (4, "M03"), (10, "M04")] {
            let scenario = load_relay_scenario(relay_count)
                .unwrap_or_else(|e| panic!("relay-{relay_count}.json should load: {e}"));
            assert_eq!(scenario.scenario_id, scenario_id);
            assert_eq!(scenario.relay_count(), usize::from(relay_count));
            let direct = scenario.direct.as_ref().expect("direct enabled");
            assert_eq!(direct.id, PathId(0));
            assert_eq!(direct.kind, PathKind::Direct);
            assert_eq!(direct.state, PathState::Healthy);
            for (i, relay) in scenario.relays.iter().enumerate() {
                assert_eq!(relay.id, PathId((i + 1) as u16));
                assert_eq!(relay.kind, PathKind::Relay);
            }
            assert_eq!(
                scenario
                    .session_paths()
                    .unwrap()
                    .len_for(nearrtc_core::Direction::Send),
                relay_count as usize + 1
            );
            // Absent measurements are None, never zero.
            let with_none = scenario
                .relays
                .iter()
                .find(|r| r.rtt_p95_ms.is_none())
                .expect("each fixture has a relay without measurements");
            assert_eq!(with_none.rtt_p50_ms, None);
            assert_eq!(with_none.loss_ppm, None);
            assert_eq!(with_none.estimated_rate_bps, None);
            assert_eq!(with_none.send_queue_bytes, 0);
        }
    }

    #[test]
    fn fixture_paths_cover_all_relay_counts() {
        for count in [1u16, 2, 4, 10] {
            let path = relay_fixture_path(count);
            let name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(name, format!("relay-{count}.json"));
            assert!(path.is_file(), "{path:?} should exist");
        }
        assert!(scenarios_dir().ends_with("network-lab/scenarios"));
    }

    #[test]
    fn accepts_minimal_fixture() {
        let s = fixture("1", &[relay(1)]);
        assert_eq!(s.scenario_id, "M01");
        assert_eq!(s.description, None);
        assert_eq!(s.seed, None);
        assert_eq!(s.direct, None);
        assert_eq!(s.relay_count(), 1);
        let relay = &s.relays[0];
        assert_eq!(relay.id, PathId(1));
        assert_eq!(relay.kind, PathKind::Relay);
        assert_eq!(relay.state, PathState::Probing);
        assert_eq!(relay.rtt_p50_ms, None);
        assert_eq!(relay.confidence, None);
        // Order of paths(): direct first, then relays.
        assert_eq!(s.paths().len(), 1);
    }

    #[test]
    fn loads_optional_metrics() {
        let text = r#"{
            "schema_version": 1,
            "scenario_id": "M02",
            "description": "two relays",
            "seed": 7,
            "direct": {"enabled": false},
            "relays": [
                {"id": 1, "metrics": {
                    "state": "healthy",
                    "rtt_p50_ms": 80,
                    "rtt_p95_ms": 120,
                    "jitter_p95_ms": 9,
                    "loss_ppm": 20000,
                    "reorder_rate_ppm": 500,
                    "estimated_rate_bps": 8000000,
                    "send_queue_bytes": 4096,
                    "last_ack_age_ms": 33,
                    "shared_bottleneck_group": 2,
                    "sample_ts_ms": 123456,
                    "confidence": "low"
                }},
                {"id": 2, "metrics": {"state": "draining", "confidence": "high"}}
            ]
        }"#;
        let s = parse_scenario(text).unwrap();
        assert_eq!(s.scenario_id, "M02");
        assert_eq!(s.description.as_deref(), Some("two relays"));
        assert_eq!(s.seed, Some(7));
        assert_eq!(s.direct, None);
        let r1 = &s.relays[0];
        assert_eq!(r1.state, PathState::Healthy);
        assert_eq!(r1.rtt_p50_ms, Some(80));
        assert_eq!(r1.rtt_p95_ms, Some(120));
        assert_eq!(r1.jitter_p95_ms, Some(9));
        assert_eq!(r1.loss_ppm, Some(20_000));
        assert_eq!(r1.reorder_rate_ppm, Some(500));
        assert_eq!(r1.estimated_rate_bps, Some(8_000_000));
        assert_eq!(r1.send_queue_bytes, 4096);
        assert_eq!(r1.last_ack_age_ms, Some(33));
        assert_eq!(r1.shared_bottleneck_group, Some(2));
        assert_eq!(r1.sample_ts_ms, Some(123_456));
        assert_eq!(r1.confidence, Some(Confidence::Low));
        let r2 = &s.relays[1];
        assert_eq!(r2.state, PathState::Draining);
        assert_eq!(r2.confidence, Some(Confidence::High));
        assert_eq!(r2.rtt_p50_ms, None);
    }

    #[test]
    fn disabled_direct_is_absent_even_with_metrics() {
        let text = r#"{
            "schema_version": 1,
            "scenario_id": "M05",
            "relays": [{"id": 1}],
            "direct": {"enabled": false, "metrics": {"state": "failed"}}
        }"#;
        let s = parse_scenario(text).unwrap();
        assert_eq!(s.direct, None);
    }

    #[test]
    fn rejects_wrong_schema_version() {
        // Values that are not JSON unsigned integers at all (`1.0`, `-1`)
        // are syntax errors under the strict reader; see
        // json::tests::rejects_non_unsigned_numbers.
        for version in ["0", "2", "null", "\"1\"", "true", "{}"] {
            let text = format!(r#"{{"schema_version":{version},"scenario_id":"M01","relays":[]}}"#);
            let err = err_of(&text);
            assert!(
                matches!(
                    err,
                    FixtureError::WrongSchemaVersion { .. } | FixtureError::BadType { .. }
                ),
                "schema_version {version} -> {err:?}"
            );
        }
        let err = err_of(&fixture_json("2", &[]));
        assert_eq!(
            err,
            FixtureError::WrongSchemaVersion {
                expected: FIXTURE_SCHEMA_VERSION,
                found: 2
            }
        );
        assert!(err.to_string().contains("schema_version"));
    }

    #[test]
    fn rejects_malformed_json() {
        // Only syntax errors are `Json`: a well-formed document whose root
        // is not an object is `NotAnObject` (see rejects_wrong_value_types).
        for text in ["", "{", "not json", "{\"a\":1", "\"unterminated"] {
            let err = err_of(text);
            assert!(matches!(err, FixtureError::Json(_)), "{text:?} -> {err:?}");
        }
        let err = err_of("{");
        assert!(err.to_string().contains("invalid JSON"));
    }

    #[test]
    fn rejects_eleven_relays() {
        let relays: Vec<Json> = (1..=11u64).map(relay).collect();
        assert_eq!(
            err_of(&fixture_json("1", &relays)),
            FixtureError::TooManyRelays { count: 11 }
        );
        // Ten is fine.
        let relays: Vec<Json> = (1..=10u64).map(relay).collect();
        assert_eq!(fixture("1", &relays).relay_count(), 10);
    }

    #[test]
    fn rejects_duplicate_relay_ids() {
        let text =
            r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":2},{"id":3},{"id":2}]}"#;
        assert_eq!(err_of(text), FixtureError::DuplicateRelayId(2));
        assert!(err_of(text).to_string().contains("duplicate relay id 2"));
    }

    #[test]
    fn rejects_relay_ids_outside_one_to_n() {
        let zero = r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":0}]}"#;
        assert_eq!(err_of(zero), FixtureError::RelayIdOutOfRange { found: 0 });
        let too_big = r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":11}]}"#;
        assert_eq!(
            err_of(too_big),
            FixtureError::RelayIdOutOfRange { found: 11 }
        );
        let gap = r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":1},{"id":3}]}"#;
        assert_eq!(
            err_of(gap),
            FixtureError::RelayIdGap {
                expected: 2,
                found: 3
            }
        );
    }

    #[test]
    fn rejects_missing_and_unknown_fields() {
        assert_eq!(
            err_of(r#"{"scenario_id":"M01","relays":[]}"#),
            FixtureError::MissingField {
                context: "scenario",
                field: "schema_version"
            }
        );
        assert_eq!(
            err_of(r#"{"schema_version":1,"relays":[]}"#),
            FixtureError::MissingField {
                context: "scenario",
                field: "scenario_id"
            }
        );
        assert_eq!(
            err_of(r#"{"schema_version":1,"scenario_id":"M01"}"#),
            FixtureError::MissingField {
                context: "scenario",
                field: "relays"
            }
        );
        assert_eq!(
            err_of(r#"{"schema_version":1,"scenario_id":"M01","relays":[{"metrics":{}}]}"#),
            FixtureError::MissingField {
                context: "relay",
                field: "id"
            }
        );
        assert_eq!(
            err_of(r#"{"schema_version":1,"scenario_id":"M01","direct":{}}"#),
            FixtureError::MissingField {
                context: "direct",
                field: "enabled"
            }
        );
        assert_eq!(
            err_of(r#"{"schema_version":1,"scenario_id":"M01","relays":[],"bogus":1}"#),
            FixtureError::UnknownKey {
                context: "scenario",
                key: "bogus".to_string()
            }
        );
    }

    #[test]
    fn rejects_wrong_value_types() {
        assert_eq!(
            err_of(r#"{"schema_version":1,"scenario_id":7,"relays":[]}"#),
            FixtureError::BadType {
                context: "scenario",
                field: "scenario_id".to_string(),
                expected: "a string"
            }
        );
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M01","direct":{"enabled":"yes"},"relays":[]}"#
            ),
            FixtureError::UnknownDirectMode("yes".to_string())
        );
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M01","direct":{"enabled":7},"relays":[]}"#
            ),
            FixtureError::BadType {
                context: "direct",
                field: "enabled".to_string(),
                expected: "a boolean or a mode string"
            }
        );
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":1,"metrics":{"rtt_p50_ms":4294967296}}]}"#
            ),
            FixtureError::BadType {
                context: "metrics",
                field: "rtt_p50_ms".to_string(),
                expected: "a u32"
            }
        );
        assert_eq!(err_of("[]"), FixtureError::NotAnObject);
        assert_eq!(err_of("null"), FixtureError::NotAnObject);
        assert_eq!(err_of("\"string\""), FixtureError::NotAnObject);
    }

    #[test]
    fn rejects_unknown_state_and_confidence() {
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":1,"metrics":{"state":"flapping"}}]}"#
            ),
            FixtureError::UnknownState("flapping".to_string())
        );
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":1,"metrics":{"confidence":"certain"}}]}"#
            ),
            FixtureError::UnknownConfidence("certain".to_string())
        );
    }

    #[test]
    fn session_paths_agrees_with_core_validation() {
        let relays: Vec<Json> = (1..=10u64).map(relay).collect();
        let s = fixture("1", &relays);
        assert!(s.session_paths().is_ok());
        // The model layer is the last line of defence.
        assert_eq!(s.session_paths().map(|p| p.paths().len()), Ok(10));
    }

    /// Loads one of the checked-in M05-M10 fixtures by file stem.
    fn load_m(name: &str) -> Scenario {
        load_scenario_file(&scenario_fixture_path(name))
            .unwrap_or_else(|e| panic!("{name}.json should load: {e}"))
    }

    #[test]
    fn loads_m05_through_m10() {
        // (file, scenario id, Direct mode, Direct state when present)
        let cases: [(&str, &str, DirectMode, Option<PathState>); 6] = [
            ("m05", "M05", DirectMode::Disabled, None),
            (
                "m06",
                "M06",
                DirectMode::Recovering,
                Some(PathState::Degraded),
            ),
            (
                "m07",
                "M07",
                DirectMode::Intermittent,
                Some(PathState::Healthy),
            ),
            ("m08", "M08", DirectMode::Always, Some(PathState::Healthy)),
            ("m09", "M09", DirectMode::Always, Some(PathState::Healthy)),
            (
                "m10",
                "M10",
                DirectMode::Asymmetric,
                Some(PathState::Healthy),
            ),
        ];
        for (file, id, mode, direct_state) in cases {
            let scenario = load_m(file);
            assert_eq!(scenario.scenario_id, id, "{file} id");
            assert_eq!(scenario.relay_count(), 10, "{file} relay count");
            assert_eq!(scenario.direct_mode, mode, "{file} direct mode");
            assert_eq!(
                scenario.direct.as_ref().map(|d| (d.id, d.kind, d.state)),
                direct_state.map(|state| (PathId(0), PathKind::Direct, state)),
                "{file} direct path"
            );
            assert_eq!(mode.present(), scenario.direct.is_some(), "{file} wiring");
            for (i, relay) in scenario.relays.iter().enumerate() {
                assert_eq!(relay.id, PathId((i + 1) as u16), "{file} relay order");
                assert_eq!(relay.kind, PathKind::Relay, "{file} relay kind");
            }
            scenario
                .session_paths()
                .unwrap_or_else(|e| panic!("{file} builds a session: {e}"));
        }
    }

    #[test]
    fn m05_disabled_direct_and_impaired_relay() {
        let m05 = load_m("m05");
        assert_eq!(m05.direct_mode, DirectMode::Disabled);
        assert_eq!(m05.direct, None);
        // Relays 9 and 10 carry no measurements: absent stays None.
        for relay in &m05.relays[8..10] {
            assert_eq!(relay.rtt_p95_ms, None);
            assert_eq!(relay.estimated_rate_bps, None);
        }
        // Relay 6 declares one N03 outage window.
        let impairment = m05
            .impairment_for(PathId(6))
            .expect("relay 6 declares an impairment");
        assert_eq!(impairment.profile.as_deref(), Some("N03"));
        assert_eq!(windows(&impairment.fail_windows), vec![(6_000, 9_000)]);
    }

    #[test]
    fn m06_recovering_direct_carries_a_recovery_window() {
        let m06 = load_m("m06");
        assert_eq!(m06.direct_mode, DirectMode::Recovering);
        let direct = m06.direct.as_ref().expect("recovering keeps Direct");
        assert_eq!(direct.state, PathState::Degraded, "mid-recovery snapshot");
        let impairment = m06
            .impairment_for(PathId(0))
            .expect("recovering Direct declares its outage");
        assert_eq!(impairment.profile.as_deref(), Some("N03"));
        assert_eq!(windows(&impairment.fail_windows), vec![(0, 4_000)]);
        // The relays carry no impairment blocks.
        assert_eq!(m06.impairments.len(), 1);
    }

    #[test]
    fn m07_intermittent_direct_flaps_in_declared_windows() {
        let m07 = load_m("m07");
        assert_eq!(m07.direct_mode, DirectMode::Intermittent);
        let direct = m07.direct.as_ref().expect("intermittent keeps Direct");
        assert_eq!(direct.state, PathState::Healthy, "healthy between flaps");
        let impairment = m07.impairment_for(PathId(0)).expect("flap windows");
        assert_eq!(impairment.profile.as_deref(), Some("N06"));
        assert_eq!(
            windows(&impairment.fail_windows),
            vec![(3_000, 5_000), (9_000, 12_000), (15_000, 17_000)]
        );
    }

    #[test]
    fn m08_relays_are_heterogeneous_and_fully_measured() {
        let m08 = load_m("m08");
        assert_eq!(m08.direct_mode, DirectMode::Always);
        assert!(m08.impairments.is_empty());
        assert!(m08.shared_bottleneck_groups.is_empty());
        let states: Vec<PathState> = m08.relays.iter().map(|r| r.state).collect();
        for expected in [
            PathState::Healthy,
            PathState::Degraded,
            PathState::Failed,
            PathState::Draining,
        ] {
            assert!(states.contains(&expected), "m08 states: {states:?}");
        }
        // Every relay is measured, and the rate spread is wide.
        for relay in &m08.relays {
            assert!(relay.rtt_p95_ms.is_some(), "relay {} measured", relay.id.0);
            assert!(relay.estimated_rate_bps.is_some());
        }
        let mut rates: Vec<u64> = m08
            .relays
            .iter()
            .filter_map(|r| r.estimated_rate_bps)
            .collect();
        rates.sort_unstable();
        rates.dedup();
        assert!(rates.len() >= 6, "m08 rate spread: {rates:?}");
    }

    #[test]
    fn m09_declares_shared_bottleneck_groups_exactly_as_tagged() {
        let m09 = load_m("m09");
        assert_eq!(m09.direct_mode, DirectMode::Always);
        assert_eq!(
            m09.shared_bottleneck_groups,
            vec![
                SharedBottleneckGroup {
                    group: 1,
                    paths: vec![PathId(1), PathId(2), PathId(3)]
                },
                SharedBottleneckGroup {
                    group: 2,
                    paths: vec![PathId(4), PathId(5)]
                },
                SharedBottleneckGroup {
                    group: 3,
                    paths: vec![PathId(7), PathId(8)]
                },
            ]
        );
        // Every relay's tag agrees with the declaration it appears under.
        for relay in &m09.relays {
            let declared = m09
                .shared_bottleneck_groups
                .iter()
                .find(|g| g.paths.contains(&relay.id))
                .map(|g| g.group);
            assert_eq!(
                relay.shared_bottleneck_group, declared,
                "relay {} wiring",
                relay.id.0
            );
        }
        // Relays 6, 9 and 10 are deliberately ungrouped.
        assert_eq!(m09.relays[5].shared_bottleneck_group, None);
        assert_eq!(m09.relays[8].shared_bottleneck_group, None);
        assert_eq!(m09.relays[9].shared_bottleneck_group, None);
    }

    #[test]
    fn m09_groups_feed_the_scheduler_bottleneck_module() {
        use nearrtc_scheduler::{bottleneck_report, HealthConfig, HealthTracker};

        let m09 = load_m("m09");
        let health = HealthTracker::new(HealthConfig::default());
        let report = bottleneck_report(&m09.paths(), &health, 100);
        // Direct, relay 6, relay 9 and relay 10 stand alone; three named
        // groups join them.
        assert_eq!(report.groups.len(), 7);
        let capacity = |group: u16| -> Option<u64> {
            report
                .groups
                .iter()
                .find(|g| g.group == Some(group))
                .and_then(|g| g.capacity_bps)
        };
        // Group capacity is the max of its members, never the sum.
        assert_eq!(capacity(1), Some(8_000_000), "max(8M, 8M, 8M)");
        assert_eq!(capacity(2), Some(6_000_000), "max(6M, 6M)");
        assert_eq!(capacity(3), Some(4_000_000), "max(4M, 4M)");
        assert_eq!(
            report.total_bps,
            Some(
                35_000_000 + 8_000_000 + 6_000_000 + 4_000_000 + 8_000_000 + 10_000_000 + 5_000_000
            )
        );
        // A naive sum over all eleven estimates would claim 102 Mbps.
        assert_ne!(report.total_bps, Some(102_000_000));
        assert!(!report.incomplete);
    }

    #[test]
    fn m10_asymmetric_direct_references_the_symbolic_profile() {
        let m10 = load_m("m10");
        assert_eq!(m10.direct_mode, DirectMode::Asymmetric);
        let direct = m10.direct.as_ref().expect("asymmetric keeps Direct");
        assert_eq!(direct.state, PathState::Healthy);
        let impairment = m10
            .impairment_for(PathId(0))
            .expect("asymmetric Direct names its profile");
        assert_eq!(impairment.profile.as_deref(), Some("N07"));
        assert!(impairment.fail_windows.is_empty(), "N07 stays symbolic");
        // Relays 1 and 6 share the asymmetric profile; the rest do not.
        assert_eq!(
            m10.impairment_for(PathId(1)).map(|i| i.profile.as_deref()),
            Some(Some("N07"))
        );
        assert_eq!(
            m10.impairment_for(PathId(6)).map(|i| i.profile.as_deref()),
            Some(Some("N07"))
        );
        assert_eq!(m10.impairments.len(), 3);
        assert_eq!(m10.impairment_for(PathId(2)), None);
    }

    #[test]
    fn m05_through_m10_round_trip_through_the_json_writer() {
        for name in ["m05", "m06", "m07", "m08", "m09", "m10"] {
            let text =
                std::fs::read_to_string(scenario_fixture_path(name)).expect("fixture readable");
            let root = crate::json::parse(&text).expect("fixture parses");
            let expected = scenario_from_json(&root).expect("fixture validates");
            let round_tripped = parse_scenario(&root.to_json_string())
                .unwrap_or_else(|e| panic!("{name} should round-trip: {e}"));
            assert_eq!(round_tripped, expected, "{name} round-trips unchanged");
        }
    }

    #[test]
    fn relay_fixtures_are_untouched_by_the_new_fields() {
        for count in [1u16, 2, 4, 10] {
            let scenario = load_relay_scenario(count).expect("relay fixture loads");
            assert_eq!(scenario.direct_mode, DirectMode::Always);
            assert!(scenario.impairments.is_empty(), "relay-{count} impairments");
            assert!(
                scenario.shared_bottleneck_groups.is_empty(),
                "relay-{count} declarations"
            );
        }
        // relay-10 tags paths without declaring the block: that stays legal.
        let relay10 = load_relay_scenario(10).unwrap();
        assert_eq!(relay10.relays[2].shared_bottleneck_group, Some(1));
    }

    fn windows(windows_list: &[ImpairmentWindow]) -> Vec<(u64, u64)> {
        windows_list
            .iter()
            .map(|w| (w.from_ms, w.until_ms))
            .collect()
    }

    #[test]
    fn direct_mode_variants_and_their_defaults() {
        // A string variant keeps Direct present even without metrics.
        let s = parse_scenario(
            r#"{"schema_version":1,"scenario_id":"M06","direct":{"enabled":"recovering"},"relays":[]}"#,
        )
        .unwrap();
        assert_eq!(s.direct_mode, DirectMode::Recovering);
        let direct = s.direct.expect("recovering keeps Direct present");
        assert_eq!(direct.id, PathId(0));
        assert_eq!(direct.kind, PathKind::Direct);
        assert_eq!(
            direct.state,
            PathState::Probing,
            "no metrics: default state"
        );

        // An absent direct key behaves exactly like enabled: false.
        let s = parse_scenario(r#"{"schema_version":1,"scenario_id":"M05","relays":[]}"#).unwrap();
        assert_eq!(s.direct_mode, DirectMode::Disabled);
        assert_eq!(s.direct, None);

        // Unknown mode names are rejected.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M07","direct":{"enabled":"flapping"},"relays":[]}"#
            ),
            FixtureError::UnknownDirectMode("flapping".to_string())
        );

        // A disabled Direct ignores both metrics and impairment.
        let s = parse_scenario(
            r#"{"schema_version":1,"scenario_id":"M05","direct":{"enabled":false,"impairment":{"profile":"N03"}},"relays":[]}"#,
        )
        .unwrap();
        assert_eq!(s.direct, None);
        assert!(s.impairments.is_empty());
    }

    #[test]
    fn rejects_bad_impairment_blocks() {
        let with_windows = |windows: &str| {
            format!(
                r#"{{"schema_version":1,"scenario_id":"M08","relays":[{{"id":1,"impairment":{{"profile":"N03","fail_windows":{windows}}}}}]}}"#
            )
        };
        // An empty window: until_ms must exceed from_ms.
        assert_eq!(
            err_of(&with_windows(r#"[{"from_ms":5000,"until_ms":5000}]"#)),
            FixtureError::InvalidImpairmentWindow {
                from_ms: 5_000,
                until_ms: 5_000
            }
        );
        // Overlap is detected after ascending sort.
        assert_eq!(
            err_of(&with_windows(
                r#"[{"from_ms":9000,"until_ms":12000},{"from_ms":3000,"until_ms":10000}]"#
            )),
            FixtureError::OverlappingImpairmentWindows {
                previous_until_ms: 10_000,
                next_from_ms: 9_000
            }
        );
        // Unknown profile names are rejected.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M08","relays":[{"id":1,"impairment":{"profile":"N08"}}]}"#
            ),
            FixtureError::UnknownImpairmentProfile("N08".to_string())
        );
        // Empty fail_windows arrays carry no information.
        assert!(matches!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M08","relays":[{"id":1,"impairment":{"fail_windows":[]}}]}"#
            ),
            FixtureError::BadType { .. }
        ));
        // Window bounds are required.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M08","relays":[{"id":1,"impairment":{"fail_windows":[{"from_ms":1}]}}]}"#
            ),
            FixtureError::MissingField {
                context: "impairment window",
                field: "until_ms"
            }
        );
        // Unknown keys stay rejected.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M08","relays":[{"id":1,"impairment":{"bogus":1}}]}"#
            ),
            FixtureError::UnknownKey {
                context: "impairment",
                key: "bogus".to_string()
            }
        );
    }

    #[test]
    fn rejects_inconsistent_bottleneck_declarations() {
        // Declared but untagged.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1},{"id":2}],"shared_bottleneck_groups":[{"group":1,"paths":[1,2]}]}"#
            ),
            FixtureError::BottleneckDeclarationMismatch {
                path: 1,
                declared: Some(1),
                tagged: None
            }
        );
        // Tagged under a group the declaration does not name.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1,"metrics":{"shared_bottleneck_group":1}}],"shared_bottleneck_groups":[{"group":2,"paths":[1]}]}"#
            ),
            FixtureError::BottleneckDeclarationMismatch {
                path: 1,
                declared: Some(2),
                tagged: Some(1)
            }
        );
        // Tagged but never declared.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1,"metrics":{"shared_bottleneck_group":1}},{"id":2,"metrics":{"shared_bottleneck_group":1}}],"shared_bottleneck_groups":[{"group":1,"paths":[2]}]}"#
            ),
            FixtureError::BottleneckDeclarationMismatch {
                path: 1,
                declared: None,
                tagged: Some(1)
            }
        );
        // Declared paths must exist: relay 11 does not.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1}],"shared_bottleneck_groups":[{"group":1,"paths":[1,11]}]}"#
            ),
            FixtureError::UnknownBottleneckPath { path: 11 }
        );
        // Direct may only be declared while Direct is enabled.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M05","relays":[{"id":1}],"shared_bottleneck_groups":[{"group":1,"paths":[0]}]}"#
            ),
            FixtureError::UnknownBottleneckPath { path: 0 }
        );
        // The same group id twice is a duplicate.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1,"metrics":{"shared_bottleneck_group":1}}],"shared_bottleneck_groups":[{"group":1,"paths":[1]},{"group":1,"paths":[1]}]}"#
            ),
            FixtureError::DuplicateBottleneckGroup(1)
        );
        // The same path twice within one group is rejected too.
        assert!(matches!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1,"metrics":{"shared_bottleneck_group":1}}],"shared_bottleneck_groups":[{"group":1,"paths":[1,1]}]}"#
            ),
            FixtureError::BadType { .. }
        ));
        // Unknown keys stay rejected.
        assert_eq!(
            err_of(
                r#"{"schema_version":1,"scenario_id":"M09","relays":[{"id":1}],"shared_bottleneck_groups":[{"group":1,"paths":[1],"bogus":2}]}"#
            ),
            FixtureError::UnknownKey {
                context: "shared_bottleneck_groups",
                key: "bogus".to_string()
            }
        );
    }
}
