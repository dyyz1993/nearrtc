#![forbid(unsafe_code)]

//! `neartc-migrate`: probe a Direct and a Relay UDP path at the same time,
//! detect failure and staleness through the health tracker, and record the
//! per-class migrations the direct-first policy produces — then the return
//! to the Direct once its recovery hysteresis is met.
//!
//! ```text
//! neartc-migrate --direct 127.0.0.1:40000 --relay 127.0.0.1:40001
//!                [--receiver 127.0.0.1:40002] [--duration-ms MS]
//!                [--interval-ms MS] [--timeout-ms MS] [--window N]
//!                [--stale-after-ms MS] [--min-dwell-ms MS]
//!                [--hysteresis-ms MS] [--expect-migration]
//!                [--events-out PATH] [--report PATH]
//! ```
//!
//! The two endpoints are echo endpoints: `udp-impair-proxy.py --echo`, or
//! two forward-mode proxies that both forward to the echo server this
//! binary binds on `--receiver` (the topology of
//! `network-lab/scripts/run_migration_lab.py`: two proxies, one receiver).
//! Impairment lives in the proxies; this binary never fakes loss itself.
//! Exit code is success only when every class ends on the Direct path —
//! and with `--expect-migration`, only when each class also migrated to
//! the Relay and back exactly through the failure.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use nearrtc_core::{Direction, PathId};
use nearrtc_netlab::events::{class_str, Event, EventKind, JsonlWriter, EVENT_SCHEMA_VERSION};
use nearrtc_netlab::json::Json;
use nearrtc_netlab::probe_path::{
    path_state_str, run_probe_pair, EchoServer, PairPathStats, PairProbeConfig, PairProbeReport,
    MIGRATE_DIRECT_PATH, MIGRATE_RELAY_PATH,
};
use nearrtc_scheduler::{Migration, ReasonCode};

const USAGE: &str = "usage: neartc-migrate --direct HOST:PORT --relay HOST:PORT \
[--receiver HOST:PORT] [--duration-ms MS] [--interval-ms MS] [--timeout-ms MS] [--window N] \
[--stale-after-ms MS] [--min-dwell-ms MS] [--hysteresis-ms MS] [--expect-migration] \
[--events-out PATH] [--report PATH]";

/// The single session a migration run models.
const SESSION_ID: u64 = 1;

struct Options {
    direct: Option<SocketAddr>,
    relay: Option<SocketAddr>,
    receiver: Option<SocketAddr>,
    config: PairProbeConfig,
    expect_migration: bool,
    events_out: Option<PathBuf>,
    report_out: Option<PathBuf>,
}

fn parse_hostport(value: &str, flag: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = value
        .parse()
        .map_err(|_| format!("{flag} needs HOST:PORT, got {value:?}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!("{flag} must be a loopback address, got {value:?}"));
    }
    Ok(addr)
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        direct: None,
        relay: None,
        receiver: None,
        config: PairProbeConfig::default(),
        expect_migration: false,
        events_out: None,
        report_out: None,
    };
    let mut rest = args.iter();
    let uint = |rest: &mut std::slice::Iter<String>, name: &str| -> Result<u64, String> {
        rest.next()
            .ok_or(format!("{name} needs a value"))?
            .parse::<u64>()
            .map_err(|_| format!("{name} needs a number"))
    };
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--direct" => {
                let value = rest.next().ok_or("--direct needs HOST:PORT")?;
                options.direct = Some(parse_hostport(value, "--direct")?);
            }
            "--relay" => {
                let value = rest.next().ok_or("--relay needs HOST:PORT")?;
                options.relay = Some(parse_hostport(value, "--relay")?);
            }
            "--receiver" => {
                let value = rest.next().ok_or("--receiver needs HOST:PORT")?;
                options.receiver = Some(parse_hostport(value, "--receiver")?);
            }
            "--duration-ms" => {
                let v = uint(&mut rest, "--duration-ms")?;
                if v == 0 {
                    return Err("--duration-ms needs a positive number".to_string());
                }
                options.config.duration_ms = v;
            }
            "--interval-ms" => {
                let v = uint(&mut rest, "--interval-ms")?;
                if v == 0 {
                    return Err("--interval-ms needs a positive number".to_string());
                }
                options.config.interval_ms = v;
            }
            "--timeout-ms" => {
                let v = uint(&mut rest, "--timeout-ms")?;
                if v == 0 {
                    return Err("--timeout-ms needs a positive number".to_string());
                }
                options.config.rtt_timeout_ms = v;
            }
            "--window" => {
                let v = uint(&mut rest, "--window")?;
                options.config.window = usize::try_from(v).map_err(|_| "--window overflows")?;
            }
            "--stale-after-ms" => {
                let v = uint(&mut rest, "--stale-after-ms")?;
                if v == 0 {
                    return Err("--stale-after-ms needs a positive number".to_string());
                }
                options.config.stale_after_ms = v;
                options.config.health.stale_after_ms = v;
            }
            "--min-dwell-ms" => {
                let v = uint(&mut rest, "--min-dwell-ms")?;
                options.config.health.min_dwell_ms = v;
            }
            "--hysteresis-ms" => {
                let v = uint(&mut rest, "--hysteresis-ms")?;
                options.config.health.direct_recovery_hysteresis_ms = v;
            }
            "--expect-migration" => options.expect_migration = true,
            "--events-out" => {
                options.events_out = Some(PathBuf::from(
                    rest.next().ok_or("--events-out needs a path")?.as_str(),
                ));
            }
            "--report" => {
                options.report_out = Some(PathBuf::from(
                    rest.next().ok_or("--report needs a path")?.as_str(),
                ));
            }
            "--help" | "-h" => return Err(String::new()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if options.direct.is_none() || options.relay.is_none() {
        return Err("--direct and --relay are both required".to_string());
    }
    Ok(options)
}

/// The v2 event stream of the run: bookends, health transitions and
/// migrations, in order.
fn events_of(
    report: &PairProbeReport,
    config: &PairProbeConfig,
    direct: SocketAddr,
    relay: SocketAddr,
) -> Vec<Event> {
    let mut events = Vec::new();
    let mut seq = 0u64;
    events.push(
        Event::new(seq, 0, EventKind::RunStart).with_detail(Json::object(vec![
            ("direct", Json::Str(direct.to_string())),
            ("relay", Json::Str(relay.to_string())),
            ("duration_ms", Json::number(config.duration_ms)),
            ("interval_ms", Json::number(config.interval_ms)),
            ("stale_after_ms", Json::number(config.stale_after_ms)),
            ("min_dwell_ms", Json::number(config.health.min_dwell_ms)),
            (
                "hysteresis_ms",
                Json::number(config.health.direct_recovery_hysteresis_ms),
            ),
            (
                "schema_version",
                Json::number(u64::from(EVENT_SCHEMA_VERSION)),
            ),
        ])),
    );
    seq += 1;
    // The writer requires non-decreasing t_ms. Transitions from the two
    // paths and the migrations they cause are collected separately, so
    // merge them in time order. At one timestamp the health transition
    // comes first: detection, then the migration it caused.
    let mut timed: Vec<(u64, u8, Event)> = Vec::new();
    for transition in report
        .direct
        .transitions
        .iter()
        .chain(&report.relay.transitions)
    {
        timed.push((
            transition.at_ms,
            0,
            Event::new(0, transition.at_ms, EventKind::HealthTransition)
                .with_session(SESSION_ID)
                .with_direction(Direction::Send)
                .with_path(transition.id)
                .with_from_to(transition.id, transition.id)
                .with_reason(transition.reason.as_str())
                .with_detail(Json::object(vec![
                    (
                        "from_state",
                        Json::Str(path_state_str(transition.from).to_string()),
                    ),
                    (
                        "to_state",
                        Json::Str(path_state_str(transition.to).to_string()),
                    ),
                ])),
        ));
    }
    for migration in &report.migrations {
        timed.push((migration.at_ms, 1, migration_event(0, migration)));
    }
    timed.sort_by_key(|(at_ms, rank, _)| (*at_ms, *rank));
    let mut last_t_ms = 0u64;
    for (at_ms, _, mut event) in timed {
        event.seq = seq;
        events.push(event);
        seq += 1;
        last_t_ms = last_t_ms.max(at_ms);
    }
    events.push(Event::new(seq, last_t_ms, EventKind::RunEnd));
    events
}

fn migration_event(seq: u64, migration: &Migration) -> Event {
    Event::new(seq, migration.at_ms, EventKind::Migration)
        .with_session(SESSION_ID)
        .with_direction(Direction::Send)
        .with_path(migration.to)
        .with_traffic_class(migration.class)
        .with_from_to(migration.from, migration.to)
        .with_reason(migration.reason.as_str())
}

fn path_json(name: &'static str, addr: SocketAddr, stats: &PairPathStats) -> (&'static str, Json) {
    (
        name,
        Json::object(vec![
            ("endpoint", Json::Str(addr.to_string())),
            ("sent", Json::number(stats.sent)),
            ("replies", Json::number(stats.replies)),
            ("timeouts", Json::number(stats.timeouts)),
            (
                "final_state",
                Json::Str(
                    stats
                        .final_state
                        .map(path_state_str)
                        .unwrap_or("probing")
                        .to_string(),
                ),
            ),
            (
                "transitions",
                Json::Array(
                    stats
                        .transitions
                        .iter()
                        .map(|t| {
                            Json::object(vec![
                                ("at_ms", Json::number(t.at_ms)),
                                ("from_state", Json::Str(path_state_str(t.from).to_string())),
                                ("to_state", Json::Str(path_state_str(t.to).to_string())),
                                ("reason", Json::Str(t.reason.as_str().to_string())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]),
    )
}

fn report_json(
    report: &PairProbeReport,
    config: &PairProbeConfig,
    direct: SocketAddr,
    relay: SocketAddr,
    every_class_round_tripped: bool,
) -> Json {
    Json::object(vec![
        ("schema", Json::Str("neartc-migrate/1".to_string())),
        ("execution", Json::Str("userspace_udp".to_string())),
        ("sch_netem", Json::Bool(false)),
        ("second_host", Json::Bool(false)),
        ("duration_ms", Json::number(report.duration_ms)),
        ("interval_ms", Json::number(config.interval_ms)),
        ("stale_after_ms", Json::number(config.stale_after_ms)),
        ("min_dwell_ms", Json::number(config.health.min_dwell_ms)),
        (
            "hysteresis_ms",
            Json::number(config.health.direct_recovery_hysteresis_ms),
        ),
        (
            "degraded_loss_ppm",
            Json::number(u64::from(config.health.degraded_loss_ppm)),
        ),
        (
            "failed_loss_ppm",
            Json::number(u64::from(config.health.failed_loss_ppm)),
        ),
        path_json("direct", direct, &report.direct),
        path_json("relay", relay, &report.relay),
        (
            "migrations",
            Json::Array(
                report
                    .migrations
                    .iter()
                    .map(|m| {
                        Json::object(vec![
                            ("at_ms", Json::number(m.at_ms)),
                            ("class", Json::Str(class_str(m.class).to_string())),
                            ("from", Json::number(u64::from(m.from.0))),
                            ("to", Json::number(u64::from(m.to.0))),
                            ("reason", Json::Str(m.reason.as_str().to_string())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "final_decisions",
            Json::Array(
                report
                    .final_decisions
                    .iter()
                    .map(|(class, path)| {
                        Json::object(vec![
                            ("class", Json::Str(class_str(*class).to_string())),
                            (
                                "path",
                                match path {
                                    Some(PathId(id)) => Json::number(u64::from(*id)),
                                    None => Json::Null,
                                },
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "every_class_round_tripped",
            Json::Bool(every_class_round_tripped),
        ),
    ])
}

/// Whether every class migrated Direct-to-Relay and Relay-to-Direct, and
/// ended on the Direct path.
fn every_class_round_tripped(report: &PairProbeReport) -> bool {
    nearrtc_scheduler::TRAFFIC_CLASSES.iter().all(|class| {
        let out = report.migrations.iter().any(|m| {
            m.class == *class
                && m.from == MIGRATE_DIRECT_PATH
                && m.to == MIGRATE_RELAY_PATH
                && m.reason == ReasonCode::DirectUnavailableRelayFallback
        });
        let back = report.migrations.iter().any(|m| {
            m.class == *class && m.from == MIGRATE_RELAY_PATH && m.to == MIGRATE_DIRECT_PATH
        });
        let final_on_direct = report
            .final_decisions
            .iter()
            .any(|(c, path)| c == class && *path == Some(MIGRATE_DIRECT_PATH));
        out && back && final_on_direct
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        println!();
        println!(
            "Probes a Direct and a Relay UDP echo path concurrently, folds both into one \
             health tracker, and prints the per-class migrations the direct-first policy \
             produces. The exit code is success only when every class ends on the Direct \
             path (and, with --expect-migration, migrated to the Relay and back in between)."
        );
        return ExitCode::SUCCESS;
    }
    let options = match parse(&args) {
        Ok(options) => options,
        Err(message) => {
            if message.is_empty() {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            eprintln!("neartc-migrate: {message}");
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let (Some(direct), Some(relay)) = (options.direct, options.relay) else {
        eprintln!("neartc-migrate: --direct and --relay are both required");
        return ExitCode::FAILURE;
    };

    // The receiver both proxies forward to: one echo endpoint, two
    // impaired paths towards it. Without --receiver the two endpoints
    // must echo themselves.
    let receiver = match options.receiver {
        Some(addr) => match EchoServer::bind(addr) {
            Ok(server) => {
                eprintln!("receiver listening on {}", server.local_addr());
                Some(server)
            }
            Err(err) => {
                eprintln!("neartc-migrate: cannot bind receiver: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let started = std::time::Instant::now();
    let outcome = run_probe_pair(direct, relay, options.config);
    if let Some(server) = receiver {
        server.stop();
    }
    let report = match outcome {
        Ok(report) => report,
        Err(err) => {
            eprintln!("neartc-migrate: probe run failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let round_tripped = every_class_round_tripped(&report);
    for (name, stats) in [("direct", &report.direct), ("relay", &report.relay)] {
        println!(
            "{} sent={} replies={} timeouts={} state={}",
            name,
            stats.sent,
            stats.replies,
            stats.timeouts,
            stats.final_state.map(path_state_str).unwrap_or("probing"),
        );
        for transition in &stats.transitions {
            println!(
                "  transition at_ms={} {} -> {} ({})",
                transition.at_ms,
                path_state_str(transition.from),
                path_state_str(transition.to),
                transition.reason.as_str(),
            );
        }
    }
    println!("migrations: {}", report.migrations.len());
    for migration in &report.migrations {
        println!(
            "  migration at_ms={} class={} {} -> {} ({})",
            migration.at_ms,
            class_str(migration.class),
            migration.from.0,
            migration.to.0,
            migration.reason.as_str(),
        );
    }

    if let Some(path) = &options.events_out {
        let events = events_of(&report, &options.config, direct, relay);
        let file = match std::fs::File::create(path) {
            Ok(file) => file,
            Err(err) => {
                eprintln!("neartc-migrate: cannot write {}: {err}", path.display());
                return ExitCode::FAILURE;
            }
        };
        let mut writer = JsonlWriter::new(file);
        for event in &events {
            if let Err(err) = writer.write(event) {
                eprintln!("neartc-migrate: cannot encode event: {err}");
                return ExitCode::FAILURE;
            }
        }
        writer.flush().ok();
        eprintln!("wrote {} events to {}", writer.written(), path.display());
    }
    if let Some(path) = &options.report_out {
        let json = report_json(&report, &options.config, direct, relay, round_tripped);
        let mut text = json.to_json_string();
        text.push('\n');
        if let Err(err) = std::fs::write(path, text) {
            eprintln!("neartc-migrate: cannot write {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
        eprintln!("wrote report to {}", path.display());
    }
    eprintln!("run finished in {} ms", started.elapsed().as_millis());

    let all_on_direct = report
        .final_decisions
        .iter()
        .all(|(_, path)| *path == Some(MIGRATE_DIRECT_PATH));
    let ok = all_on_direct && (!options.expect_migration || round_tripped);
    if !ok {
        eprintln!(
            "neartc-migrate: final decisions not all on Direct (or expected migration missing)"
        );
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
