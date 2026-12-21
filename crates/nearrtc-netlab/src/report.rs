//! The run summary and the static HTML report.
//!
//! [`Summary`] is folded from `events.jsonl` and nothing else: if the
//! stream does not carry a fact, the summary omits it. The stream records
//! decisions, drops and health transitions, so those are what the summary
//! counts; it never contains an RTT or a byte total, because events carry
//! no such measurement.
//!
//! [`Summary::to_json`] writes `summary.json` with a fixed key order,
//! leaving out keys whose data is absent. [`Summary::to_html`] renders the
//! same counts as a static page of plain tables: no script, no images, no
//! external assets, every dynamic value HTML-escaped.

use std::path::Path;

use nearrtc_core::{PathId, TrafficClass};

use crate::events::{class_str, Event, EventError, EventKind, JsonlReader};
use crate::json::Json;

/// The summary schema this crate writes.
pub const SUMMARY_SCHEMA_VERSION: u32 = 1;

/// Counts folded from one event stream.
///
/// Every histogram is ordered deterministically: kinds in schema order,
/// traffic classes in priority order, paths ascending by id, reasons
/// alphabetically. Entries with a zero count are not stored: an event
/// stream that never dropped a packet has no drop rows at all.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    /// From the `run_start` detail, when the stream recorded it.
    pub scenario_id: Option<String>,
    /// From the `run_start` detail, when the stream recorded it.
    pub seed: Option<u64>,
    /// Number of events in the stream.
    pub event_count: u64,
    /// `t_ms` of the first event, when the stream was not empty.
    pub first_t_ms: Option<u64>,
    /// `t_ms` of the last event, when the stream was not empty.
    pub last_t_ms: Option<u64>,
    /// `last_t_ms - first_t_ms`, when both exist.
    pub duration_ms: Option<u64>,
    /// Events per kind; kinds never seen are absent.
    pub events_by_kind: Vec<(EventKind, u64)>,
    /// Decisions per traffic class.
    pub decisions_by_class: Vec<(TrafficClass, u64)>,
    /// Drops (`packet_dropped_no_path`) per traffic class.
    pub drops_by_class: Vec<(TrafficClass, u64)>,
    /// Decisions per chosen path.
    pub decisions_by_path: Vec<(PathId, u64)>,
    /// Health transitions per path.
    pub transitions_by_path: Vec<(PathId, u64)>,
    /// Decision reason histogram, alphabetical.
    pub decisions_by_reason: Vec<(String, u64)>,
    /// Drop reason histogram, alphabetical.
    pub drops_by_reason: Vec<(String, u64)>,
    /// Health-transition reason histogram, alphabetical.
    pub transitions_by_reason: Vec<(String, u64)>,
}

/// Folds parsed events into a [`Summary`].
pub fn summarize_events(events: &[Event]) -> Summary {
    let mut summary = Summary::default();
    for event in events {
        summary.event_count += 1;
        if summary.first_t_ms.is_none() {
            summary.first_t_ms = Some(event.t_ms);
        }
        summary.last_t_ms = Some(event.t_ms);

        bump_kind(&mut summary.events_by_kind, event.kind, &EventKind::ALL);
        match event.kind {
            EventKind::RunStart => {
                if let Some(detail) = &event.detail {
                    summary.scenario_id = detail
                        .get("scenario_id")
                        .and_then(Json::as_str)
                        .map(String::from);
                    summary.seed = detail.get("seed").and_then(Json::as_u64);
                }
            }
            EventKind::HealthTransition => {
                bump_path(&mut summary.transitions_by_path, event.path);
                bump_str(&mut summary.transitions_by_reason, event.reason.as_deref());
            }
            EventKind::Decision => {
                bump_class(&mut summary.decisions_by_class, event.traffic_class);
                bump_path(&mut summary.decisions_by_path, event.path);
                bump_str(&mut summary.decisions_by_reason, event.reason.as_deref());
            }
            EventKind::PacketDroppedNoPath => {
                bump_class(&mut summary.drops_by_class, event.traffic_class);
                bump_str(&mut summary.drops_by_reason, event.reason.as_deref());
            }
            EventKind::RunEnd => {}
        }
    }
    summary.duration_ms = match (summary.first_t_ms, summary.last_t_ms) {
        (Some(first), Some(last)) => Some(last.saturating_sub(first)),
        _ => None,
    };
    summary
}

/// Folds the text of an `events.jsonl` file into a [`Summary`]. The
/// stream is read with [`JsonlReader`], so malformed or out-of-order
/// streams are rejected instead of summarized.
pub fn summarize_jsonl(text: &str) -> Result<Summary, EventError> {
    let events = JsonlReader::new(text.as_bytes()).read_all()?;
    Ok(summarize_events(&events))
}

fn bump_kind(entries: &mut Vec<(EventKind, u64)>, kind: EventKind, order: &[EventKind]) {
    bump(entries, kind, &|k| {
        order
            .iter()
            .position(|o| *o == *k)
            .expect("schema kinds only")
    });
}

fn bump_class(entries: &mut Vec<(TrafficClass, u64)>, class: Option<TrafficClass>) {
    let Some(class) = class else {
        return;
    };
    bump(entries, class, &|c| c.priority());
}

fn bump_path(entries: &mut Vec<(PathId, u64)>, path: Option<PathId>) {
    let Some(path) = path else {
        return;
    };
    bump(entries, path, &|p| p.0);
}

fn bump_str(entries: &mut Vec<(String, u64)>, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    match entries.iter_mut().find(|(name, _)| name == value) {
        Some((_, count)) => *count += 1,
        None => entries.push((value.to_string(), 1)),
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
}

/// Inserts or increments, keeping `entries` sorted by the ordering key.
fn bump<T: PartialEq, K: Ord>(entries: &mut Vec<(T, u64)>, value: T, key: &dyn Fn(&T) -> K) {
    if let Some((_, count)) = entries.iter_mut().find(|(seen, _)| *seen == value) {
        *count += 1;
        return;
    }
    let position = entries
        .iter()
        .position(|(seen, _)| key(seen) > key(&value))
        .unwrap_or(entries.len());
    entries.insert(position, (value, 1));
}

impl Summary {
    /// The summary as a [`Json`] object, keys in the documented order.
    /// Absent facts are omitted, not zeroed: an empty stream has no time
    /// keys, a stream without drops has no drop histogram.
    pub fn to_json(&self) -> Json {
        let mut pairs: Vec<(&str, Json)> = vec![(
            "schema_version",
            Json::number(u64::from(SUMMARY_SCHEMA_VERSION)),
        )];
        if let Some(scenario_id) = &self.scenario_id {
            pairs.push(("scenario_id", Json::Str(scenario_id.clone())));
        }
        if let Some(seed) = self.seed {
            pairs.push(("seed", Json::number(seed)));
        }
        pairs.push(("event_count", Json::number(self.event_count)));
        if let Some(first) = self.first_t_ms {
            pairs.push(("first_t_ms", Json::number(first)));
        }
        if let Some(last) = self.last_t_ms {
            pairs.push(("last_t_ms", Json::number(last)));
        }
        if let Some(duration) = self.duration_ms {
            pairs.push(("duration_ms", Json::number(duration)));
        }
        if !self.events_by_kind.is_empty() {
            pairs.push((
                "events_by_kind",
                Json::Array(
                    self.events_by_kind
                        .iter()
                        .map(|(kind, count)| {
                            Json::object(vec![
                                ("kind", Json::Str(kind.as_str().to_string())),
                                ("count", Json::number(*count)),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        if !self.decisions_by_class.is_empty() {
            pairs.push((
                "decisions_by_class",
                Json::Array(named_counts(
                    &self.decisions_by_class,
                    "traffic_class",
                    |c| class_str(c).to_string(),
                )),
            ));
        }
        if !self.drops_by_class.is_empty() {
            pairs.push((
                "drops_by_class",
                Json::Array(named_counts(&self.drops_by_class, "traffic_class", |c| {
                    class_str(c).to_string()
                })),
            ));
        }
        if !self.decisions_by_path.is_empty() {
            pairs.push((
                "decisions_by_path",
                Json::Array(named_counts(&self.decisions_by_path, "path", |p| {
                    p.0.to_string()
                })),
            ));
        }
        if !self.transitions_by_path.is_empty() {
            pairs.push((
                "transitions_by_path",
                Json::Array(named_counts(&self.transitions_by_path, "path", |p| {
                    p.0.to_string()
                })),
            ));
        }
        if !self.decisions_by_reason.is_empty() {
            pairs.push((
                "decisions_by_reason",
                Json::Array(named_str_counts(&self.decisions_by_reason, "reason")),
            ));
        }
        if !self.drops_by_reason.is_empty() {
            pairs.push((
                "drops_by_reason",
                Json::Array(named_str_counts(&self.drops_by_reason, "reason")),
            ));
        }
        if !self.transitions_by_reason.is_empty() {
            pairs.push((
                "transitions_by_reason",
                Json::Array(named_str_counts(&self.transitions_by_reason, "reason")),
            ));
        }
        Json::Object(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    /// Compact JSON form of [`Summary::to_json`], one line.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }

    /// The static report page: tables only, no script, no images and no
    /// external assets. Every dynamic value is HTML-escaped.
    pub fn to_html(&self) -> String {
        let mut out = String::new();
        out.push_str(concat!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<title>NearRTC lab run report</title>\n<style>\n",
            "body{font-family:system-ui,sans-serif;margin:2rem;max-width:60rem;color:#111}\n",
            "table{border-collapse:collapse;margin:1rem 0}\n",
            "th,td{border:1px solid #999;padding:.25rem .75rem;text-align:left}\n",
            "th{background:#eee}caption{font-weight:bold;text-align:left;padding:.25rem 0}\n",
            "</style>\n</head>\n<body>\n<h1>NearRTC lab run report</h1>\n",
            "<p>Built from <code>events.jsonl</code>; facts the stream does not ",
            "carry are omitted.</p>\n"
        ));

        out.push_str("<table><caption>Run</caption>\n<tr><th>Field</th><th>Value</th></tr>\n");
        let mut row = |field: &str, value: String| {
            out.push_str(&format!(
                "<tr><td>{}</td><td>{}</td></tr>\n",
                escape_html(field),
                value
            ));
        };
        if let Some(scenario_id) = &self.scenario_id {
            row("Scenario", format!("<em>{}</em>", escape_html(scenario_id)));
        }
        if let Some(seed) = self.seed {
            row("Seed", seed.to_string());
        }
        row("Events", self.event_count.to_string());
        if let Some(first) = self.first_t_ms {
            row("First t_ms", first.to_string());
        }
        if let Some(last) = self.last_t_ms {
            row("Last t_ms", last.to_string());
        }
        if let Some(duration) = self.duration_ms {
            row("Duration ms", duration.to_string());
        }
        out.push_str("</table>\n");

        if !self.events_by_kind.is_empty() {
            out.push_str("<table><caption>Events by kind</caption>\n");
            out.push_str("<tr><th>Kind</th><th>Count</th></tr>\n");
            for (kind, count) in &self.events_by_kind {
                table_row(&mut out, &kind.as_str(), &count.to_string());
            }
            out.push_str("</table>\n");
        }

        if !self.decisions_by_class.is_empty() || !self.drops_by_class.is_empty() {
            out.push_str("<table><caption>Traffic classes</caption>\n");
            out.push_str("<tr><th>Traffic class</th><th>Decisions</th><th>Drops</th></tr>\n");
            for class in [
                TrafficClass::Control,
                TrafficClass::Audio,
                TrafficClass::VideoKey,
                TrafficClass::VideoDelta,
                TrafficClass::Bulk,
            ] {
                let decisions = count_of(&self.decisions_by_class, &class);
                let drops = count_of(&self.drops_by_class, &class);
                if decisions == 0 && drops == 0 {
                    continue;
                }
                out.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                    escape_html(class_str(class)),
                    decisions,
                    drops
                ));
            }
            out.push_str("</table>\n");
        }

        if !self.decisions_by_path.is_empty() || !self.transitions_by_path.is_empty() {
            out.push_str("<table><caption>Paths</caption>\n");
            out.push_str("<tr><th>Path</th><th>Decisions</th><th>Health transitions</th></tr>\n");
            let paths: Vec<&PathId> = self
                .decisions_by_path
                .iter()
                .map(|(id, _)| id)
                .chain(self.transitions_by_path.iter().map(|(id, _)| id))
                .collect();
            for id in ordered_paths(paths) {
                let decisions = count_of(&self.decisions_by_path, &id);
                let transitions = count_of(&self.transitions_by_path, &id);
                if decisions == 0 && transitions == 0 {
                    continue;
                }
                out.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                    id.0, decisions, transitions
                ));
            }
            out.push_str("</table>\n");
        }

        let reasons = [
            ("Decision reasons", &self.decisions_by_reason),
            ("Drop reasons", &self.drops_by_reason),
            ("Health transition reasons", &self.transitions_by_reason),
        ];
        for (caption, entries) in reasons {
            if entries.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "<table><caption>{caption}</caption>\n<tr><th>Reason</th><th>Count</th></tr>\n"
            ));
            for (reason, count) in entries {
                table_row(&mut out, reason, &count.to_string());
            }
            out.push_str("</table>\n");
        }

        out.push_str("</body>\n</html>\n");
        out
    }
}

/// `(value, count)` rows as JSON objects `{key: <name>, count: n}`.
fn named_counts<T: Copy>(entries: &[(T, u64)], key: &str, name: impl Fn(T) -> String) -> Vec<Json> {
    entries
        .iter()
        .map(|(value, count)| {
            Json::object(vec![
                (key, Json::Str(name(*value))),
                ("count", Json::number(*count)),
            ])
        })
        .collect()
}

/// `(name, count)` rows as JSON objects `{key: name, count: n}`.
fn named_str_counts(entries: &[(String, u64)], key: &str) -> Vec<Json> {
    entries
        .iter()
        .map(|(name, count)| {
            Json::object(vec![
                (key, Json::Str(name.clone())),
                ("count", Json::number(*count)),
            ])
        })
        .collect()
}

/// Writes one escaped `<tr>` with two cells.
fn table_row(out: &mut String, first: &str, second: &str) {
    out.push_str(&format!(
        "<tr><td>{}</td><td>{}</td></tr>\n",
        escape_html(first),
        escape_html(second)
    ));
}

/// Count stored for `value`, or zero.
fn count_of<T: PartialEq>(entries: &[(T, u64)], value: &T) -> u64 {
    entries
        .iter()
        .find(|(seen, _)| seen == value)
        .map_or(0, |(_, count)| *count)
}

/// Deduplicates and sorts path ids ascending.
fn ordered_paths<'a>(paths: Vec<&'a PathId>) -> Vec<PathId> {
    let mut ids: Vec<PathId> = paths.into_iter().copied().collect();
    ids.sort_by_key(|id| id.0);
    ids.dedup();
    ids
}

/// Escapes text for safe inclusion in an HTML element or attribute.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Writes the summary as one compact JSON line plus a newline.
pub fn write_summary_file(summary: &Summary, path: &Path) -> std::io::Result<()> {
    let mut text = summary.to_json_string();
    text.push('\n');
    std::fs::write(path, text)
}

/// Writes the static report page.
pub fn write_report_file(summary: &Summary, path: &Path) -> std::io::Result<()> {
    std::fs::write(path, summary.to_html())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EVENT_SCHEMA_VERSION;
    use crate::fixtures::parse_scenario;
    use crate::run::{run_fixture, write_events};

    const TWO_RELAYS: &str = r#"{
        "schema_version": 1,
        "scenario_id": "M02",
        "seed": 4202,
        "direct": {"enabled": true, "metrics": {
            "rtt_p50_ms": 20, "rtt_p95_ms": 40, "jitter_p95_ms": 2, "loss_ppm": 0
        }},
        "relays": [
            {"id": 1, "metrics": {"rtt_p95_ms": 120, "jitter_p95_ms": 9, "loss_ppm": 1000}},
            {"id": 2}
        ]
    }"#;

    fn run_two_relays() -> Vec<Event> {
        let scenario = parse_scenario(TWO_RELAYS).unwrap();
        run_fixture(&scenario, Path::new("relay-2.json")).events
    }

    fn events_jsonl(events: &[Event]) -> String {
        let mut sink = Vec::new();
        write_events(events, &mut sink).unwrap();
        String::from_utf8(sink).unwrap()
    }

    #[test]
    fn summary_counts_match_the_stream() {
        let events = run_two_relays();
        let summary = summarize_events(&events);
        assert_eq!(summary.event_count, events.len() as u64);
        let total_by_kind: u64 = summary.events_by_kind.iter().map(|(_, c)| c).sum();
        assert_eq!(total_by_kind, summary.event_count);
        assert_eq!(summary.scenario_id.as_deref(), Some("M02"));
        assert_eq!(summary.seed, Some(4202));
        assert_eq!(summary.first_t_ms, Some(0));
        assert_eq!(summary.duration_ms, summary.last_t_ms);
        // Decisions and drops together account for every class-scoped row.
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            assert!(
                summary.decisions_by_class.iter().any(|(c, _)| *c == class)
                    || summary.drops_by_class.iter().any(|(c, _)| *c == class),
                "{class:?} must appear as decided or dropped"
            );
        }
        assert!(summary.decisions_by_path.iter().all(|(id, _)| id.0 <= 2));
        assert!(!summary.transitions_by_reason.is_empty());
        assert_eq!(
            summary
                .decisions_by_reason
                .iter()
                .map(|(r, _)| r)
                .cloned()
                .collect::<Vec<_>>(),
            {
                let mut names: Vec<String> = summary
                    .decisions_by_reason
                    .iter()
                    .map(|(r, _)| r.clone())
                    .collect();
                names.sort();
                names
            },
            "reason rows must be alphabetical"
        );
    }

    #[test]
    fn summary_is_built_from_jsonl_only_and_matches_events() {
        let events = run_two_relays();
        let text = events_jsonl(&events);
        let from_text = summarize_jsonl(&text).unwrap();
        assert_eq!(from_text, summarize_events(&events));
        // Deterministic: same bytes in, same summary out.
        assert_eq!(summarize_jsonl(&text).unwrap(), from_text);
    }

    #[test]
    fn summary_json_carries_no_rtt_or_byte_metrics() {
        let text = events_jsonl(&run_two_relays());
        let json = summarize_jsonl(&text).unwrap().to_json_string();
        assert!(!json.contains("rtt"), "{json:?}");
        assert!(!json.contains("byte"), "{json:?}");
        assert!(!json.contains("jitter"), "{json:?}");
        assert!(!json.contains("loss"), "{json:?}");
    }

    #[test]
    fn summary_json_omits_absent_facts() {
        // An empty stream: no times, no scenario, no histograms at all.
        let json = summarize_jsonl("").unwrap().to_json_string();
        assert_eq!(json, r#"{"schema_version":1,"event_count":0}"#);
        // A stream that never drops has no drop keys; never transitions
        // has no transition keys. Run_start-only stream:
        let events = [Event::new(1, 0, EventKind::RunStart)];
        let json = events_jsonl(&events);
        let summary = summarize_jsonl(&json).unwrap();
        let out = summary.to_json_string();
        assert!(out.contains("\"first_t_ms\":0"));
        assert!(!out.contains("drops"), "{out:?}");
        assert!(!out.contains("decisions"), "{out:?}");
        // Both times exist (0 and 0), so the duration is a fact: 0 ms.
        assert_eq!(summary.duration_ms, Some(0));
    }

    #[test]
    fn summary_json_has_a_fixed_key_order_and_round_trips() {
        let text = events_jsonl(&run_two_relays());
        let summary = summarize_jsonl(&text).unwrap();
        let json = summary.to_json_string();
        let mut last = None;
        for key in [
            "schema_version",
            "scenario_id",
            "seed",
            "event_count",
            "first_t_ms",
            "last_t_ms",
            "duration_ms",
            "events_by_kind",
            "decisions_by_class",
            "drops_by_class",
            "decisions_by_path",
            "transitions_by_path",
            "decisions_by_reason",
            "drops_by_reason",
            "transitions_by_reason",
        ] {
            let needle = format!("\"{key}\":");
            let Some(at) = json.find(&needle) else {
                continue; // absent facts are omitted
            };
            assert!(
                last.is_none_or(|prev| prev < at),
                "key {key} out of order in {json:?}"
            );
            last = Some(at);
        }
        assert_eq!(crate::json::parse(&json).unwrap(), summary.to_json());
        assert_eq!(json, summary.to_json_string());
    }

    #[test]
    fn summarize_rejects_a_corrupt_stream() {
        let text = events_jsonl(&run_two_relays());
        let corrupt = format!("{text}{{\"seq\":1}}\n");
        assert!(summarize_jsonl(&corrupt).is_err());
        let backwards = {
            let mut line = String::new();
            for event in [
                Event::new(1, 500, EventKind::RunStart),
                Event::new(2, 499, EventKind::RunEnd),
            ] {
                line.push_str(&event.to_line());
                line.push('\n');
            }
            line
        };
        assert!(summarize_jsonl(&backwards).is_err());
    }

    #[test]
    fn html_has_no_script_no_external_assets_and_uses_tables() {
        let text = events_jsonl(&run_two_relays());
        let html = summarize_jsonl(&text).unwrap().to_html();
        assert!(html.contains("<table>"));
        assert!(html.contains("<caption>"));
        assert!(html.starts_with("<!DOCTYPE html>"));
        for banned in [
            "<script",
            "javascript:",
            "src=",
            "<img",
            "<link",
            "http://",
            "https://",
        ] {
            assert!(!html.contains(banned), "report must not contain {banned:?}");
        }
        // Ends cleanly; no dynamic content beyond escaped text.
        assert!(html.ends_with("</html>\n"));
    }

    #[test]
    fn html_escapes_every_dynamic_value() {
        let text = r#"{
            "schema_version": 1,
            "scenario_id": "M<1>&\"x\"",
            "relays": []
        }"#;
        let scenario = parse_scenario(text).unwrap();
        let jsonl = events_jsonl(&run_fixture(&scenario, Path::new("x.json")).events);
        let html = summarize_jsonl(&jsonl).unwrap().to_html();
        assert!(html.contains("M&lt;1&gt;&amp;&quot;x&quot;"), "{html:?}");
        assert!(!html.contains("M<1>"), "raw scenario id leaked into HTML");
    }

    #[test]
    fn html_and_json_are_deterministic() {
        let text = events_jsonl(&run_two_relays());
        let a = summarize_jsonl(&text).unwrap();
        let b = summarize_jsonl(&text).unwrap();
        assert_eq!(a.to_json_string(), b.to_json_string());
        assert_eq!(a.to_html(), b.to_html());
    }

    #[test]
    fn report_files_land_in_a_temp_dir() {
        let dir = crate::tests::temp_dir("report");
        let summary = summarize_jsonl(&events_jsonl(&run_two_relays())).unwrap();
        let summary_path = dir.join("summary.json");
        let report_path = dir.join("report.html");
        write_summary_file(&summary, &summary_path).unwrap();
        write_report_file(&summary, &report_path).unwrap();
        let read_back = std::fs::read_to_string(&summary_path).unwrap();
        assert_eq!(read_back.trim_end(), summary.to_json_string());
        assert_eq!(
            std::fs::read_to_string(&report_path).unwrap(),
            summary.to_html()
        );
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn escape_html_passes_plain_text_through() {
        assert_eq!(escape_html("plain-text_1.2"), "plain-text_1.2");
        assert_eq!(escape_html(""), "");
        assert_eq!(
            escape_html("a&b<c>d\"e'f"),
            "a&amp;b&lt;c&gt;d&quot;e&#39;f"
        );
        assert_eq!(escape_html("é😀"), "é😀");
    }

    #[test]
    fn summary_schema_version_is_one() {
        assert_eq!(SUMMARY_SCHEMA_VERSION, 1);
        assert_eq!(EVENT_SCHEMA_VERSION, 1);
    }
}
