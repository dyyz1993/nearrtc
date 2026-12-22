#![forbid(unsafe_code)]

//! `neartc-udp`: run the localhost UDP reliability path and print a report.
//!
//! ```text
//! neartc-udp [--count N] [--drop-seq S]
//! ```

use std::process::ExitCode;

use nearrtc_netlab::udp_path::run_localhost;

fn main() -> ExitCode {
    let mut count = 16u64;
    let mut drop_seq = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--help" | "-h" => {
                println!("usage: neartc-udp [--count N] [--drop-seq S]");
                return ExitCode::SUCCESS;
            }
            "--count" => {
                count = args.next().and_then(|v| v.parse().ok()).unwrap_or(count);
            }
            "--drop-seq" => {
                drop_seq = args.next().and_then(|v| v.parse().ok());
            }
            other => {
                eprintln!("unknown flag {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    match run_localhost(count, drop_seq) {
        Ok(report) => {
            println!(
                "sent={} delivered={} retransmits={} abandoned={} duplicates={}",
                report.sent,
                report.delivered,
                report.retransmits,
                report.abandoned,
                report.duplicates
            );
            if report.delivered == report.sent {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("neartc-udp: {err}");
            ExitCode::FAILURE
        }
    }
}
