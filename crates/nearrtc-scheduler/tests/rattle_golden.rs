#![forbid(unsafe_code)]

//! Golden scheduler fixtures shared with the Rattle verification track.
//!
//! Every `*.json` file in `rattle/fixtures/` describes one call to
//! [`DirectFirstPolicy::select`] and the decision the policy must produce.
//! This test is what makes those fixtures shared rather than aspirational:
//! a Rattle port (or proof) of the scheduler is checked against the same
//! files that this test pins to the Rust reference implementation.
//!
//! The parser below deliberately implements only the fixture JSON subset
//! documented in `rattle/fixtures/SCHEMA.md` (objects, arrays, strings,
//! non-negative integers, `null`); the workspace keeps zero external
//! dependencies.

use std::fs;
use std::path::{Path, PathBuf};

use nearrtc_core::{PathKind, PathMetrics, PathState, TrafficClass};
use nearrtc_scheduler::{DirectFirstPolicy, HealthConfig, HealthTracker};

// ---------------------------------------------------------------------------
// Minimal JSON subset parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

fn err(pos: usize, msg: &str) -> String {
    format!("JSON parse error at byte {pos}: {msg}")
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(err(self.pos, &format!("expected {:?}", byte as char)))
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.src[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(err(self.pos, "unexpected token"))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            return Err(err(start, "negative numbers are not in the fixture subset"));
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(err(start, "expected a number"));
        }
        match self.peek() {
            Some(b'.' | b'e' | b'E') => {
                return Err(err(self.pos, "floats are not in the fixture subset"))
            }
            _ => {}
        }
        let digits = std::str::from_utf8(&self.src[start..self.pos])
            .map_err(|_| err(start, "invalid utf-8 in number"))?;
        digits
            .parse::<u64>()
            .map(Json::Num)
            .map_err(|_| err(start, "integer out of u64 range"))
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(err(self.pos, "unterminated string")),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let esc = self
                        .peek()
                        .ok_or_else(|| err(self.pos, "unterminated escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => return Err(err(self.pos, "\\u escapes not in the fixture subset")),
                        other => {
                            return Err(err(
                                self.pos,
                                &format!("unknown escape \\{}", other as char),
                            ))
                        }
                    }
                }
                Some(byte) => {
                    // Consume one full UTF-8 code point.
                    let len = utf8_len(byte)?;
                    let end = self.pos + len;
                    let chunk = self
                        .src
                        .get(self.pos..end)
                        .ok_or_else(|| err(self.pos, "truncated utf-8"))?;
                    out.push_str(
                        std::str::from_utf8(chunk)
                            .map_err(|_| err(self.pos, "invalid utf-8 in string"))?,
                    );
                    self.pos = end;
                }
            }
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'0'..=b'9') => self.number(),
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        _ => return Err(err(self.pos, "expected ',' or ']'")),
                    }
                }
            }
            Some(b'{') => {
                self.pos += 1;
                let mut items: Vec<(String, Json)> = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Obj(items));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    let val = self.value()?;
                    if items.iter().any(|(k, _)| *k == key) {
                        return Err(err(self.pos, "duplicate object key"));
                    }
                    items.push((key, val));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Obj(items));
                        }
                        _ => return Err(err(self.pos, "expected ',' or '}'")),
                    }
                }
            }
            _ => Err(err(self.pos, "unexpected token")),
        }
    }
}

fn utf8_len(first: u8) -> Result<usize, String> {
    match first {
        0x00..=0x7f => Ok(1),
        0xc2..=0xdf => Ok(2),
        0xe0..=0xef => Ok(3),
        0xf0..=0xf4 => Ok(4),
        _ => Err("invalid utf-8 lead byte".to_string()),
    }
}

fn parse_fixture(text: &str) -> Result<Json, String> {
    let mut parser = Parser {
        src: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != text.len() {
        return Err(err(parser.pos, "trailing content after JSON value"));
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// Accessors with fixture-specific messages
// ---------------------------------------------------------------------------

fn as_obj<'a>(v: &'a Json, what: &str) -> Result<&'a [(String, Json)], String> {
    match v {
        Json::Obj(fields) => Ok(fields),
        _ => Err(format!("{what} must be a JSON object")),
    }
}

fn field<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn req_u64(obj: &[(String, Json)], key: &str, what: &str) -> Result<u64, String> {
    match field(obj, key) {
        Some(Json::Num(n)) => Ok(*n),
        Some(_) => Err(format!("{what}: {key} must be a non-negative integer")),
        None => Err(format!("{what}: missing required key {key:?}")),
    }
}

fn opt_u64(obj: &[(String, Json)], key: &str, what: &str) -> Result<Option<u64>, String> {
    match field(obj, key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(n)) => Ok(Some(*n)),
        Some(_) => Err(format!("{what}: {key} must be an integer or null")),
    }
}

fn req_str<'a>(obj: &'a [(String, Json)], key: &str, what: &str) -> Result<&'a str, String> {
    match field(obj, key) {
        Some(Json::Str(s)) => Ok(s),
        Some(_) => Err(format!("{what}: {key} must be a string")),
        None => Err(format!("{what}: missing required key {key:?}")),
    }
}

fn req_array<'a>(obj: &'a [(String, Json)], key: &str, what: &str) -> Result<&'a [Json], String> {
    match field(obj, key) {
        Some(Json::Arr(items)) => Ok(items),
        Some(_) => Err(format!("{what}: {key} must be an array")),
        None => Err(format!("{what}: missing required key {key:?}")),
    }
}

fn u32_of(v: u64, key: &str) -> Result<u32, String> {
    u32::try_from(v).map_err(|_| format!("{key} does not fit in u32"))
}

fn parse_kind(s: &str) -> Result<PathKind, String> {
    match s {
        "direct" => Ok(PathKind::Direct),
        "relay" => Ok(PathKind::Relay),
        other => Err(format!("unknown path kind {other:?}")),
    }
}

fn parse_state(s: &str) -> Result<PathState, String> {
    match s {
        "probing" => Ok(PathState::Probing),
        "healthy" => Ok(PathState::Healthy),
        "degraded" => Ok(PathState::Degraded),
        "failed" => Ok(PathState::Failed),
        "draining" => Ok(PathState::Draining),
        other => Err(format!("unknown path state {other:?}")),
    }
}

fn parse_class(s: &str) -> Result<TrafficClass, String> {
    match s {
        "control" => Ok(TrafficClass::Control),
        "audio" => Ok(TrafficClass::Audio),
        "video_key" => Ok(TrafficClass::VideoKey),
        "video_delta" => Ok(TrafficClass::VideoDelta),
        "bulk" => Ok(TrafficClass::Bulk),
        other => Err(format!("unknown traffic class {other:?}")),
    }
}

// ---------------------------------------------------------------------------
// Fixture -> scheduler inputs
// ---------------------------------------------------------------------------

fn parse_path(obj: &[(String, Json)], what: &str) -> Result<PathMetrics, String> {
    let id = u32_of(req_u64(obj, "id", what)?, "id")?;
    let id = u16::try_from(id).map_err(|_| format!("{what}: id does not fit in u16"))?;
    let kind = parse_kind(req_str(obj, "kind", what)?)?;
    let state = parse_state(req_str(obj, "state", what)?)?;
    let num = |k: &str| opt_u64(obj, k, what);
    if let Some(Json::Str(_)) = field(obj, "confidence") {
        return Err(format!("{what}: confidence must be null or omitted"));
    }
    Ok(PathMetrics {
        id: nearrtc_core::PathId(id),
        kind,
        state,
        rtt_p50_ms: num("rtt_p50_ms")?
            .map(|v| u32_of(v, "rtt_p50_ms"))
            .transpose()?,
        rtt_p95_ms: num("rtt_p95_ms")?
            .map(|v| u32_of(v, "rtt_p95_ms"))
            .transpose()?,
        jitter_p95_ms: num("jitter_p95_ms")?
            .map(|v| u32_of(v, "jitter_p95_ms"))
            .transpose()?,
        loss_ppm: num("loss_ppm")?
            .map(|v| u32_of(v, "loss_ppm"))
            .transpose()?,
        reorder_rate_ppm: num("reorder_rate_ppm")?
            .map(|v| u32_of(v, "reorder_rate_ppm"))
            .transpose()?,
        estimated_rate_bps: num("estimated_rate_bps")?,
        send_queue_bytes: opt_u64(obj, "send_queue_bytes", what)?.unwrap_or(0),
        last_ack_age_ms: num("last_ack_age_ms")?
            .map(|v| u32_of(v, "last_ack_age_ms"))
            .transpose()?,
        shared_bottleneck_group: num("shared_bottleneck_group")?
            .map(|v| u16::try_from(v).map_err(|_| "shared_bottleneck_group does not fit in u16"))
            .transpose()?,
        sample_ts_ms: num("sample_ts_ms")?,
        confidence: None,
    })
}

/// One fixture case, decoded and ready to replay against the scheduler.
struct GoldenCase {
    case_id: String,
    traffic: TrafficClass,
    now_ms: u64,
    paths: Vec<PathMetrics>,
    /// `None` means the fixture expects `select` to return `None`.
    expected: Option<(u16, Vec<u16>, String)>,
}

fn parse_case(path: &Path, text: &str) -> Result<GoldenCase, String> {
    let what = path.display().to_string();
    let root = parse_fixture(text)?;
    let obj = as_obj(&root, &what)?;
    let case_id = req_str(obj, "case_id", &what)?.to_string();
    let traffic = parse_class(req_str(obj, "traffic_class", &what)?)?;
    let now_ms = req_u64(obj, "now_ms", &what)?;

    let mut paths = Vec::new();
    for item in req_array(obj, "paths", &what)? {
        paths.push(parse_path(as_obj(item, &what)?, &what)?);
    }
    let mut ids = paths.iter().map(|p| p.id.0).collect::<Vec<_>>();
    ids.sort_unstable();
    if ids.len() != ids.iter().collect::<std::collections::HashSet<_>>().len() {
        return Err(format!("{what}: duplicate path ids"));
    }

    let expected = match field(obj, "expected") {
        None => return Err(format!("{what}: missing required key \"expected\"")),
        Some(Json::Null) => None,
        Some(v) => {
            let exp = as_obj(v, &what)?;
            let replicas = req_array(exp, "replicas", &what)?
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let n = match r {
                        Json::Num(n) => n,
                        _ => return Err(format!("{what}: replicas[{i}] must be an integer")),
                    };
                    u16::try_from(*n).map_err(|_| format!("{what}: replicas[{i}] out of u16"))
                })
                .collect::<Result<Vec<u16>, String>>()?;
            Some((
                u16::try_from(req_u64(exp, "primary", &what)?)
                    .map_err(|_| format!("{what}: primary out of u16"))?,
                replicas,
                req_str(exp, "reason", &what)?.to_string(),
            ))
        }
    };

    Ok(GoldenCase {
        case_id,
        traffic,
        now_ms,
        paths,
        expected,
    })
}

fn run_case(path: &Path, text: &str) -> Result<String, String> {
    let case = parse_case(path, text)?;

    // The fixtures are defined against the default health config and an
    // empty tracker; see rattle/fixtures/SCHEMA.md.
    let decision = DirectFirstPolicy.select(
        &case.paths,
        case.traffic,
        &HealthTracker::new(HealthConfig::default()),
        case.now_ms,
    );

    match (&case.expected, decision) {
        (None, None) => Ok(format!("{}: no decision, as documented", case.case_id)),
        (Some(expected), Some(d)) => {
            let (primary, replicas, reason) = expected;
            let got_reason = d.reason.as_str();
            if d.primary.0 != *primary {
                return Err(format!(
                    "{}: expected primary {}, got {}",
                    case.case_id, primary, d.primary.0
                ));
            }
            let got_replicas: Vec<u16> = d.replicas.iter().map(|r| r.0).collect();
            if got_replicas != *replicas {
                return Err(format!(
                    "{}: expected replicas {:?}, got {:?}",
                    case.case_id, replicas, got_replicas
                ));
            }
            if got_reason != reason {
                return Err(format!(
                    "{}: expected reason {:?}, got {:?}",
                    case.case_id, reason, got_reason
                ));
            }
            Ok(format!(
                "{}: primary {} on {:?} via {}",
                case.case_id, d.primary.0, d.replicas, got_reason
            ))
        }
        (None, Some(d)) => Err(format!(
            "{}: expected no decision but got primary {} ({})",
            case.case_id,
            d.primary.0,
            d.reason.as_str()
        )),
        (Some(expected), None) => Err(format!(
            "{}: expected primary {} ({}) but got no decision",
            case.case_id, expected.0, expected.2
        )),
    }
}

// ---------------------------------------------------------------------------
// The golden test: every fixture in rattle/fixtures/ must replay exactly.
// ---------------------------------------------------------------------------

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rattle/fixtures")
}

#[test]
fn rattle_golden_fixtures_match_scheduler() {
    let dir = fixture_dir();
    let mut fixtures: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read fixture dir {}: {e}", dir.display()))
        .filter_map(|entry| {
            let path = entry.expect("fixture dir entry").path();
            (path.extension().and_then(|e| e.to_str()) == Some("json")).then_some(path)
        })
        .collect();
    fixtures.sort();
    assert!(
        fixtures.len() >= 3,
        "expected at least three golden fixtures in {}, found {}",
        dir.display(),
        fixtures.len()
    );

    for path in fixtures {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let report = run_case(&path, &text)
            .unwrap_or_else(|e| panic!("golden fixture {} diverged: {e}", path.display()));
        println!(
            "{:>10} -> {}",
            path.file_name().unwrap().to_string_lossy(),
            report
        );
    }
}
