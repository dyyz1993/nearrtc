//! Run manifest: the build and configuration facts recorded once per run.
//!
//! Written as the first artifact of a lab run (`manifest.json`) so that
//! results can be traced back to an exact commit, compiler and target.
//! Facts that cannot be determined are recorded as `null` rather than
//! guessed: a missing value must never silently stand in for a real one.

use core::fmt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::Json;

/// The manifest schema this crate writes.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Build and run facts for one lab run.
///
/// Unknown build facts ([`RunManifest::commit_sha`],
/// [`RunManifest::rustc_version`], [`RunManifest::target_triple`]) are
/// `None`, which serializes as JSON `null`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunManifest {
    /// Manifest schema version, currently [`MANIFEST_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Caller-chosen run identifier, `None` until assigned.
    pub run_id: Option<String>,
    /// Commit the run was built from, `None` when unknown.
    pub commit_sha: Option<String>,
    /// Compiler version string, `None` when unknown.
    pub rustc_version: Option<String>,
    /// Compilation target triple, `None` when unknown.
    pub target_triple: Option<String>,
    /// Scenario identifier, e.g. `M03`.
    pub scenario_id: String,
    /// Path of the topology fixture the run was driven by.
    pub topology_file: String,
    /// Deterministic run seed, `None` when the scenario has no seed.
    pub seed: Option<u64>,
    /// Run start time in UTC (RFC 3339), `None` until stamped.
    pub started_at_utc: Option<String>,
    /// Free-form notes, `None` when there are none.
    pub notes: Option<String>,
}

impl RunManifest {
    /// A manifest for `scenario_id` run from `topology_file`. Every build
    /// fact starts unknown; fill them with
    /// [`RunManifest::capture_build_facts`] or by assigning the fields.
    pub fn new(scenario_id: impl Into<String>, topology_file: impl Into<String>) -> RunManifest {
        RunManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            run_id: None,
            commit_sha: None,
            rustc_version: None,
            target_triple: None,
            scenario_id: scenario_id.into(),
            topology_file: topology_file.into(),
            seed: None,
            started_at_utc: None,
            notes: None,
        }
    }

    /// Fills `commit_sha`, `rustc_version` and `target_triple` from the
    /// environment and the toolchain. Facts that cannot be determined
    /// stay `None`; this never panics and never fails.
    pub fn capture_build_facts(mut self) -> RunManifest {
        self.commit_sha = commit_sha();
        self.rustc_version = rustc_version();
        self.target_triple = target_triple();
        self
    }

    /// Stamps `started_at_utc` from the wall clock, or leaves it `None`
    /// when no UTC clock is available.
    pub fn stamp_started_now(mut self) -> RunManifest {
        self.started_at_utc = now_utc_rfc3339();
        self
    }

    /// Manifest as a [`Json`] object with the documented key order:
    /// `schema_version, run_id, commit_sha, rustc_version, target_triple,
    /// scenario_id, topology_file, seed, started_at_utc, notes`.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            ("schema_version", Json::U32(self.schema_version)),
            ("run_id", opt_str(&self.run_id)),
            ("commit_sha", opt_str(&self.commit_sha)),
            ("rustc_version", opt_str(&self.rustc_version)),
            ("target_triple", opt_str(&self.target_triple)),
            ("scenario_id", Json::Str(self.scenario_id.clone())),
            ("topology_file", Json::Str(self.topology_file.clone())),
            ("seed", opt_u64(self.seed)),
            ("started_at_utc", opt_str(&self.started_at_utc)),
            ("notes", opt_str(&self.notes)),
        ])
    }

    /// Compact JSON form of [`RunManifest::to_json`], one line.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }
}

impl fmt::Display for RunManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

fn opt_str(value: &Option<String>) -> Json {
    match value {
        Some(v) => Json::Str(v.clone()),
        None => Json::Null,
    }
}

fn opt_u64(value: Option<u64>) -> Json {
    match value {
        Some(v) => Json::number(v),
        None => Json::Null,
    }
}

/// Commit the current build corresponds to: `GIT_COMMIT` when it holds a
/// plausible commit hash, otherwise `git rev-parse HEAD`, otherwise
/// `None`.
pub fn commit_sha() -> Option<String> {
    if let Some(from_env) = std::env::var("GIT_COMMIT").ok().and_then(sanitize_commit) {
        return Some(from_env);
    }
    run("git", &["rev-parse", "HEAD"]).and_then(sanitize_commit)
}

/// Compiler version: `RUSTC_VERSION` when set, otherwise the first line
/// of `rustc --version --verbose`, otherwise `None`.
pub fn rustc_version() -> Option<String> {
    if let Some(from_env) = non_empty("RUSTC_VERSION") {
        return Some(from_env);
    }
    rustc_verbose().map(|(version, _)| version)
}

/// Compilation target triple: `TARGET` when set, otherwise the `host:`
/// line reported by `rustc --version --verbose`, otherwise `None`.
pub fn target_triple() -> Option<String> {
    if let Some(from_env) = non_empty("TARGET") {
        return Some(from_env);
    }
    rustc_verbose().and_then(|(_, host)| host)
}

/// Current wall-clock time as an RFC 3339 UTC timestamp with
/// millisecond precision, e.g. `2026-01-01T00:00:00.000Z`. `None` when
/// the clock is set before the Unix epoch.
pub fn now_utc_rfc3339() -> Option<String> {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(format_rfc3339_utc(
        since_epoch.as_secs(),
        since_epoch.subsec_millis(),
    ))
}

/// Formats Unix seconds plus milliseconds as an RFC 3339 UTC timestamp.
pub fn format_rfc3339_utc(unix_secs: u64, millis: u32) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60,
        secs_of_day % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = (z - era * 146_097) as u64; // 0..=146096
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365; // 0..=399
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year + i64::from(month <= 2), month, day)
}

/// Runs `binary` with `args` and returns trimmed stdout when the command
/// exits successfully with non-empty output. All failures map to `None`.
fn run(binary: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(binary).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn non_empty(var: &str) -> Option<String> {
    match std::env::var(var) {
        Ok(v) => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Err(_) => None,
    }
}

/// Accepts a plausible commit hash: 7..=64 hex characters.
fn sanitize_commit(value: String) -> Option<String> {
    let trimmed = value.trim();
    let plausible =
        (7..=64).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
    if plausible {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// `(rustc version line, host triple)` from `rustc --version --verbose`.
/// Uses the compiler named by `RUSTC` when set. `None` when the compiler
/// cannot be run or its output names no version.
fn rustc_verbose() -> Option<(String, Option<String>)> {
    let exe = non_empty("RUSTC").unwrap_or_else(|| "rustc".to_string());
    let output = run(&exe, &["--version", "--verbose"])?;
    parse_rustc_verbose_output(&output)
}

/// Parses `rustc --version --verbose` text into
/// `(version line, host triple)`.
fn parse_rustc_verbose_output(output: &str) -> Option<(String, Option<String>)> {
    let mut version: Option<String> = None;
    let mut host: Option<String> = None;
    for line in output.lines() {
        if version.is_none() && line.starts_with("rustc") {
            version = Some(line.trim().to_string());
        } else if host.is_none() {
            if let Some(rest) = line.strip_prefix("host:") {
                host = rest.trim().split_whitespace().next().map(String::from);
            }
        }
    }
    version.map(|v| (v, host))
}

/// Convenience: manifest for a scenario run from a fixture path.
pub fn for_scenario(scenario_id: &str, topology_file: &Path) -> RunManifest {
    RunManifest::new(scenario_id, topology_file.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RunManifest {
        RunManifest {
            run_id: Some("run-0001".to_string()),
            commit_sha: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            rustc_version: Some("rustc 1.83.0 (90b35a623 2024-11-26)".to_string()),
            target_triple: Some("x86_64-unknown-linux-gnu".to_string()),
            seed: Some(42),
            started_at_utc: Some("2026-01-01T00:00:00.000Z".to_string()),
            notes: Some("smoke run".to_string()),
            ..RunManifest::new("M01", "network-lab/scenarios/relay-1.json")
        }
    }

    #[test]
    fn new_manifest_has_schema_version_and_unknown_facts() {
        let m = RunManifest::new("M04", "relay-10.json");
        assert_eq!(m.schema_version, MANIFEST_SCHEMA_VERSION);
        assert_eq!(MANIFEST_SCHEMA_VERSION, 1);
        assert_eq!(m.scenario_id, "M04");
        assert_eq!(m.topology_file, "relay-10.json");
        assert_eq!(m.commit_sha, None);
        assert_eq!(m.rustc_version, None);
        assert_eq!(m.target_triple, None);
        assert_eq!(m.run_id, None);
        assert_eq!(m.seed, None);
        assert_eq!(m.started_at_utc, None);
        assert_eq!(m.notes, None);
    }

    #[test]
    fn json_uses_the_documented_key_order() {
        let json = sample().to_json_string();
        let keys = [
            "schema_version",
            "run_id",
            "commit_sha",
            "rustc_version",
            "target_triple",
            "scenario_id",
            "topology_file",
            "seed",
            "started_at_utc",
            "notes",
        ];
        let mut last = None;
        for key in keys {
            let needle = format!("\"{key}\":");
            let at = json
                .find(&needle)
                .unwrap_or_else(|| panic!("key {key} missing from {json:?}"));
            assert!(
                last.is_none_or(|prev| prev < at),
                "key {key} out of order in {json:?}"
            );
            last = Some(at);
        }
    }

    #[test]
    fn json_round_trips_through_the_local_writer() {
        let json = sample().to_json();
        let expected = concat!(
            r#"{"schema_version":1,"run_id":"run-0001","#,
            r#""commit_sha":"0123456789abcdef0123456789abcdef01234567","#,
            r#""rustc_version":"rustc 1.83.0 (90b35a623 2024-11-26)",""#,
            r#"target_triple":"x86_64-unknown-linux-gnu","#,
            r#""scenario_id":"M01","topology_file":"network-lab/scenarios/relay-1.json","#,
            r#""seed":42,"started_at_utc":"2026-01-01T00:00:00.000Z","notes":"smoke run"}"#
        );
        assert_eq!(json.to_json_string(), expected);
        assert_eq!(crate::json::parse(&json.to_json_string()).unwrap(), json);
    }

    #[test]
    fn unknown_facts_serialize_as_null() {
        let m = RunManifest::new("M02", "relay-2.json");
        assert_eq!(
            m.to_json_string(),
            concat!(
                r#"{"schema_version":1,"run_id":null,"commit_sha":null,"#,
                r#""rustc_version":null,"target_triple":null,"scenario_id":"M02","#,
                r#""topology_file":"relay-2.json","seed":null,"started_at_utc":null,"notes":null}"#
            )
        );
    }

    #[test]
    fn serialization_is_deterministic() {
        assert_eq!(sample().to_json_string(), sample().to_json_string());
    }

    #[test]
    fn captures_build_facts_from_this_toolchain() {
        let m = RunManifest::new("M01", "relay-1.json").capture_build_facts();
        if let Some(sha) = &m.commit_sha {
            assert!(
                (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "commit sha {sha:?} should look like a hash"
            );
        }
        // A rustc is on PATH in every environment this workspace builds in.
        let version = m.rustc_version.expect("rustc --version should work");
        assert!(version.starts_with("rustc"), "{version:?}");
        let triple = m.target_triple.expect("host triple should be reported");
        assert!(triple.contains('-'), "{triple:?}");
    }

    #[test]
    fn commit_env_value_must_look_like_a_hash() {
        assert_eq!(
            sanitize_commit("0123456789abcdef".to_string()),
            Some("0123456789abcdef".to_string())
        );
        assert_eq!(
            sanitize_commit("deadbeef".to_string()),
            Some("deadbeef".to_string())
        );
        assert_eq!(
            sanitize_commit("  abcdef0  ".to_string()),
            Some("abcdef0".to_string())
        );
        assert_eq!(sanitize_commit("not-a-hash".to_string()), None);
        assert_eq!(sanitize_commit(String::new()), None);
        assert_eq!(sanitize_commit("zzzzzzz".to_string()), None);
        assert_eq!(sanitize_commit("a".repeat(65)), None);
        assert_eq!(sanitize_commit("a".repeat(64)), Some("a".repeat(64)));
    }

    #[test]
    fn parses_rustc_verbose_output() {
        let output = "\
rustc 1.83.0 (90b35a623 2024-11-26)\nbinary: rustc\ncommit-hash: 90b35a6239c3d8bd6b0c3a3b9f0c0f0d0e0f0a0b\ncommit-date: 2024-11-26\nhost: x86_64-unknown-linux-gnu\nrelease: 1.83.0\nLLVM version: 18.1.7\n";
        let (version, host) = parse_rustc_verbose_output(output).unwrap();
        assert_eq!(version, "rustc 1.83.0 (90b35a623 2024-11-26)");
        assert_eq!(host, Some("x86_64-unknown-linux-gnu".to_string()));
        assert!(parse_rustc_verbose_output("").is_none());
        let (version, host) = parse_rustc_verbose_output("rustc 1.70.0\n").unwrap();
        assert_eq!(version, "rustc 1.70.0");
        assert_eq!(host, None);
    }

    #[test]
    fn formats_known_timestamps() {
        assert_eq!(format_rfc3339_utc(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_utc(1_000_000_000, 250),
            "2001-09-09T01:46:40.250Z"
        );
        assert_eq!(
            format_rfc3339_utc(1_700_000_000, 0),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(
            format_rfc3339_utc(1_709_164_800, 999),
            "2024-02-29T00:00:00.999Z"
        );
        assert_eq!(
            format_rfc3339_utc(951_782_400, 1),
            "2000-02-29T00:00:00.001Z"
        );
    }

    #[test]
    fn stamps_started_at_from_wall_clock() {
        let m = RunManifest::new("M01", "relay-1.json").stamp_started_now();
        let stamp = m.started_at_utc.expect("clock exists in tests");
        assert_eq!(stamp.len(), 24, "{stamp:?}");
        assert!(stamp.ends_with('Z'), "{stamp:?}");
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], "T");
        let _ = now_utc_rfc3339();
    }

    #[test]
    fn for_scenario_uses_the_fixture_path() {
        let m = for_scenario("M03", Path::new("network-lab/scenarios/relay-4.json"));
        assert_eq!(m.scenario_id, "M03");
        assert_eq!(m.topology_file, "network-lab/scenarios/relay-4.json");
    }
}
