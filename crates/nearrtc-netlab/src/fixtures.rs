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
//!   "direct": { "enabled": true, "metrics": { "...": 0 } },
//!   "relays": [ { "id": 1, "metrics": { "...": 0 } } ]
//! }
//! ```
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

/// One loaded scenario fixture: the send-set topology of a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scenario {
    /// Scenario identifier from the fixture, e.g. `M01`.
    pub scenario_id: String,
    /// Free-form description, absent when the fixture omits it.
    pub description: Option<String>,
    /// Deterministic run seed, absent when the fixture omits it.
    pub seed: Option<u64>,
    /// The Direct path when `direct.enabled` is true, else `None`.
    pub direct: Option<PathMetrics>,
    /// Relay paths, ascending by [`PathId`].
    pub relays: Vec<PathMetrics>,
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
    /// The core model rejected the assembled path set.
    Model(ModelError),
}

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
    scenarios_dir().join(format!("relay-{relay_count}.json"))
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
    let mut relays: Option<Vec<PathMetrics>> = None;

    for (key, value) in pairs {
        match key.as_str() {
            "schema_version" => schema_version = Some(as_u64(value, "scenario", key)?),
            "scenario_id" => scenario_id = Some(as_str(value, "scenario", key)?.to_string()),
            "description" => description = Some(as_str(value, "scenario", key)?.to_string()),
            "seed" => seed = Some(as_u64(value, "scenario", key)?),
            "direct" => direct = Some(direct_from_json(value)?),
            "relays" => relays = Some(relays_from_json(value)?),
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

    Ok(Scenario {
        scenario_id,
        description,
        seed,
        direct: direct.flatten(),
        relays,
    })
}

fn direct_from_json(value: &Json) -> Result<Option<PathMetrics>, FixtureError> {
    let pairs = as_object(value, "scenario", "direct")?;
    let mut enabled: Option<bool> = None;
    let mut metrics: Option<&Json> = None;
    for (key, item) in pairs {
        match key.as_str() {
            "enabled" => enabled = Some(as_bool(item, "direct", key)?),
            "metrics" => metrics = Some(item),
            other => {
                return Err(FixtureError::UnknownKey {
                    context: "direct",
                    key: other.to_string(),
                });
            }
        }
    }
    let enabled = enabled.ok_or(FixtureError::MissingField {
        context: "direct",
        field: "enabled",
    })?;
    if !enabled {
        // Metrics on a disabled Direct are ignored.
        return Ok(None);
    }
    Ok(Some(metrics_for(PathId(0), PathKind::Direct, metrics)?))
}

fn relays_from_json(value: &Json) -> Result<Vec<PathMetrics>, FixtureError> {
    let items = value.as_array().ok_or(FixtureError::BadType {
        context: "scenario",
        field: "relays".to_string(),
        expected: "an array",
    })?;
    if items.len() > MAX_RELAY_PATHS {
        return Err(FixtureError::TooManyRelays { count: items.len() });
    }

    let mut parsed: Vec<(u16, PathMetrics)> = Vec::with_capacity(items.len());
    for item in items {
        parsed.push(relay_from_json(item)?);
    }
    // Canonical order: ascending PathId.
    parsed.sort_by_key(|(id, _)| *id);

    // Duplicates are reported before gaps: a repeated id also shifts the
    // expected sequence, but the duplicate is the primary defect.
    for window in parsed.windows(2) {
        if window[0].0 == window[1].0 {
            return Err(FixtureError::DuplicateRelayId(window[0].0));
        }
    }

    let mut relays = Vec::with_capacity(parsed.len());
    for (index, (id, metrics)) in parsed.iter().enumerate() {
        let expected = (index + 1) as u16;
        if *id != expected {
            return Err(FixtureError::RelayIdGap {
                expected,
                found: *id,
            });
        }
        relays.push(metrics.clone());
    }
    Ok(relays)
}

fn relay_from_json(value: &Json) -> Result<(u16, PathMetrics), FixtureError> {
    let pairs = as_object(value, "scenario", "relays").map_err(|_| FixtureError::BadType {
        context: "scenario",
        field: "relays".to_string(),
        expected: "an array of objects",
    })?;
    let mut id: Option<u64> = None;
    let mut metrics: Option<&Json> = None;
    for (key, item) in pairs {
        match key.as_str() {
            "id" => id = Some(as_u64(item, "relay", key)?),
            "metrics" => metrics = Some(item),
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
    Ok((id as u16, metrics))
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
            FixtureError::BadType {
                context: "direct",
                field: "enabled".to_string(),
                expected: "a boolean"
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
}
