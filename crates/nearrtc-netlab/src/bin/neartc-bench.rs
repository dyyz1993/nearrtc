#![forbid(unsafe_code)]

//! `neartc-bench`: run the benchmark matrix and write its artifacts.
//!
//! ```text
//! neartc-bench --out <dir> [--fixtures <dir>] [--profiles <file>]
//!              [--workload <name>] [--modes all|<mode>[,<mode>...]]
//!              [--runs N] [--seed S]
//! ```
//!
//! Every matrix cell — fixture M01-M10 x impairment profile N00-N07 x
//! scheduler mode — runs `--runs` times through the deterministic
//! scheduler simulation, the per-run event summaries are aggregated,
//! and `bench.json` plus a tables-only `bench.html` are written into
//! the output directory (created when missing). No network is touched.
//!
//! `--workload` replaces the default traffic pattern (every class
//! emitting one packet every tick) with a named workload from
//! `network-lab/scenarios/workloads.json`; without the flag the
//! default pattern runs, as it always has.
//!
//! Determinism: for a fixed fixtures directory, profiles file, mode
//! list, seed and run count, `bench.json` is byte-identical across
//! invocations. Each cell's base seed is its fixture's `seed` (or
//! `--seed` when the fixture names none); the runs of a cell use
//! `base_seed + run_index`, and a workload run seeds its stream the
//! same way.

use std::path::PathBuf;
use std::process::ExitCode;

use nearrtc_netlab::bench::{run_matrix, write_bench_report, BenchError};
use nearrtc_netlab::fixtures::scenarios_dir;
use nearrtc_netlab::matrix::{mode_from_str, profiles_path, Matrix, SCHEDULER_MODES};
use nearrtc_netlab::workload::{load_workloads, spec_by_id, workloads_path, WorkloadSpec};
use nearrtc_netlab::SIM_DEFAULT_SEED;
use nearrtc_scheduler::SchedulingMode;

const USAGE: &str = concat!(
    "usage: neartc-bench --out <dir> [--fixtures <dir>] [--profiles <file>]\n",
    "                   [--workload <name>] [--modes all|<mode>[,<mode>...]]\n",
    "                   [--runs N] [--seed S]\n",
    "\n",
    "  --fixtures <dir>   directory with the M01-M10 fixture files\n",
    "  --profiles <file>  the N00-N07 profiles file (profiles.json)\n",
    "  --workload <name>  a workload id from workloads.json (constant_rate,\n",
    "                     variable_bitrate, screen_scroll, idle_to_burst)\n",
    "                     replacing the default traffic pattern\n",
    "  --modes            `all` or a comma list of active_standby, striping,\n",
    "                     selective_replication\n",
    "  --runs N           simulation runs per cell (>= 1, default 1)\n",
    "  --seed S           fallback seed for fixtures without a seed (default 1)\n",
    "  --out <dir>        output directory for bench.json and bench.html",
);

struct Args {
    fixtures: PathBuf,
    profiles: PathBuf,
    workload: Option<String>,
    modes: Vec<SchedulingMode>,
    runs: usize,
    seed: u64,
    out: Option<PathBuf>,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            fixtures: scenarios_dir(),
            profiles: profiles_path(),
            workload: None,
            modes: SCHEDULER_MODES.to_vec(),
            runs: 1,
            seed: SIM_DEFAULT_SEED,
            out: None,
        }
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.as_slice() == ["--help"] || argv.as_slice() == ["-h"] {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse_args(&argv) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("neartc-bench: {message}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    run(&args)
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args::default();
    let mut modes: Option<String> = None;
    let mut iter = argv.iter();
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--fixtures" => args.fixtures = PathBuf::from(value),
            "--profiles" => args.profiles = PathBuf::from(value),
            "--workload" => args.workload = Some(value.clone()),
            "--out" => args.out = Some(PathBuf::from(value)),
            "--runs" => {
                args.runs = value
                    .parse::<usize>()
                    .map_err(|_| format!("--runs {value} is not a run count"))?;
                if args.runs == 0 {
                    return Err("--runs must be at least 1".to_string());
                }
            }
            "--seed" => {
                args.seed = value
                    .parse::<u64>()
                    .map_err(|_| format!("--seed {value} is not a seed"))?;
            }
            "--modes" => modes = Some(value.clone()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if let Some(spec) = modes {
        args.modes = parse_modes(&spec)?;
    }
    Ok(args)
}

/// `all`, or a comma-separated list of mode wire names, in the order
/// given. A mode given twice is given once.
fn parse_modes(spec: &str) -> Result<Vec<SchedulingMode>, String> {
    if spec == "all" {
        return Ok(SCHEDULER_MODES.to_vec());
    }
    let mut modes = Vec::new();
    for name in spec.split(',') {
        let mode = mode_from_str(name).ok_or_else(|| format!("unknown mode {name:?}"))?;
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    if modes.is_empty() {
        return Err("--modes names no mode".to_string());
    }
    Ok(modes)
}

fn run(args: &Args) -> ExitCode {
    let out = match &args.out {
        Some(out) => out.clone(),
        None => {
            eprintln!("neartc-bench: --out <dir> is required\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let matrix = match Matrix::load(&args.fixtures, &args.profiles) {
        Ok(matrix) => matrix.with_modes(&args.modes),
        Err(e) => {
            eprintln!("neartc-bench: {e}");
            return ExitCode::FAILURE;
        }
    };
    let workload = match &args.workload {
        Some(name) => match load_workload(name) {
            Ok(spec) => Some(spec),
            Err(message) => {
                eprintln!("neartc-bench: {message}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let cells = matrix.cell_count();
    let scenarios = matrix.scenarios.len();
    let profiles = matrix.profiles.len();
    let modes = matrix.modes.len();
    let report = run_matrix(&matrix, args.seed, args.runs, workload.as_ref());
    match write_bench_report(&report, &out) {
        Ok((json_path, html_path)) => {
            println!(
                "{cells} cells ({scenarios} fixtures x {profiles} profiles x {modes} modes), \
                 {} runs each",
                report.runs
            );
            if let Some(spec) = &workload {
                match &spec.description {
                    Some(description) => println!(
                        "workload {} ({description}) replaces the default pattern",
                        spec.id
                    ),
                    None => println!("workload {} replaces the default pattern", spec.id),
                }
            }
            println!("wrote {} and {}", json_path.display(), html_path.display());
            ExitCode::SUCCESS
        }
        Err(e @ BenchError::Io(_)) | Err(e @ BenchError::Matrix(_)) => {
            eprintln!("neartc-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The named workload from the checked-in `workloads.json`, or the
/// reason it cannot be used.
fn load_workload(name: &str) -> Result<WorkloadSpec, String> {
    let specs = load_workloads(&workloads_path()).map_err(|e| e.to_string())?;
    spec_by_id(&specs, name).cloned().ok_or_else(|| {
        let names = specs
            .iter()
            .map(|spec| spec.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("unknown workload {name:?} (workloads.json names {names})")
    })
}
