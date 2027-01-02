//! Lab transport for encrypted H.264 access units. The first 32 stdin bytes
//! supply a fresh per-session transport secret on both ends.
//! The transport lives in `nearrtc_netlab::video`; this binary only wires
//! it to argv and stdio for the Python supervisor.
use nearrtc_netlab::video::{self, check, lab, receive::receive, send::send, Path};
use std::io::{self, Read};
use std::net::{SocketAddr, UdpSocket};

/// The worker's contract with the Python supervisor: `ready` and progress
/// lines on stderr, frames on stdout.
struct Stdio;
impl video::Events for Stdio {
    fn ready(&mut self) {
        eprintln!("ready");
    }
    fn note(&mut self, message: &str) {
        eprintln!("{message}");
    }
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut role = args.next().unwrap_or_default();
    let count = args.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let endpoints: Vec<SocketAddr> = args
        .map(|s| s.parse())
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    check((1..=1_000_000).contains(&count) && matches!(endpoints.len(), 2 | 4))?;
    lab();
    let mut secret = [0u8; 32];
    io::stdin().read_exact(&mut secret)?;
    let managed = role == "recv-managed";
    if managed {
        role = "recv".into();
    }
    let mut sockets = Vec::new();
    for pair in endpoints.as_chunks::<2>().0 {
        let socket = UdpSocket::bind(pair[0])?;
        if role == "recv" {
            // A large IDR may be several hundred datagrams. Allow for skb
            // overhead and a scheduling pause without changing host sysctls.
            let options = socket2::SockRef::from(&socket);
            options.set_recv_buffer_size(2 * 1024 * 1024)?;
            eprintln!("udp_rcvbuf={}", options.recv_buffer_size()?);
        }
        sockets.push(Path::new(
            socket,
            pair[1],
            &secret,
            sockets.len() as u8,
            role != "recv",
        )?);
    }
    let replay = role == "protect-replay";
    let quick = role == "protect-quick" || replay;
    if role == "protect-auto" || quick {
        check(sockets.len() == 1)?;
        sockets[0].enable_repair();
        if replay {
            sockets[0].enable_replay();
        }
        role = "protect-balanced".into();
    }
    if managed {
        if lab().conceal {
            for path in &sockets {
                path.set_conceal(true);
            }
        }
        let paths = sockets.clone();
        // EOF still terminates the transport on a supervisor crash.
        std::thread::spawn(move || {
            let mut input = io::stdin().lock();
            let mut id = [0; 4];
            while input.read_exact(&mut id).is_ok() {
                for path in &paths {
                    path.set_hold(u32::from_be_bytes(id));
                }
            }
            std::process::exit(0);
        });
    }
    match role.as_str() {
        "recv" => {
            let stats = receive(sockets, count, io::stdout().lock(), &mut Stdio)?;
            eprintln!(
                "received_packets={:?} complete_frames={} missing={} duplicate_or_stale={} srtt_ms={}",
                stats.packets,
                stats.completed,
                stats.missing,
                stats.duplicates,
                stats.srtt.as_millis()
            );
            check(stats.completed > 0)
        }
        "stripe" | "mirror" | "protect" | "protect-light" | "protect-balanced" => send(
            &sockets,
            count,
            role == "mirror",
            matches!(
                role.as_str(),
                "protect" | "protect-light" | "protect-balanced"
            ),
            matches!(role.as_str(), "protect-light" | "protect-balanced"),
            role == "protect-balanced",
            quick,
            &mut io::stdin().lock(),
        ),
        _ => check(false),
    }
}
