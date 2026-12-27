#![forbid(unsafe_code)]

//! `neartc-probe`: probe a real loopback UDP path with echo replies, run
//! the deterministic probe scheduler and estimator over the outcomes, and
//! report the resulting path health.
//!
//! ```text
//! neartc-probe [--host IP] [--port P] [--count N] [--interval-ms MS]
//!              [--timeout-ms MS] [--window N] [--stale-after-ms MS]
//!              [--drop-every N] [--drop-all]
//! ```
//!
//! The echo server always binds on loopback; impairment is a sender-side
//! withhold of the affected probes. The exit code is success only when the
//! path ends healthy.

use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;

use nearrtc_core::PathState;
use nearrtc_netlab::probe_path::{path_state_str, run_probe_against, EchoServer, ProbeRunConfig};

const USAGE: &str = "usage: neartc-probe [--host IP] [--port P] [--count N] [--interval-ms MS] \
[--timeout-ms MS] [--window N] [--stale-after-ms MS] [--drop-every N] [--drop-all]";

fn main() -> ExitCode {
    let mut config = ProbeRunConfig::default();
    let mut host = String::from("127.0.0.1");
    let mut port = 0u16;

    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--host" => match args.next().and_then(|v| v.parse::<IpAddr>().ok()) {
                Some(ip) if ip.is_loopback() => host = ip.to_string(),
                Some(_) => {
                    eprintln!("neartc-probe: the echo server only runs on loopback");
                    return ExitCode::FAILURE;
                }
                None => {
                    eprintln!("neartc-probe: --host needs an IP address");
                    return ExitCode::FAILURE;
                }
            },
            "--port" => match args.next().and_then(|v| v.parse::<u16>().ok()) {
                Some(p) => port = p,
                None => {
                    eprintln!("neartc-probe: --port needs a port number");
                    return ExitCode::FAILURE;
                }
            },
            "--count" => match args.next().and_then(|v| v.parse::<u32>().ok()) {
                Some(n) if n > 0 => config.count = n,
                _ => {
                    eprintln!("neartc-probe: --count needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--interval-ms" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(v) if v > 0 => config.interval_ms = v,
                _ => {
                    eprintln!("neartc-probe: --interval-ms needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--timeout-ms" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(v) if v > 0 => config.rtt_timeout_ms = v,
                _ => {
                    eprintln!("neartc-probe: --timeout-ms needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--window" => match args.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(n) if n > 0 => config.window = n,
                _ => {
                    eprintln!("neartc-probe: --window needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--stale-after-ms" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(v) if v > 0 => config.stale_after_ms = v,
                _ => {
                    eprintln!("neartc-probe: --stale-after-ms needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--drop-every" => match args.next().and_then(|v| v.parse::<u32>().ok()) {
                Some(n) if n > 0 => config.drop_every = Some(n),
                _ => {
                    eprintln!("neartc-probe: --drop-every needs a positive number");
                    return ExitCode::FAILURE;
                }
            },
            "--drop-all" => config.drop_all = true,
            other => {
                eprintln!("unknown flag {other}\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }

    let Ok(ip) = host.parse::<IpAddr>() else {
        eprintln!("neartc-probe: bad host {host}");
        return ExitCode::FAILURE;
    };
    let server = match EchoServer::bind(SocketAddr::new(ip, port)) {
        Ok(server) => server,
        Err(err) => {
            eprintln!("neartc-probe: cannot bind echo server: {err}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("echo listening on {}", server.local_addr());
    let report = run_probe_against(server.local_addr(), config);
    server.stop();

    let Ok(report) = report else {
        eprintln!("neartc-probe: probe run failed");
        return ExitCode::FAILURE;
    };
    let loss_ppm = report
        .loss_ppm
        .map(|loss| loss.to_string())
        .unwrap_or_else(|| "none".to_string());
    let state = report.state.map(path_state_str).unwrap_or("probing");
    println!(
        "sent={} replies={} timeouts={} impaired={} late={} loss_ppm={} rtt_p50_ms={} rtt_p95_ms={} \
duration_ms={} state={} reason={}",
        report.sent,
        report.replies,
        report.timeouts,
        report.dropped_by_impairment,
        report.late_replies,
        loss_ppm,
        report.rtt_p50_ms.map(|v| v.to_string()).unwrap_or_else(|| "none".to_string()),
        report.rtt_p95_ms.map(|v| v.to_string()).unwrap_or_else(|| "none".to_string()),
        report.duration_ms,
        state,
        report
            .reason
            .map(|reason| reason.as_str())
            .unwrap_or("none"),
    );
    for transition in &report.transitions {
        println!(
            "transition at_ms={} from={} to={} reason={}",
            transition.at_ms,
            path_state_str(transition.from),
            path_state_str(transition.to),
            transition.reason.as_str(),
        );
    }
    if report.state == Some(PathState::Healthy) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
