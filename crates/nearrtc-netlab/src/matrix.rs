//! The benchmark matrix: fixtures x impairment profiles x scheduler modes.
//!
//! One matrix cell is one fixture scenario (M01-M10 from
//! `network-lab/scenarios/`) run under one N00-N07 impairment profile
//! (from `network-lab/scenarios/profiles.json`, the same table as
//! `docs/NETWORK_TEST_MATRIX.md`) under one [`SchedulingMode`]. The cell
//! id is the three names joined with `-`, e.g. `M04-N03-striping`; ids
//! are unique because the three axes are.
//!
//! Cell enumeration order is fixed: scenarios in `relay_scenarios` file
//! order, profiles in `profiles` file order, modes in declaration order.
//! The checked-in data gives 10 x 8 x 3 = 240 cells.
//!
//! The profiles file names five concrete rows (N00-N04) and three
//! symbolic ones. The symbolic rows are realized here with the same
//! numbers the netem scripts configure, every one of them a declared
//! constant of this module:
//!
//! - N05 (step change): the two legs of the `transition` field, leg one
//!   until [`PROFILE_STEP_AT_MS`], leg two afterwards. A continuous
//!   simulator cannot run netem's two separate `--phase` invocations, so
//!   the step replaces the parameter set mid-run instead.
//! - N06 (burst loss): the Gilbert-Elliot machine netem's
//!   `loss gemodel` realizes, rescaled to the simulator's per-tick state
//!   machine (see [`BURST_*`]) so the profile's average burst loss is
//!   preserved.
//! - N07 (asymmetric): the send-direction leg the netem script
//!   configures for the `A -> B` namespace (see [`ASYMMETRIC_*`]).
//!
//! Nothing here is measured; every number is either read from
//! `profiles.json` or declared as a documented constant, and the
//! realization notes carried on each [`MatrixProfile`] say which.

use core::fmt;
use std::path::{Path, PathBuf};

use nearrtc_scheduler::{GilbertElliotConfig, ImpairmentParams, ImpairmentStep, SchedulingMode};

use crate::fixtures::{scenarios_dir, FixtureError, Scenario};
use crate::json::{Json, JsonError};

/// The scheduler modes a cell can run under, in declaration order.
pub const SCHEDULER_MODES: [SchedulingMode; 3] = [
    SchedulingMode::ActiveStandby,
    SchedulingMode::Striping,
    SchedulingMode::SelectiveReplication,
];

/// The tick the N05 step change fires at: mid-run, because the simulated
/// run ([`crate::run::SIM_DURATION_MS`]) gives both legs equal time.
pub const PROFILE_STEP_AT_MS: u64 = crate::run::SIM_DURATION_MS / 2;

// N06 burst loss, rescaled from netem-apply.sh's per-packet
// `loss gemodel 1% 8% 90% 0%` (bad runs of ~12.5 packets at 90% loss,
// 0% in good runs, ~10% average) to the simulator's per-tick burst
// state machine. With a 2-tick bad run at 90% loss and a 16-tick good
// run at 0%, the average loss is 0.9 * 2 / (16 + 2) = 10%, exactly the
// `burst_loss_pct` the profiles file names.
/// Drop probability per tick while the burst machine is in the Good state.
pub const BURST_GOOD_LOSS_PPM: u32 = 0;
/// Drop probability per tick while the burst machine is in the Bad state.
pub const BURST_BAD_LOSS_PPM: u32 = 900_000;
/// Per-tick probability of flipping Good -> Bad (expected good run: 16 ticks).
pub const BURST_P_GOOD_TO_BAD_PPM: u32 = 62_500;
/// Per-tick probability of flipping Bad -> Good (expected bad run: 2 ticks).
pub const BURST_P_BAD_TO_GOOD_PPM: u32 = 500_000;

// N07 asymmetric, send-direction leg: netem-apply.sh configures
// `N07_UP_HALF=150 N07_UP_JITTER=20 N07_UP_LOSS="loss 5%" N07_UP_RATE=8`
// for the A -> B namespace (RTT target 150ms + 50ms = 200ms). The
// simulator models the send direction, so its figures are the ones used.
/// N07 send-direction one-way delay, as configured by netem-apply.sh.
pub const ASYMMETRIC_DELAY_MS: u32 = 150;
/// N07 send-direction jitter, as configured by netem-apply.sh.
pub const ASYMMETRIC_JITTER_MS: u32 = 20;
/// N07 send-direction loss, as configured by netem-apply.sh.
pub const ASYMMETRIC_LOSS_PPM: u32 = 50_000;
/// N07 send-direction rate cap, as configured by netem-apply.sh.
pub const ASYMMETRIC_RATE_BPS: u64 = 8_000_000;

/// One leg of the N05 `transition` field, e.g. `50ms/0%/35Mbps`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransitionLeg {
    pub rtt_ms: u32,
    pub loss_pct: u32,
    pub rate_mbps: u32,
}

/// One impairment profile as the matrix runs it: the parameters every
/// path starts under, the optional N05 step replacement, and the note
/// recording where each number came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatrixProfile {
    /// The profile id from the profiles file, e.g. `N03`.
    pub id: String,
    /// The parameters in force from the start of the run.
    pub initial: ImpairmentParams,
    /// N05 only: the second leg, replacing the parameter set in full
    /// from [`PROFILE_STEP_AT_MS`] onward.
    pub step: Option<ImpairmentStep>,
    /// The declared realization: every number of this profile and the
    /// file or constant it came from. Written into bench.json.
    pub note: String,
}

impl MatrixProfile {
    /// The parameters in force at `now_ms`: the second leg once the N05
    /// step has fired, the initial set before it.
    pub fn params_at(&self, now_ms: u64) -> ImpairmentParams {
        match &self.step {
            Some(step) if step.at_ms <= now_ms => step.params,
            _ => self.initial,
        }
    }
}

/// One fixture scenario as the matrix runs it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatrixScenario {
    /// The loaded and validated fixture.
    pub scenario: Scenario,
    /// The file name the fixture was loaded from, e.g. `relay-10.json`.
    pub fixture: String,
}

/// One cell of the matrix: borrowed scenario and profile plus the mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatrixCell<'a> {
    pub scenario: &'a MatrixScenario,
    pub profile: &'a MatrixProfile,
    pub mode: SchedulingMode,
}

impl MatrixCell<'_> {
    /// The stable cell id, e.g. `M04-N03-striping`.
    pub fn id(&self) -> String {
        cell_id(
            &self.scenario.scenario.scenario_id,
            &self.profile.id,
            self.mode,
        )
    }
}

/// The stable cell id for a `(scenario, profile, mode)` triple.
pub fn cell_id(scenario_id: &str, profile_id: &str, mode: SchedulingMode) -> String {
    format!("{scenario_id}-{profile_id}-{}", mode.as_str())
}

/// The scheduler mode a wire name stands for; the inverse of
/// [`SchedulingMode::as_str`].
pub fn mode_from_str(name: &str) -> Option<SchedulingMode> {
    SCHEDULER_MODES
        .iter()
        .copied()
        .find(|mode| mode.as_str() == name)
}

/// Path of the checked-in profiles file:
/// `<workspace>/network-lab/scenarios/profiles.json`.
pub fn profiles_path() -> PathBuf {
    scenarios_dir().join("profiles.json")
}

/// Why the matrix could not be loaded or enumerated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MatrixError {
    /// The profiles file or a fixture could not be read.
    Io(String),
    /// The profiles file is not well-formed JSON.
    Json(JsonError),
    /// The profiles file's root is not an object.
    NotAnObject,
    /// `context` is missing a required key.
    MissingKey {
        context: &'static str,
        field: &'static str,
    },
    /// A profiles-file value has the wrong JSON type or shape.
    BadType {
        context: &'static str,
        field: String,
        expected: &'static str,
    },
    /// The profiles file carries a key the schema does not define.
    UnknownKey { context: &'static str, key: String },
    /// The N05 `transition` field is not two `rtt/loss/rate` legs.
    BadTransition(String),
    /// A mode name is not one of [`SCHEDULER_MODES`] wire names.
    UnknownMode(String),
    /// A `relay_scenarios` id names no fixture in the fixtures directory.
    MissingFixture { scenario_id: String },
    /// Two fixture files in the directory declare the same scenario id.
    DuplicateScenarioId(String),
    /// A fixture file failed to load or validate.
    Fixture(FixtureError),
}

impl fmt::Display for MatrixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatrixError::Io(msg) => write!(f, "cannot read matrix input: {msg}"),
            MatrixError::Json(e) => write!(f, "profiles file is not valid JSON: {e}"),
            MatrixError::NotAnObject => write!(f, "profiles file root must be a JSON object"),
            MatrixError::MissingKey { context, field } => {
                write!(f, "{context} is missing required key `{field}`")
            }
            MatrixError::BadType {
                context,
                field,
                expected,
            } => write!(f, "{context}.`{field}` must be {expected}"),
            MatrixError::UnknownKey { context, key } => {
                write!(f, "unknown key `{key}` in {context}")
            }
            MatrixError::BadTransition(text) => write!(
                f,
                "N05 transition {text:?} is not two legs of `<ms>ms/<pct>%/<mbps>Mbps` \
                 joined by ` -> `"
            ),
            MatrixError::UnknownMode(name) => write!(
                f,
                "unknown scheduler mode `{name}` (expected one of all, {})",
                SCHEDULER_MODES
                    .iter()
                    .map(|m| m.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            MatrixError::MissingFixture { scenario_id } => write!(
                f,
                "no fixture in the fixtures directory declares scenario {scenario_id}"
            ),
            MatrixError::DuplicateScenarioId(id) => {
                write!(f, "two fixture files declare scenario {id}")
            }
            MatrixError::Fixture(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for MatrixError {}

impl From<FixtureError> for MatrixError {
    fn from(e: FixtureError) -> MatrixError {
        MatrixError::Fixture(e)
    }
}

/// The loaded matrix: scenarios, profiles and the modes every cell runs
/// under. Enumeration order is fixed and documented on the module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Matrix {
    /// Fixtures in `relay_scenarios` file order.
    pub scenarios: Vec<MatrixScenario>,
    /// Profiles in profiles-file order.
    pub profiles: Vec<MatrixProfile>,
    /// The scheduler modes of the matrix, [`SCHEDULER_MODES`] order.
    pub modes: Vec<SchedulingMode>,
}

impl Matrix {
    /// The number of cells the matrix enumerates:
    /// `scenarios x profiles x modes`.
    pub fn cell_count(&self) -> usize {
        self.scenarios.len() * self.profiles.len() * self.modes.len()
    }

    /// Every cell, in the documented enumeration order.
    pub fn cells(&self) -> Vec<MatrixCell<'_>> {
        let mut out = Vec::with_capacity(self.cell_count());
        for scenario in &self.scenarios {
            for profile in &self.profiles {
                for mode in &self.modes {
                    out.push(MatrixCell {
                        scenario,
                        profile,
                        mode: *mode,
                    });
                }
            }
        }
        out
    }

    /// Restricts the matrix to `modes`, keeping the canonical
    /// [`SCHEDULER_MODES`] order whatever order they were requested in.
    /// The cell count scales with the surviving subset.
    pub fn with_modes(mut self, modes: &[SchedulingMode]) -> Matrix {
        self.modes = SCHEDULER_MODES
            .iter()
            .filter(|mode| modes.contains(mode))
            .copied()
            .collect();
        self
    }

    /// Loads the matrix from a fixtures directory and a profiles file.
    /// Every `relay_scenarios` id of the profiles file must have exactly
    /// one fixture in the directory; fixture files are recognized by a
    /// top-level `scenario_id` string (the profiles file itself, which
    /// lives in the same directory, carries none and is skipped).
    pub fn load(fixtures_dir: &Path, profiles_path: &Path) -> Result<Matrix, MatrixError> {
        let text = std::fs::read_to_string(profiles_path)
            .map_err(|e| MatrixError::Io(format!("{}: {e}", profiles_path.display())))?;
        let root = crate::json::parse(&text).map_err(MatrixError::Json)?;
        let (profiles, scenario_ids) = parse_profiles(&root)?;

        // Fixture candidates, deterministic: ascending file name.
        let mut names: Vec<String> = Vec::new();
        let entries = std::fs::read_dir(fixtures_dir)
            .map_err(|e| MatrixError::Io(format!("{}: {e}", fixtures_dir.display())))?;
        for entry in entries {
            let entry =
                entry.map_err(|e| MatrixError::Io(format!("{}: {e}", fixtures_dir.display())))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();

        // A file with a top-level `scenario_id` string is a fixture;
        // anything else in the directory (the profiles file itself, for
        // one) is not. A file that claims an id is validated in full.
        let mut fixtures: Vec<(String, Scenario, String)> = Vec::with_capacity(names.len());
        for name in &names {
            let path = fixtures_dir.join(name);
            let text = std::fs::read_to_string(&path)
                .map_err(|e| MatrixError::Io(format!("{}: {e}", path.display())))?;
            // Non-fixture JSON in the same directory (profiles, adaptive
            // campaign files with floats) is skipped. A file that names
            // `scenario_id` is a fixture and must parse under the strict
            // integer-only reader.
            if !text.contains("\"scenario_id\"") {
                continue;
            }
            let value = crate::json::parse(&text).map_err(MatrixError::Json)?;
            let declared = value
                .as_object()
                .and_then(|pairs| pairs.iter().find(|(key, _)| key == "scenario_id"))
                .and_then(|(_, value)| value.as_str());
            let Some(scenario_id) = declared else {
                continue; // not a fixture; e.g. profiles.json
            };
            if fixtures.iter().any(|(seen, _, _)| seen == scenario_id) {
                return Err(MatrixError::DuplicateScenarioId(scenario_id.to_string()));
            }
            let scenario = crate::fixtures::scenario_from_json(&value)?;
            fixtures.push((scenario_id.to_string(), scenario, name.clone()));
        }

        let mut scenarios = Vec::with_capacity(scenario_ids.len());
        for scenario_id in &scenario_ids {
            let found = fixtures
                .iter()
                .find(|(seen, _, _)| seen == scenario_id)
                .ok_or(MatrixError::MissingFixture {
                    scenario_id: scenario_id.clone(),
                })?;
            scenarios.push(MatrixScenario {
                scenario: found.1.clone(),
                fixture: found.2.clone(),
            });
        }

        Ok(Matrix {
            scenarios,
            profiles,
            modes: SCHEDULER_MODES.to_vec(),
        })
    }
}

/// Parses the profiles file: the N00-N07 profile realizations (file
/// order) and the M01-M10 scenario ids the fixtures directory must
/// supply (`relay_scenarios` file order).
fn parse_profiles(root: &Json) -> Result<(Vec<MatrixProfile>, Vec<String>), MatrixError> {
    let pairs = root.as_object().ok_or(MatrixError::NotAnObject)?;
    let mut profiles_json: Option<&Json> = None;
    let mut relay_scenarios_json: Option<&Json> = None;
    for (key, value) in pairs {
        match key.as_str() {
            "profiles" => profiles_json = Some(value),
            "relay_scenarios" => relay_scenarios_json = Some(value),
            other => {
                return Err(MatrixError::UnknownKey {
                    context: "profiles file",
                    key: other.to_string(),
                });
            }
        }
    }
    let profiles_value = profiles_json.ok_or(MatrixError::MissingKey {
        context: "profiles file",
        field: "profiles",
    })?;
    let scenarios_value = relay_scenarios_json.ok_or(MatrixError::MissingKey {
        context: "profiles file",
        field: "relay_scenarios",
    })?;

    let entries = profiles_value.as_array().ok_or(MatrixError::BadType {
        context: "profiles file",
        field: "profiles".to_string(),
        expected: "an array",
    })?;
    let mut parsed: Vec<ParsedProfile> = Vec::with_capacity(entries.len());
    for entry in entries {
        parsed.push(parse_profile(entry)?);
    }

    // N05's legs name no jitter; the jitter of each leg comes from the
    // concrete profile with the same (rtt, loss, rate) triple (N01 and
    // N04 in the checked-in file), so the file stays the one source.
    let mut profiles = Vec::with_capacity(parsed.len());
    for entry in &parsed {
        profiles.push(match entry {
            ParsedProfile::Step { id, legs, text } => {
                let jitter = [
                    jitter_of_matching_profile(&parsed, &legs[0]),
                    jitter_of_matching_profile(&parsed, &legs[1]),
                ];
                step_profile(id, &legs, &jitter, text)
            }
            other => other.clone().into_profile(),
        });
    }

    let scenario_entries = scenarios_value.as_array().ok_or(MatrixError::BadType {
        context: "profiles file",
        field: "relay_scenarios".to_string(),
        expected: "an array",
    })?;
    let mut scenario_ids = Vec::with_capacity(scenario_entries.len());
    for entry in scenario_entries {
        let pairs = entry.as_object().ok_or(MatrixError::BadType {
            context: "relay_scenarios",
            field: "entry".to_string(),
            expected: "an object",
        })?;
        let id = pairs
            .iter()
            .find(|(key, _)| key == "id")
            .ok_or(MatrixError::MissingKey {
                context: "relay_scenarios",
                field: "id",
            })?
            .1
            .as_str()
            .ok_or(MatrixError::BadType {
                context: "relay_scenarios",
                field: "id".to_string(),
                expected: "a string",
            })?;
        scenario_ids.push(id.to_string());
    }

    Ok((profiles, scenario_ids))
}

/// The parsed shape of one profile entry, before the N05 jitter
/// resolution pass.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ParsedProfile {
    /// N00-N04: the four concrete numbers.
    Basic {
        id: String,
        rtt_ms: u32,
        jitter_ms: u32,
        loss_pct: u32,
        rate_mbps: u32,
    },
    /// N06: concrete numbers plus the burst-loss percentage.
    Burst {
        id: String,
        rtt_ms: u32,
        jitter_ms: u32,
        burst_loss_pct: u32,
        rate_mbps: u32,
    },
    /// N05: the two transition legs, kept raw until the jitter
    /// resolution pass.
    Step {
        id: String,
        legs: [TransitionLeg; 2],
        text: String,
    },
    /// N07: symbolic in the file, realized by the declared constants.
    Asymmetric { id: String },
}

impl ParsedProfile {
    fn into_profile(self) -> MatrixProfile {
        match self {
            ParsedProfile::Basic {
                id,
                rtt_ms,
                jitter_ms,
                loss_pct,
                rate_mbps,
            } => {
                let initial = ImpairmentParams {
                    delay_ms: rtt_ms,
                    jitter_ms,
                    loss_ppm: u32::try_from(u32::from(loss_pct) * 10_000).unwrap_or(u32::MAX),
                    burst: None,
                    rate_cap_bps: u64::from(rate_mbps) * 1_000_000,
                };
                MatrixProfile {
                    note: format!(
                        "delay_ms={delay} jitter_ms={jitter} loss_ppm={loss} \
                         rate_cap_bps={rate} (profiles.json {id})",
                        delay = initial.delay_ms,
                        jitter = initial.jitter_ms,
                        loss = initial.loss_ppm,
                        rate = initial.rate_cap_bps,
                    ),
                    id,
                    initial,
                    step: None,
                }
            }
            ParsedProfile::Burst {
                id,
                rtt_ms,
                jitter_ms,
                burst_loss_pct: _,
                rate_mbps,
            } => {
                let burst = GilbertElliotConfig {
                    good_loss_ppm: BURST_GOOD_LOSS_PPM,
                    bad_loss_ppm: BURST_BAD_LOSS_PPM,
                    p_good_to_bad_ppm: BURST_P_GOOD_TO_BAD_PPM,
                    p_bad_to_good_ppm: BURST_P_BAD_TO_GOOD_PPM,
                };
                let initial = ImpairmentParams {
                    delay_ms: rtt_ms,
                    jitter_ms,
                    loss_ppm: 0,
                    burst: Some(burst),
                    rate_cap_bps: u64::from(rate_mbps) * 1_000_000,
                };
                MatrixProfile {
                    note: format!(
                        "delay_ms={delay} jitter_ms={jitter} loss_ppm=0 \
                         rate_cap_bps={rate}; Gilbert-Elliot burst \
                         good_loss_ppm={good} bad_loss_ppm={bad} \
                         p_good_to_bad_ppm={g2b} p_bad_to_good_ppm={b2g} \
                         (netem-apply.sh gemodel rescaled per tick; average \
                         loss 10% from profiles.json burst_loss_pct)",
                        delay = initial.delay_ms,
                        jitter = initial.jitter_ms,
                        rate = initial.rate_cap_bps,
                        good = BURST_GOOD_LOSS_PPM,
                        bad = BURST_BAD_LOSS_PPM,
                        g2b = BURST_P_GOOD_TO_BAD_PPM,
                        b2g = BURST_P_BAD_TO_GOOD_PPM,
                    ),
                    id,
                    initial,
                    step: None,
                }
            }
            ParsedProfile::Asymmetric { id } => {
                let initial = ImpairmentParams {
                    delay_ms: ASYMMETRIC_DELAY_MS,
                    jitter_ms: ASYMMETRIC_JITTER_MS,
                    loss_ppm: ASYMMETRIC_LOSS_PPM,
                    burst: None,
                    rate_cap_bps: ASYMMETRIC_RATE_BPS,
                };
                MatrixProfile {
                    note: format!(
                        "delay_ms={delay} jitter_ms={jitter} loss_ppm={loss} \
                         rate_cap_bps={rate} (netem-apply.sh N07 send-direction \
                         leg, RTT target 200ms; profiles.json {id})",
                        delay = ASYMMETRIC_DELAY_MS,
                        jitter = ASYMMETRIC_JITTER_MS,
                        loss = ASYMMETRIC_LOSS_PPM,
                        rate = ASYMMETRIC_RATE_BPS,
                        id = id,
                    ),
                    id,
                    initial,
                    step: None,
                }
            }
            // Unreachable in `into_profile` callers: Step entries are
            // handled by the jitter resolution pass first.
            ParsedProfile::Step { .. } => unreachable!("step profiles are built by step_profile"),
        }
    }
}

/// Builds the N05 profile: leg one until [`PROFILE_STEP_AT_MS`], leg two
/// from there on, with the legs' jitters resolved by the caller.
fn step_profile(
    id: &str,
    legs: &[TransitionLeg; 2],
    jitter: &[u32; 2],
    text: &str,
) -> MatrixProfile {
    let leg_params = |leg: &TransitionLeg, jitter_ms: u32| ImpairmentParams {
        delay_ms: leg.rtt_ms,
        jitter_ms,
        loss_ppm: leg.loss_pct.saturating_mul(10_000),
        burst: None,
        rate_cap_bps: u64::from(leg.rate_mbps) * 1_000_000,
    };
    let initial = leg_params(&legs[0], jitter[0]);
    let step = ImpairmentStep {
        at_ms: PROFILE_STEP_AT_MS,
        params: leg_params(&legs[1], jitter[1]),
    };
    MatrixProfile {
        id: id.to_string(),
        note: format!(
            "step change from {a_rtt}ms/{a_loss}%/{a_rate}Mbps (jitter_ms={a_jitter}) \
             to {b_rtt}ms/{b_loss}%/{b_rate}Mbps (jitter_ms={b_jitter}) \
             at {at}ms (profiles.json {id} transition \"{text}\")",
            a_rtt = legs[0].rtt_ms,
            a_loss = legs[0].loss_pct,
            a_rate = legs[0].rate_mbps,
            a_jitter = jitter[0],
            b_rtt = legs[1].rtt_ms,
            b_loss = legs[1].loss_pct,
            b_rate = legs[1].rate_mbps,
            b_jitter = jitter[1],
            at = PROFILE_STEP_AT_MS,
            id = id,
            text = text,
        ),
        initial,
        step: Some(step),
    }
}

/// The jitter of the concrete (`Basic`) profile with the same RTT as
/// `leg`, or zero when the file names no such row: a leg that matches
/// nothing carries no jitter rather than a borrowed one. The concrete
/// rows have distinct RTTs (20/50/100/200/400 ms), so the match is
/// unique — netem's N05 phases use the N01 and N04 rows wholesale, and
/// their RTTs are the ones the transition legs carry.
fn jitter_of_matching_profile(parsed: &[ParsedProfile], leg: &TransitionLeg) -> u32 {
    for entry in parsed {
        if let ParsedProfile::Basic {
            rtt_ms, jitter_ms, ..
        } = entry
        {
            if *rtt_ms == leg.rtt_ms {
                return *jitter_ms;
            }
        }
    }
    0
}

/// Parses one `profiles` entry. The variant is the set of keys it
/// carries; unknown keys and unknown combinations are rejected.
fn parse_profile(entry: &Json) -> Result<ParsedProfile, MatrixError> {
    let pairs = entry.as_object().ok_or(MatrixError::BadType {
        context: "profiles",
        field: "entry".to_string(),
        expected: "an object",
    })?;
    let mut id: Option<String> = None;
    let mut rtt_ms: Option<u32> = None;
    let mut jitter_ms: Option<u32> = None;
    let mut loss_pct: Option<u32> = None;
    let mut rate_mbps: Option<u32> = None;
    let mut burst_loss_pct: Option<u32> = None;
    let mut transition: Option<String> = None;
    let mut asymmetric: Option<bool> = None;
    for (key, value) in pairs {
        match key.as_str() {
            "id" => {
                id = Some(
                    value
                        .as_str()
                        .ok_or(MatrixError::BadType {
                            context: "profiles",
                            field: "id".to_string(),
                            expected: "a string",
                        })?
                        .to_string(),
                );
            }
            "rtt_ms" => rtt_ms = Some(uint_of(value, "profiles", key)?),
            "jitter_ms" => jitter_ms = Some(uint_of(value, "profiles", key)?),
            "loss_pct" => loss_pct = Some(uint_of(value, "profiles", key)?),
            "rate_mbps" => rate_mbps = Some(uint_of(value, "profiles", key)?),
            "burst_loss_pct" => burst_loss_pct = Some(uint_of(value, "profiles", key)?),
            "transition" => {
                transition = Some(
                    value
                        .as_str()
                        .ok_or(MatrixError::BadType {
                            context: "profiles",
                            field: "transition".to_string(),
                            expected: "a string",
                        })?
                        .to_string(),
                );
            }
            "asymmetric" => {
                asymmetric = Some(value.as_bool().ok_or(MatrixError::BadType {
                    context: "profiles",
                    field: "asymmetric".to_string(),
                    expected: "a boolean",
                })?);
            }
            other => {
                return Err(MatrixError::UnknownKey {
                    context: "profiles",
                    key: other.to_string(),
                });
            }
        }
    }

    let id = id.ok_or(MatrixError::MissingKey {
        context: "profiles",
        field: "id",
    })?;
    let numeric = || -> Result<(u32, u32, u32), MatrixError> {
        let rtt = rtt_ms.ok_or(MatrixError::MissingKey {
            context: "profiles",
            field: "rtt_ms",
        })?;
        let jitter = jitter_ms.ok_or(MatrixError::MissingKey {
            context: "profiles",
            field: "jitter_ms",
        })?;
        let rate = rate_mbps.ok_or(MatrixError::MissingKey {
            context: "profiles",
            field: "rate_mbps",
        })?;
        Ok((rtt, jitter, rate))
    };

    if let Some(text) = transition {
        // The step-change row carries only the transition text.
        let legs = parse_transition(&text)?;
        return Ok(ParsedProfile::Step { id, legs, text });
    }
    if let Some(burst) = burst_loss_pct {
        let (rtt, jitter, rate) = numeric()?;
        return Ok(ParsedProfile::Burst {
            id,
            rtt_ms: rtt,
            jitter_ms: jitter,
            burst_loss_pct: burst,
            rate_mbps: rate,
        });
    }
    if let Some(flag) = asymmetric {
        if !flag {
            return Err(MatrixError::BadType {
                context: "profiles",
                field: "asymmetric".to_string(),
                expected: "true (the asymmetric row is symbolic)",
            });
        }
        return Ok(ParsedProfile::Asymmetric { id });
    }
    let (rtt, jitter, rate) = numeric()?;
    let loss = loss_pct.ok_or(MatrixError::MissingKey {
        context: "profiles",
        field: "loss_pct",
    })?;
    Ok(ParsedProfile::Basic {
        id,
        rtt_ms: rtt,
        jitter_ms: jitter,
        loss_pct: loss,
        rate_mbps: rate,
    })
}

/// Parses the N05 `transition` text: two `<ms>ms/<pct>%/<mbps>Mbps`
/// legs joined by ` -> `.
fn parse_transition(text: &str) -> Result<[TransitionLeg; 2], MatrixError> {
    let bad = || MatrixError::BadTransition(text.to_string());
    let mut legs: Vec<TransitionLeg> = Vec::new();
    for half in text.split(" -> ") {
        let parts: Vec<&str> = half.split('/').collect();
        if parts.len() != 3 {
            return Err(bad());
        }
        let rtt_ms = strip_suffix_u32(parts[0], "ms").ok_or_else(bad)?;
        let loss_pct = strip_suffix_u32(parts[1], "%").ok_or_else(bad)?;
        let rate_mbps = strip_suffix_u32(parts[2], "Mbps").ok_or_else(bad)?;
        legs.push(TransitionLeg {
            rtt_ms,
            loss_pct,
            rate_mbps,
        });
    }
    let legs = <[TransitionLeg; 2]>::try_from(legs).map_err(|_| bad())?;
    Ok(legs)
}

/// `<number><suffix>` as a `u32`, with no other characters allowed.
fn strip_suffix_u32(text: &str, suffix: &str) -> Option<u32> {
    let digits = text.strip_suffix(suffix)?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn uint_of(value: &Json, context: &'static str, field: &str) -> Result<u32, MatrixError> {
    value.as_u32().ok_or(MatrixError::BadType {
        context,
        field: field.to_string(),
        expected: "an unsigned integer",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::scenario_fixture_path;

    fn load_checked_in() -> Matrix {
        Matrix::load(&scenarios_dir(), &profiles_path())
            .unwrap_or_else(|e| panic!("checked-in matrix should load: {e}"))
    }

    #[test]
    fn matrix_cell_count_is_exactly_240_and_ids_are_unique() {
        let matrix = load_checked_in();
        assert_eq!(matrix.scenarios.len(), 10, "M01-M10 fixtures");
        assert_eq!(matrix.profiles.len(), 8, "N00-N07 profiles");
        assert_eq!(matrix.modes.len(), 3, "scheduler modes");
        let cells = matrix.cells();
        assert_eq!(matrix.cell_count(), 240);
        assert_eq!(cells.len(), 240, "cells() enumerates every cell once");
        let mut ids: Vec<String> = cells.iter().map(|cell| cell.id()).collect();
        assert_eq!(ids.len(), 240);
        ids.sort();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "cell ids must be unique");
        // The documented id shape, spot-checked.
        assert!(ids.contains(&"M04-N03-striping".to_string()));
        assert!(ids.contains(&"M01-N00-active_standby".to_string()));
        assert!(ids.contains(&"M10-N07-selective_replication".to_string()));
    }

    #[test]
    fn enumeration_order_is_scenarios_times_profiles_times_modes() {
        let matrix = load_checked_in();
        let cells = matrix.cells();
        assert_eq!(cells[0].id(), "M01-N00-active_standby");
        assert_eq!(cells[1].id(), "M01-N00-striping");
        assert_eq!(cells[2].id(), "M01-N00-selective_replication");
        assert_eq!(cells[3].id(), "M01-N01-active_standby");
        assert_eq!(cells[23].id(), "M01-N07-selective_replication");
        assert_eq!(cells[24].id(), "M02-N00-active_standby");
        assert_eq!(cells[27].id(), "M02-N01-active_standby");
        assert_eq!(cells[239].id(), "M10-N07-selective_replication");
    }

    #[test]
    fn scenarios_come_from_the_named_fixture_files() {
        let matrix = load_checked_in();
        let expected: [(&str, &str); 10] = [
            ("M01", "relay-1.json"),
            ("M02", "relay-2.json"),
            ("M03", "relay-4.json"),
            ("M04", "relay-10.json"),
            ("M05", "m05.json"),
            ("M06", "m06.json"),
            ("M07", "m07.json"),
            ("M08", "m08.json"),
            ("M09", "m09.json"),
            ("M10", "m10.json"),
        ];
        for (index, (scenario_id, fixture)) in expected.iter().enumerate() {
            let loaded = &matrix.scenarios[index];
            assert_eq!(loaded.scenario.scenario_id, *scenario_id, "{fixture}");
            assert_eq!(loaded.fixture, *fixture);
            let path =
                scenario_fixture_path(fixture.strip_suffix(".json").expect("fixture file name"));
            assert!(path.is_file(), "{fixture} should exist");
        }
    }

    #[test]
    fn concrete_profiles_match_the_file_numbers() {
        let matrix = load_checked_in();
        let rows: Vec<(u32, u32, u32, u64)> = matrix
            .profiles
            .iter()
            .take(5)
            .map(|p| {
                (
                    p.initial.delay_ms,
                    p.initial.jitter_ms,
                    p.initial.loss_ppm,
                    p.initial.rate_cap_bps,
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (20, 0, 0, 100_000_000),
                (50, 10, 10_000, 35_000_000),
                (100, 20, 50_000, 35_000_000),
                (200, 50, 150_000, 8_000_000),
                (400, 100, 200_000, 8_000_000),
            ],
            "N00-N04 must carry the profiles.json numbers"
        );
        for profile in matrix.profiles.iter().take(5) {
            assert!(profile.step.is_none(), "{} has no step", profile.id);
            assert!(
                profile.initial.burst.is_none(),
                "{} has no burst",
                profile.id
            );
        }
    }

    #[test]
    fn n05_step_change_carries_both_legs_at_mid_run() {
        let matrix = load_checked_in();
        let n05 = &matrix.profiles[5];
        assert_eq!(n05.id, "N05");
        let step = n05.step.as_ref().expect("N05 carries the second leg");
        assert_eq!(step.at_ms, PROFILE_STEP_AT_MS);
        assert_eq!(PROFILE_STEP_AT_MS, 10_000, "mid-run step");
        assert_eq!(
            (
                n05.initial.delay_ms,
                n05.initial.jitter_ms,
                n05.initial.loss_ppm
            ),
            (50, 10, 0),
            "leg one is the N01 leg, jitter borrowed from N01"
        );
        assert_eq!(
            (
                step.params.delay_ms,
                step.params.jitter_ms,
                step.params.loss_ppm
            ),
            (400, 100, 200_000),
            "leg two is the N04 leg, jitter borrowed from N04"
        );
        assert_eq!(n05.params_at(0), n05.initial);
        assert_eq!(n05.params_at(9_999), n05.initial);
        assert_eq!(n05.params_at(10_000), step.params);
        assert!(n05.note.contains("at 10000ms"), "{:?}", n05.note);
    }

    #[test]
    fn n06_burst_profile_preserves_the_ten_percent_average() {
        let matrix = load_checked_in();
        let n06 = &matrix.profiles[6];
        assert_eq!(n06.id, "N06");
        assert_eq!(n06.initial.delay_ms, 200);
        assert_eq!(n06.initial.jitter_ms, 50);
        assert_eq!(n06.initial.rate_cap_bps, 8_000_000);
        let burst = n06.initial.burst.expect("N06 carries the burst machine");
        assert_eq!(burst.good_loss_ppm, BURST_GOOD_LOSS_PPM);
        assert_eq!(burst.bad_loss_ppm, BURST_BAD_LOSS_PPM);
        assert_eq!(burst.p_good_to_bad_ppm, BURST_P_GOOD_TO_BAD_PPM);
        assert_eq!(burst.p_bad_to_good_ppm, BURST_P_BAD_TO_GOOD_PPM);
        // Average loss = bad * E[bad run] / (E[good run] + E[bad run]).
        let good_run = 1_000_000f64 / f64::from(burst.p_good_to_bad_ppm);
        let bad_run = 1_000_000f64 / f64::from(burst.p_bad_to_good_ppm);
        let average = f64::from(burst.bad_loss_ppm) / 1_000_000.0 * bad_run / (good_run + bad_run);
        assert!((average - 0.10).abs() < 1e-9, "average loss {average}");
    }

    #[test]
    fn n07_asymmetric_uses_the_netem_send_direction_leg() {
        let matrix = load_checked_in();
        let n07 = &matrix.profiles[7];
        assert_eq!(n07.id, "N07");
        assert_eq!(n07.initial.delay_ms, ASYMMETRIC_DELAY_MS);
        assert_eq!(n07.initial.jitter_ms, ASYMMETRIC_JITTER_MS);
        assert_eq!(n07.initial.loss_ppm, ASYMMETRIC_LOSS_PPM);
        assert_eq!(n07.initial.rate_cap_bps, ASYMMETRIC_RATE_BPS);
        assert!(n07.step.is_none());
        assert!(n07.note.contains("N07 send-direction"), "{:?}", n07.note);
    }

    #[test]
    fn profile_ids_are_in_file_order() {
        let matrix = load_checked_in();
        let ids: Vec<&str> = matrix.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            ["N00", "N01", "N02", "N03", "N04", "N05", "N06", "N07"]
        );
    }

    #[test]
    fn transition_text_parses_into_two_legs() {
        let legs = parse_transition("50ms/0%/35Mbps -> 400ms/20%/8Mbps").unwrap();
        assert_eq!(
            legs,
            [
                TransitionLeg {
                    rtt_ms: 50,
                    loss_pct: 0,
                    rate_mbps: 35
                },
                TransitionLeg {
                    rtt_ms: 400,
                    loss_pct: 20,
                    rate_mbps: 8
                },
            ]
        );
        for text in [
            "50ms/0%/35Mbps",
            "50ms/0% -> 400ms/20%/8Mbps",
            "50ms/0%/35Mbps -> 400ms/20%/8Mbps -> 1ms/0%/1Mbps",
            "50ms/0%/35Mbps -> 400ms/20%",
            "a/b/c -> d/e/f",
            "",
        ] {
            assert!(parse_transition(text).is_err(), "{text:?} must not parse");
        }
        assert!(parse_transition("5ms/0%/1Mbps -> 6ms/1%/2Mbps").is_ok());
    }

    #[test]
    fn mode_names_round_trip() {
        for mode in SCHEDULER_MODES {
            assert_eq!(mode_from_str(mode.as_str()), Some(mode));
        }
        assert_eq!(mode_from_str("all"), None);
        assert_eq!(mode_from_str("hybrid"), None);
    }

    #[test]
    fn cell_id_is_the_three_names_joined() {
        assert_eq!(
            cell_id("M04", "N03", SchedulingMode::Striping),
            "M04-N03-striping"
        );
    }

    #[test]
    fn a_mode_subset_scales_the_matrix_and_keeps_the_canonical_order() {
        let matrix = load_checked_in();
        // Request order does not matter: the canonical order survives.
        let subset = matrix
            .clone()
            .with_modes(&[SchedulingMode::Striping, SchedulingMode::ActiveStandby]);
        assert_eq!(subset.cell_count(), 160);
        assert_eq!(
            subset.modes,
            vec![SchedulingMode::ActiveStandby, SchedulingMode::Striping]
        );
        assert_eq!(subset.cells()[1].id(), "M01-N00-striping");
        assert_eq!(subset.cells()[160 - 1].id(), "M10-N07-striping");
        // A subset that names every mode is the full matrix.
        let all = matrix.clone().with_modes(&[
            SchedulingMode::SelectiveReplication,
            SchedulingMode::Striping,
            SchedulingMode::ActiveStandby,
        ]);
        assert_eq!(all.cell_count(), matrix.cell_count());
        assert_eq!(all.cells(), matrix.cells());
    }

    #[test]
    fn a_missing_fixture_is_reported_by_scenario_id() {
        let dir = crate::tests::temp_dir("matrix-missing");
        std::fs::write(
            dir.join("profiles.json"),
            r#"{"profiles":[{"id":"N00","rtt_ms":20,"jitter_ms":0,"loss_pct":0,"rate_mbps":100}],
               "relay_scenarios":[{"id":"M01","direct":"healthy","relays":1}]}"#,
        )
        .unwrap();
        let err = Matrix::load(&dir, &dir.join("profiles.json")).unwrap_err();
        assert_eq!(
            err,
            MatrixError::MissingFixture {
                scenario_id: "M01".to_string()
            }
        );
        assert!(err.to_string().contains("no fixture"));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn duplicate_scenario_ids_are_rejected() {
        let dir = crate::tests::temp_dir("matrix-dup");
        let fixture = r#"{"schema_version":1,"scenario_id":"M01","relays":[]}"#;
        std::fs::write(dir.join("relay-1.json"), fixture).unwrap();
        std::fs::write(dir.join("copy.json"), fixture).unwrap();
        std::fs::write(
            dir.join("profiles.json"),
            r#"{"profiles":[{"id":"N00","rtt_ms":20,"jitter_ms":0,"loss_pct":0,"rate_mbps":100}],
               "relay_scenarios":[{"id":"M01","relays":1}]}"#,
        )
        .unwrap();
        let err = Matrix::load(&dir, &dir.join("profiles.json")).unwrap_err();
        assert_eq!(err, MatrixError::DuplicateScenarioId("M01".to_string()));
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn the_profiles_file_itself_is_not_taken_for_a_fixture() {
        let matrix = load_checked_in();
        for scenario in &matrix.scenarios {
            assert_ne!(scenario.fixture, "profiles.json");
        }
    }

    #[test]
    fn non_fixture_json_with_floats_does_not_break_matrix_load() {
        let matrix = load_checked_in();
        assert_eq!(matrix.scenarios.len(), 10);
        let dir = crate::tests::temp_dir("matrix-non-fixture");
        std::fs::write(
            dir.join("profiles.json"),
            r#"{"profiles":[{"id":"N00","rtt_ms":20,"jitter_ms":0,"loss_pct":0,"rate_mbps":100}],
               "relay_scenarios":[{"id":"M01","relays":1}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("relay-1.json"),
            r#"{"schema_version":1,"scenario_id":"M01","relays":[{"id":1}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("adaptive-campaign.json"),
            r#"{"burst":0.05,"scenarios":[{"id":"WIFI-HOME"}]}"#,
        )
        .unwrap();
        let loaded = Matrix::load(&dir, &dir.join("profiles.json")).unwrap();
        assert_eq!(loaded.scenarios.len(), 1);
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn bad_profiles_documents_are_rejected() {
        let build = |entry: &str| format!(r#"{{"profiles":[{entry}],"relay_scenarios":[]}}"#);
        for (text, expected) in [
            (
                build(r#"{"id":"N00","rtt_ms":20,"jitter_ms":0,"loss_pct":0}"#),
                "rate_mbps",
            ),
            (
                build(
                    r#"{"id":"N00","rtt_ms":20,"jitter_ms":0,"loss_pct":0,"rate_mbps":100,"bogus":1}"#,
                ),
                "unknown key",
            ),
            (
                build(r#"{"rtt_ms":20,"jitter_ms":0,"loss_pct":0,"rate_mbps":100}"#),
                "id",
            ),
            (build(r#"{"id":"N07","asymmetric":false}"#), "asymmetric"),
        ] {
            let value = crate::json::parse(&text).unwrap();
            let err = parse_profiles(&value).unwrap_err();
            assert!(
                err.to_string().contains(expected),
                "{text} -> {err} (wanted {expected})"
            );
        }
    }

    #[test]
    fn n05_jitter_falls_back_to_zero_without_a_matching_row() {
        let text = r#"{
            "profiles": [
                {"id": "N05", "transition": "50ms/0%/35Mbps -> 400ms/20%/8Mbps"}
            ],
            "relay_scenarios": []
        }"#;
        let value = crate::json::parse(text).unwrap();
        let (profiles, scenario_ids) = parse_profiles(&value).unwrap();
        assert!(scenario_ids.is_empty());
        let n05 = &profiles[0];
        assert_eq!(n05.initial.jitter_ms, 0, "no matching row, no jitter");
        assert_eq!(n05.step.as_ref().unwrap().params.jitter_ms, 0);
    }
}
