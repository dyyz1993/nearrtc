#![forbid(unsafe_code)]

//! `neartc-lab`: run one scenario fixture and write its artifacts.
//!
//! ```text
//! neartc-lab <fixture.json> <output-dir>
//! ```
//!
//! Writes `manifest.json`, `events.jsonl`, `summary.json` and
//! `report.html` into the output directory (created when missing). No
//! network is touched: the run is the deterministic scheduler simulation
//! of the fixture, and the summary plus report are folded from the
//! `events.jsonl` that was written.

use std::path::PathBuf;
use std::process::ExitCode;

use nearrtc_netlab::run::{run_pipeline_with, RunError};

const USAGE: &str = "usage: neartc-lab <fixture.json> <output-dir>";

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    match args.as_slice() {
        [only] if only.to_string_lossy() == "--help" => {
            println!("{USAGE}");
            println!();
            println!(
                "Runs the fixture through the deterministic scheduler simulation and \
                 writes manifest.json, events.jsonl, summary.json and report.html into \
                 <output-dir>."
            );
            ExitCode::SUCCESS
        }
        [fixture, output_dir] => run(fixture, output_dir),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run(fixture: &PathBuf, output_dir: &PathBuf) -> ExitCode {
    let result = run_pipeline_with(fixture, output_dir, |manifest| {
        manifest.capture_build_facts().stamp_started_now()
    });
    match result {
        Ok(summary) => {
            println!("{} events from {}", summary.event_count, fixture.display());
            println!(
                "wrote manifest.json, events.jsonl, summary.json, report.html in {}",
                output_dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            report(&e);
            ExitCode::FAILURE
        }
    }
}

fn report(e: &RunError) {
    eprintln!("neartc-lab: {e}");
}
