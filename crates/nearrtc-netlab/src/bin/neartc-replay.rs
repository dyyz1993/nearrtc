#![forbid(unsafe_code)]

//! `neartc-replay`: validate and replay a run's `events.jsonl`, or fold
//! several runs into statistics.
//!
//! ```text
//! neartc-replay <events.jsonl> [--kind <kind>] [--path <id>]
//! neartc-replay --stats <runs-dir>
//! ```
//!
//! The first form validates the stream through the same [`Event`] model
//! the writer used and prints the validated event count plus a per-kind
//! histogram; `--kind` and `--path` narrow both. The second form reads
//! one `summary.json` per child run directory and prints per-metric
//! median, P50, P95, min, max, mean and a 95% confidence interval. No
//! network is touched.

use std::path::PathBuf;
use std::process::ExitCode;

use nearrtc_core::PathId;
use nearrtc_netlab::events::{Event, EventKind};
use nearrtc_netlab::replay::Replay;
use nearrtc_netlab::stats::{aggregate, summaries_from_dir};

const USAGE: &str = "usage: neartc-replay <events.jsonl> [--kind <kind>] [--path <id>]\n       neartc-replay --stats <runs-dir>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            println!();
            println!(
                "Replays events.jsonl (validated count and per-kind histogram) or \
                 aggregates one summary.json per child run directory of <runs-dir> \
                 into per-metric median, P50, P95, min, max and a 95% confidence interval."
            );
            ExitCode::SUCCESS
        }
        _ => parse(&args).unwrap_or_else(fail),
    }
}

struct Options {
    file: Option<PathBuf>,
    stats_dir: Option<PathBuf>,
    kind: Option<EventKind>,
    path: Option<PathId>,
}

fn parse(args: &[String]) -> Result<ExitCode, String> {
    let mut options = Options {
        file: None,
        stats_dir: None,
        kind: None,
        path: None,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--stats" => {
                let dir = rest.next().ok_or("--stats needs a directory")?;
                options.stats_dir = Some(PathBuf::from(dir));
            }
            "--kind" => {
                let name = rest.next().ok_or("--kind needs a kind name")?;
                options.kind = Some(EventKind::parse(name).ok_or(format!(
                    "`{name}` is not a known kind (try one of: {})",
                    nearrtc_netlab::events::EventKind::ALL
                        .iter()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))?);
            }
            "--path" => {
                let value = rest.next().ok_or("--path needs a path id")?;
                let id: u64 = value
                    .parse()
                    .map_err(|_| format!("`{value}` is not a path id"))?;
                let id =
                    u16::try_from(id).map_err(|_| format!("{id} does not fit in a path id"))?;
                options.path = Some(PathId(id));
            }
            other => {
                if other.starts_with('-') && other != "-" {
                    return Err(format!("unknown option {other:?}"));
                }
                if options.file.is_some() {
                    return Err(format!("unexpected extra argument {other:?}"));
                }
                options.file = Some(PathBuf::from(other));
            }
        }
    }
    if let Some(dir) = options.stats_dir {
        if options.file.is_some() || options.kind.is_some() || options.path.is_some() {
            return Err("--stats takes no other argument".to_string());
        }
        return stats(&dir);
    }
    match options.file {
        Some(file) => replay(&file, options.kind, options.path),
        None => Err("missing <events.jsonl> or --stats <runs-dir>".to_string()),
    }
}

fn replay(
    file: &PathBuf,
    kind: Option<EventKind>,
    path: Option<PathId>,
) -> Result<ExitCode, String> {
    let stream = Replay::from_path(file).map_err(|e| e.to_string())?;
    println!("{} events validated from {}", stream.len(), file.display());
    let selected = stream.select(kind, path);
    if kind.is_some() || path.is_some() {
        let kind_name = kind.map_or("*".to_string(), |k| k.as_str().to_string());
        let path_name = path.map_or("*".to_string(), |p| p.0.to_string());
        println!(
            "{} events match the selection (kind={kind_name}, path={path_name})",
            selected.len()
        );
    }
    println!();
    println!("{:<24}events", "kind");
    for (event_kind, count) in histogram(&selected) {
        println!("{:<24}{}", event_kind.as_str(), count);
    }
    Ok(ExitCode::SUCCESS)
}

/// Events per kind, schema order, zero rows omitted.
fn histogram(events: &[&Event]) -> Vec<(EventKind, u64)> {
    EventKind::ALL
        .iter()
        .map(|kind| {
            (
                *kind,
                events.iter().filter(|e| e.kind == *kind).count() as u64,
            )
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

fn stats(dir: &PathBuf) -> Result<ExitCode, String> {
    let summaries = summaries_from_dir(dir).map_err(|e| e.to_string())?;
    let report = aggregate(&summaries);
    println!("{} runs from {}", report.runs, dir.display());
    println!();
    print!("{}", report.to_table());
    Ok(ExitCode::SUCCESS)
}

fn fail(message: String) -> ExitCode {
    eprintln!("neartc-replay: {message}");
    eprintln!("{USAGE}");
    ExitCode::FAILURE
}
