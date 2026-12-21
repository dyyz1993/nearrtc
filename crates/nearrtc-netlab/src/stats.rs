//! Repeated-run statistics over [`Summary`] values.
//!
//! Slice II answers "is the scenario stable across runs?" by folding N
//! summaries of the same scenario into per-metric statistics: median,
//! P50, P95, min, max, mean and a 95% confidence interval.
//!
//! Everything here is deterministic. [`metric_values`] walks a
//! [`Summary`] in its documented field order, [`aggregate`] collects
//! metrics in first-seen order, sorting is by [`f64::total_cmp`], and the
//! interval is the closed-form normal approximation `mean ± 1.96·sd/√n`
//! — no sampling, no randomness, no clock. Identical inputs therefore
//! give byte-identical reports.
//!
//! The shared [`crate::json::Json`] writer carries no floats, so the
//! JSON form renders each statistic through [`format_stat`]: integers
//! without a decimal point, everything else with three decimal places.

use core::fmt;
use std::path::Path;

use crate::events::class_str;
use crate::json::Json;
use crate::report::{Summary, SummaryError};

/// The stats schema this crate writes.
pub const STATS_SCHEMA_VERSION: u32 = 1;

/// The z-score of the two-sided 95% normal interval.
pub const Z_95: f64 = 1.96;

/// Why run summaries could not be gathered or aggregated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StatsError {
    /// A directory could not be listed or a summary file read.
    Io(String),
    /// The directory (and, as a fallback, the directory itself) held no
    /// `summary.json` at all.
    NoSummaries { dir: String },
    /// A `summary.json` could not be parsed into a [`Summary`].
    BadSummary { path: String, cause: SummaryError },
}

impl fmt::Display for StatsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StatsError::Io(message) => write!(f, "cannot read stats input: {message}"),
            StatsError::NoSummaries { dir } => write!(
                f,
                "no summary.json found in {dir} or its child run directories"
            ),
            StatsError::BadSummary { path, cause } => write!(f, "{path}: {cause}"),
        }
    }
}

impl std::error::Error for StatsError {}

/// The statistics of one metric across N runs.
///
/// `median` and `p50` are the same quantile by construction; both are
/// stored because the acceptance vocabulary names them separately. The
/// interval brackets the mean with [`Z_95`]; its low end is clamped at
/// zero, because every metric here is a count or a duration and can
/// never be negative.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricStats {
    /// The metric name, e.g. `event_count` or `decisions:audio`.
    pub name: String,
    /// How many runs contributed a value for this metric.
    pub n: usize,
    pub min: f64,
    pub max: f64,
    /// Arithmetic mean.
    pub mean: f64,
    /// The 0.5 quantile, linearly interpolated; equal to [`Self::p50`].
    pub median: f64,
    /// The 0.5 quantile; equal to [`Self::median`].
    pub p50: f64,
    /// The 0.95 quantile, linearly interpolated.
    pub p95: f64,
    /// Lower end of the 95% normal-approximation interval.
    pub ci_low: f64,
    /// Upper end of the 95% normal-approximation interval.
    pub ci_high: f64,
}

/// The statistics of one scenario across N runs.
#[derive(Clone, Debug, PartialEq)]
pub struct StatsReport {
    /// How many summaries were aggregated.
    pub runs: usize,
    /// One row per metric, in first-seen order.
    pub metrics: Vec<MetricStats>,
}

/// The numeric metrics of one summary, in deterministic order.
///
/// The walk follows the [`Summary`] field order and each histogram's
/// stored order, so the same summary always yields the same names.
/// `first_t_ms` and `last_t_ms` are deliberately not metrics: they
/// locate a run in time and do not vary for the same scenario.
pub fn metric_values(summary: &Summary) -> Vec<(String, f64)> {
    let mut values = Vec::new();
    values.push(("event_count".to_string(), summary.event_count as f64));
    if let Some(duration) = summary.duration_ms {
        values.push(("duration_ms".to_string(), duration as f64));
    }
    for (kind, count) in &summary.events_by_kind {
        values.push((format!("events:{}", kind.as_str()), *count as f64));
    }
    for (class, count) in &summary.decisions_by_class {
        values.push((format!("decisions:{}", class_str(*class)), *count as f64));
    }
    for (class, count) in &summary.drops_by_class {
        values.push((format!("drops:{}", class_str(*class)), *count as f64));
    }
    for (path, count) in &summary.decisions_by_path {
        values.push((format!("decisions:path{}", path.0), *count as f64));
    }
    for (path, count) in &summary.transitions_by_path {
        values.push((format!("transitions:path{}", path.0), *count as f64));
    }
    for (reason, count) in &summary.decisions_by_reason {
        values.push((format!("decisions:reason:{reason}"), *count as f64));
    }
    for (reason, count) in &summary.drops_by_reason {
        values.push((format!("drops:reason:{reason}"), *count as f64));
    }
    for (reason, count) in &summary.transitions_by_reason {
        values.push((format!("transitions:reason:{reason}"), *count as f64));
    }
    values
}

/// Folds N summaries of the same scenario into per-metric statistics.
///
/// A metric present in only some summaries is aggregated over the runs
/// that have it: its [`MetricStats::n`] is then smaller than
/// [`StatsReport::runs`]. Metrics appear in first-seen order, which is
/// deterministic because [`metric_values`] is.
pub fn aggregate(summaries: &[Summary]) -> StatsReport {
    let per_run: Vec<Vec<(String, f64)>> = summaries.iter().map(metric_values).collect();
    let mut names: Vec<String> = Vec::new();
    for run in &per_run {
        for (name, _) in run {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    let metrics = names
        .iter()
        .map(|name| {
            let mut values: Vec<f64> = per_run
                .iter()
                .filter_map(|run| {
                    run.iter()
                        .find(|(seen, _)| seen == name)
                        .map(|(_, value)| *value)
                })
                .collect();
            values.sort_by(f64::total_cmp);
            metric_stats(name, &values)
        })
        .collect();
    StatsReport {
        runs: summaries.len(),
        metrics,
    }
}

/// Statistics of one already-sorted list of values.
///
/// # Panics
///
/// Panics when `values` is empty: there is no median of nothing.
pub fn metric_stats(name: &str, sorted: &[f64]) -> MetricStats {
    assert!(
        !sorted.is_empty(),
        "metric {name} has no values to aggregate"
    );
    let median = percentile(sorted, 0.5);
    let (ci_low, ci_high) = confidence_interval(sorted);
    MetricStats {
        name: name.to_string(),
        n: sorted.len(),
        min: sorted[0],
        max: sorted[sorted.len() - 1],
        mean: sorted.iter().sum::<f64>() / sorted.len() as f64,
        median,
        p50: median,
        p95: percentile(sorted, 0.95),
        ci_low,
        ci_high,
    }
}

/// The `p`-quantile (`0.0..=1.0`) of an ascending list, linearly
/// interpolated between the neighbouring order statistics.
///
/// # Panics
///
/// Panics on an empty list or a `p` outside `0.0..=1.0`.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    assert!(!sorted.is_empty(), "percentile of an empty list");
    assert!(
        (0.0..=1.0).contains(&p),
        "percentile {p} is outside 0.0..=1.0"
    );
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = p * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    if lo == hi {
        return sorted[lo];
    }
    let weight = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * weight
}

/// The two-sided 95% normal-approximation interval of the mean:
/// `mean ± Z_95·sd/√n`, with the sample standard deviation. One value is
/// its own degenerate interval; the low end never drops below zero,
/// because every aggregated metric is a non-negative count or duration.
pub fn confidence_interval(values: &[f64]) -> (f64, f64) {
    assert!(!values.is_empty(), "interval of an empty list");
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if values.len() == 1 {
        return (mean, mean);
    }
    let squared = values
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>();
    let sd = (squared / (values.len() - 1) as f64).sqrt();
    let half = Z_95 * sd / (values.len() as f64).sqrt();
    ((mean - half).max(0.0), mean + half)
}

/// Renders one statistic deterministically: integral values without a
/// decimal point, everything else with three decimal places.
pub fn format_stat(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value:.3}")
    }
}

impl MetricStats {
    /// The row as a [`Json`] object with the fixed key order `name, n,
    /// min, p50, median, p95, max, mean, ci95`. Statistic values are
    /// [`format_stat`] strings, since the JSON writer carries no floats.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            ("name", Json::Str(self.name.clone())),
            ("n", Json::number(self.n as u64)),
            ("min", Json::Str(format_stat(self.min))),
            ("p50", Json::Str(format_stat(self.p50))),
            ("median", Json::Str(format_stat(self.median))),
            ("p95", Json::Str(format_stat(self.p95))),
            ("max", Json::Str(format_stat(self.max))),
            ("mean", Json::Str(format_stat(self.mean))),
            (
                "ci95",
                Json::Array(vec![
                    Json::Str(format_stat(self.ci_low)),
                    Json::Str(format_stat(self.ci_high)),
                ]),
            ),
        ])
    }
}

impl StatsReport {
    /// The report as a [`Json`] object with the fixed key order
    /// `schema_version, runs, metrics`.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            (
                "schema_version",
                Json::number(u64::from(STATS_SCHEMA_VERSION)),
            ),
            ("runs", Json::number(self.runs as u64)),
            (
                "metrics",
                Json::Array(self.metrics.iter().map(MetricStats::to_json).collect()),
            ),
        ])
    }

    /// Compact JSON form of [`StatsReport::to_json`], one line.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }

    /// A plain aligned table for terminals: one row per metric, columns
    /// `metric n min p50 median p95 max mean ci95`, the last holding
    /// `low high`. Column widths fit the widest cell in each column.
    pub fn to_table(&self) -> String {
        const HEADER: [&str; 9] = [
            "metric", "n", "min", "p50", "median", "p95", "max", "mean", "ci95",
        ];
        let stat_cells: Vec<[String; 6]> = self
            .metrics
            .iter()
            .map(|metric| {
                [
                    metric.min,
                    metric.p50,
                    metric.median,
                    metric.p95,
                    metric.max,
                    metric.mean,
                ]
                .map(format_stat)
            })
            .collect();
        let ci_cells: Vec<String> = self
            .metrics
            .iter()
            .map(|metric| {
                format!(
                    "{} {}",
                    format_stat(metric.ci_low),
                    format_stat(metric.ci_high)
                )
            })
            .collect();

        let name_w = HEADER[0]
            .len()
            .max(self.metrics.iter().map(|m| m.name.len()).max().unwrap_or(0));
        let n_w = HEADER[1].len().max(
            self.metrics
                .iter()
                .map(|m| m.n.to_string().len())
                .max()
                .unwrap_or(0),
        );
        // One shared width for every statistic column.
        let stat_w = HEADER[2..8]
            .iter()
            .map(|h| h.len())
            .chain(
                stat_cells
                    .iter()
                    .flat_map(|cells| cells.iter().map(String::len)),
            )
            .max()
            .unwrap_or(0);
        let ci_w = HEADER[8]
            .len()
            .max(ci_cells.iter().map(String::len).max().unwrap_or(0));

        let mut out = String::new();
        out.push_str(&format!("{:<name_w$}  {:>n_w$}", HEADER[0], HEADER[1]));
        for column in 2..9 {
            out.push_str(&format!("  {:>stat_w$}", HEADER[column]));
        }
        out.push('\n');
        for (index, metric) in self.metrics.iter().enumerate() {
            out.push_str(&format!("{:<name_w$}  {:>n_w$}", metric.name, metric.n));
            for cell in &stat_cells[index] {
                out.push_str(&format!("  {:>stat_w$}", cell));
            }
            out.push_str(&format!("  {:>ci_w$}\n", ci_cells[index]));
        }
        out
    }
}

/// Reads every run summary under `dir`: one `summary.json` per child
/// directory, in directory-name order. When no child has one, `dir`
/// itself is accepted as a single run directory.
pub fn summaries_from_dir(dir: &Path) -> Result<Vec<Summary>, StatsError> {
    let mut names: Vec<String> = Vec::new();
    let entries =
        std::fs::read_dir(dir).map_err(|e| StatsError::Io(format!("{}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| StatsError::Io(format!("{}: {e}", dir.display())))?;
        if entry.path().is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();

    let mut summaries = Vec::new();
    for name in names {
        let summary_path = dir.join(&name).join("summary.json");
        if summary_path.is_file() {
            summaries.push(read_summary(&summary_path)?);
        }
    }
    if summaries.is_empty() {
        let summary_path = dir.join("summary.json");
        if summary_path.is_file() {
            return Ok(vec![read_summary(&summary_path)?]);
        }
        return Err(StatsError::NoSummaries {
            dir: dir.display().to_string(),
        });
    }
    Ok(summaries)
}

/// Parses one `summary.json` file.
fn read_summary(path: &Path) -> Result<Summary, StatsError> {
    let shown = path.display().to_string();
    let text =
        std::fs::read_to_string(path).map_err(|e| StatsError::Io(format!("{shown}: {e}")))?;
    let value = crate::json::parse(&text).map_err(|e| StatsError::BadSummary {
        path: shown.clone(),
        cause: SummaryError::BadJson {
            message: e.to_string(),
        },
    })?;
    Summary::from_json(&value).map_err(|cause| StatsError::BadSummary { path: shown, cause })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventKind;
    use crate::report::{summarize_events, write_summary_file};
    use crate::run::run_fixture;
    use nearrtc_core::{PathId, TrafficClass};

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

    fn summary_from_fixture() -> Summary {
        let scenario = crate::fixtures::parse_scenario(TWO_RELAYS).unwrap();
        summarize_events(&run_fixture(&scenario, Path::new("relay-2.json")).events)
    }

    #[test]
    fn percentile_interpolates_known_values() {
        let sorted = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(percentile(&sorted, 0.0), 1.0);
        assert_eq!(percentile(&sorted, 0.5), 3.0);
        assert_eq!(percentile(&sorted, 1.0), 5.0);
        assert!((percentile(&sorted, 0.95) - 4.8).abs() < 1e-12);
        // Even counts interpolate between the middle two.
        let even = [10.0, 20.0];
        assert_eq!(percentile(&even, 0.5), 15.0);
        assert_eq!(percentile(&[7.0], 0.95), 7.0);
    }

    #[test]
    fn median_equals_p50_and_matches_the_middle() {
        let odd = metric_stats("m", &[1.0, 2.0, 100.0]);
        assert_eq!(odd.median, 2.0);
        assert_eq!(odd.p50, odd.median);
        assert_eq!(odd.min, 1.0);
        assert_eq!(odd.max, 100.0);
        let even = metric_stats("m", &[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(even.median, 2.5);
        assert_eq!(even.p50, even.median);
    }

    #[test]
    fn confidence_interval_brackets_the_median_for_a_fixed_dataset() {
        let values = [10.0, 12.0, 14.0, 16.0, 18.0];
        let stats = metric_stats("event_count", &values);
        let (low, high) = (stats.ci_low, stats.ci_high);
        assert!(
            low <= stats.median,
            "{low} must not exceed {}",
            stats.median
        );
        assert!(
            stats.median <= high,
            "{} must not exceed {high}",
            stats.median
        );
        // And the interval is exactly the normal approximation.
        let mean = 14.0;
        let sd = ((4.0f64 * 4.0 + 2.0 * 2.0 + 0.0 + 2.0 * 2.0 + 4.0 * 4.0) / 4.0).sqrt();
        let half = Z_95 * sd / (5.0f64).sqrt();
        assert!((low - (mean - half)).abs() < 1e-9);
        assert!((high - (mean + half)).abs() < 1e-9);
    }

    #[test]
    fn identical_inputs_give_identical_intervals() {
        let values = [3.0, 5.0, 8.0, 13.0, 21.0];
        let a = metric_stats("event_count", &values);
        let b = metric_stats("event_count", &values);
        assert_eq!(a, b);
        assert_eq!(a.ci_low, b.ci_low);
        assert_eq!(a.ci_high, b.ci_high);
    }

    #[test]
    fn a_wider_spread_gives_a_wider_interval() {
        let tight = metric_stats("event_count", &[13.0, 14.0, 14.0, 15.0]);
        let wide = metric_stats("event_count", &[4.0, 10.0, 18.0, 22.0]);
        let tight_width = tight.ci_high - tight.ci_low;
        let wide_width = wide.ci_high - wide.ci_low;
        assert!(
            wide_width > tight_width,
            "{wide_width} must beat {tight_width}"
        );
        // A constant metric has no spread at all.
        let flat = metric_stats("event_count", &[7.0, 7.0, 7.0]);
        assert_eq!(flat.ci_high - flat.ci_low, 0.0);
        assert_eq!(flat.ci_low, 7.0);
    }

    #[test]
    fn single_run_and_clamping_stay_defined() {
        let lone = metric_stats("event_count", &[9.0]);
        assert_eq!(lone.n, 1);
        assert_eq!((lone.ci_low, lone.ci_high), (9.0, 9.0));
        assert_eq!(lone.p95, 9.0);
        // The interval never proposes a negative count.
        let (low, _) = confidence_interval(&[0.0, 1.0]);
        assert_eq!(low, 0.0);
    }

    #[test]
    fn metric_names_follow_the_summary_field_order() {
        let mut summary = Summary::default();
        summary.event_count = 12;
        summary.duration_ms = Some(4_000);
        summary.events_by_kind = vec![
            (EventKind::RunStart, 1),
            (EventKind::Decision, 8),
            (EventKind::RunEnd, 1),
        ];
        summary.decisions_by_class = vec![(TrafficClass::Audio, 3), (TrafficClass::VideoKey, 5)];
        summary.drops_by_class = vec![(TrafficClass::Bulk, 2)];
        summary.decisions_by_path = vec![(PathId(0), 6), (PathId(1), 2)];
        summary.transitions_by_path = vec![(PathId(1), 1)];
        summary.decisions_by_reason = vec![("healthy_direct_preferred".to_string(), 8)];
        let names: Vec<String> = metric_values(&summary)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(
            names,
            vec![
                "event_count".to_string(),
                "duration_ms".to_string(),
                "events:run_start".to_string(),
                "events:decision".to_string(),
                "events:run_end".to_string(),
                "decisions:audio".to_string(),
                "decisions:video_key".to_string(),
                "drops:bulk".to_string(),
                "decisions:path0".to_string(),
                "decisions:path1".to_string(),
                "transitions:path1".to_string(),
                "decisions:reason:healthy_direct_preferred".to_string(),
            ]
        );
        // Absent facts contribute no metrics at all.
        let bare = Summary::default();
        assert_eq!(metric_values(&bare), vec![("event_count".to_string(), 0.0)]);
    }

    #[test]
    fn aggregate_of_identical_runs_is_deterministic() {
        let summaries: Vec<Summary> = (0..3).map(|_| summary_from_fixture()).collect();
        let a = aggregate(&summaries);
        let b = aggregate(&summaries);
        assert_eq!(a, b);
        assert_eq!(a.runs, 3);
        assert_eq!(a.to_json_string(), b.to_json_string());
        assert_eq!(a.to_table(), b.to_table());
        // The fixture is deterministic, so every metric collapses to a
        // point: min equals max equals median, interval width zero.
        for metric in &a.metrics {
            assert_eq!(metric.n, 3, "{}", metric.name);
            assert_eq!(metric.min, metric.max, "{}", metric.name);
            assert_eq!(metric.ci_low, metric.ci_high, "{}", metric.name);
        }
    }

    #[test]
    fn aggregate_survives_a_metric_missing_from_some_runs() {
        let mut with_duration = summary_from_fixture();
        with_duration.duration_ms = Some(500);
        let mut without = with_duration.clone();
        without.duration_ms = None;
        let report = aggregate(&[with_duration.clone(), without, with_duration.clone()]);
        let duration = report
            .metrics
            .iter()
            .find(|m| m.name == "duration_ms")
            .expect("duration metric present");
        assert_eq!(duration.n, 2, "only the runs that carry the metric");
        assert_eq!(duration.min, 500.0);
        assert_eq!(duration.max, 500.0);
        assert_eq!(report.runs, 3);
        // Every other metric still counts all three runs.
        let counted = report
            .metrics
            .iter()
            .find(|m| m.name == "event_count")
            .expect("event_count metric");
        assert_eq!(counted.n, 3);
        // Aggregating the same list again is identical.
        assert_eq!(
            report,
            aggregate(&[
                with_duration.clone(),
                {
                    let mut s = with_duration.clone();
                    s.duration_ms = None;
                    s
                },
                with_duration
            ])
        );
    }

    #[test]
    fn empty_aggregate_is_an_empty_report() {
        let report = aggregate(&[]);
        assert_eq!(report.runs, 0);
        assert!(report.metrics.is_empty());
        assert_eq!(
            report.to_json_string(),
            r#"{"schema_version":1,"runs":0,"metrics":[]}"#
        );
    }

    #[test]
    fn stats_json_has_a_fixed_shape_and_round_trips_through_the_parser() {
        let report = aggregate(&[summary_from_fixture(), summary_from_fixture()]);
        let text = report.to_json_string();
        assert!(text.starts_with(r#"{"schema_version":1,"runs":2,"metrics":["#));
        let value = crate::json::parse(&text).unwrap();
        assert_eq!(value, report.to_json());
        // Statistic values are deterministic strings.
        let first = &report.metrics[0];
        assert_eq!(first.name, "event_count");
        assert!(text.contains(r#""name":"event_count""#));
        assert!(text.contains(&format!(r#""min":"{}""#, format_stat(first.min))));
    }

    #[test]
    fn format_stat_renders_integers_without_decimals() {
        assert_eq!(format_stat(41.0), "41");
        assert_eq!(format_stat(-0.0), "0");
        assert_eq!(format_stat(2.5), "2.500");
        assert_eq!(format_stat(4.8), "4.800");
    }

    #[test]
    fn table_lists_every_metric_with_a_ci_column() {
        let report = aggregate(&vec![summary_from_fixture(); 2]);
        let table = report.to_table();
        assert!(table.contains("metric"));
        assert!(table.contains("ci95"));
        for metric in &report.metrics {
            assert!(
                table.contains(&metric.name),
                "{} missing from table",
                metric.name
            );
        }
        assert!(table.ends_with('\n'));
        assert_eq!(table.lines().count(), report.metrics.len() + 1);
    }

    #[test]
    fn summaries_from_dir_aggregates_run_directories() {
        let root = crate::tests::temp_dir("stats-dir");
        for tag in ["run-a", "run-b", "run-c"] {
            let dir = root.join(tag);
            std::fs::create_dir_all(&dir).unwrap();
            write_summary_file(&summary_from_fixture(), &dir.join("summary.json")).unwrap();
        }
        // A directory without a summary is skipped, not fatal.
        std::fs::create_dir_all(root.join("notes")).unwrap();

        let summaries = summaries_from_dir(&root).expect("three run dirs");
        assert_eq!(summaries.len(), 3);
        let report = aggregate(&summaries);
        assert_eq!(report.runs, 3);
        // The fixture run is deterministic, so every run has the same
        // non-zero duration and no interval spread at all.
        let duration = report
            .metrics
            .iter()
            .find(|m| m.name == "duration_ms")
            .expect("duration metric");
        assert_eq!(duration.min, duration.max);
        assert!(duration.min > 0.0);
        assert_eq!(duration.ci_low, duration.ci_high);

        // Re-reading gives the same report: aggregation is deterministic.
        let again = aggregate(&summaries_from_dir(&root).unwrap());
        assert_eq!(report, again);
        crate::tests::remove_dir(&root);
    }

    #[test]
    fn summaries_from_dir_accepts_a_single_run_directory() {
        let root = crate::tests::temp_dir("stats-single");
        write_summary_file(&summary_from_fixture(), &root.join("summary.json")).unwrap();
        let summaries = summaries_from_dir(&root).unwrap();
        assert_eq!(summaries.len(), 1);
        crate::tests::remove_dir(&root);
    }

    #[test]
    fn summaries_from_dir_reports_a_directory_with_no_summaries() {
        let root = crate::tests::temp_dir("stats-none");
        assert_eq!(
            summaries_from_dir(&root),
            Err(StatsError::NoSummaries {
                dir: root.display().to_string()
            })
        );
        assert!(summaries_from_dir(&root)
            .unwrap_err()
            .to_string()
            .contains("no summary.json"));
        crate::tests::remove_dir(&root);
    }

    #[test]
    fn summaries_from_dir_reports_a_broken_summary_document() {
        let root = crate::tests::temp_dir("stats-broken");
        let run = root.join("run-broken");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("summary.json"), "{not json").unwrap();
        let err = summaries_from_dir(&root).unwrap_err();
        assert!(matches!(err, StatsError::BadSummary { .. }), "{err:?}");
        assert!(err.to_string().contains("summary.json"));
        assert!(err.to_string().contains("not valid JSON"));
        crate::tests::remove_dir(&root);
    }

    #[test]
    fn summaries_from_dir_reports_a_wrong_schema_version() {
        let root = crate::tests::temp_dir("stats-schema");
        let run = root.join("run-schema");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            run.join("summary.json"),
            r#"{"schema_version":9,"event_count":0}"#,
        )
        .unwrap();
        let err = summaries_from_dir(&root).unwrap_err();
        assert!(matches!(err, StatsError::BadSummary { .. }), "{err:?}");
        assert!(err.to_string().contains("schema version"));
        crate::tests::remove_dir(&root);
    }
}
