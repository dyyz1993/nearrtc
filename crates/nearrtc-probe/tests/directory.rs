//! Against a live directory: with `NEARRTC_TEST_DIRECTORY=ip:port` and the
//! hex `NEARRTC_PAIR_KEY` in the environment, a viewer's registration must
//! come back authenticated. Without the variable the test only checks that an
//! unreachable directory is an error, never a false answer.
use std::net::SocketAddr;

fn secret() -> [u8; 32] {
    let key = std::env::var("NEARRTC_PAIR_KEY").expect("hex pairing key");
    (0..32)
        .map(|i| u8::from_str_radix(&key[i * 2..i * 2 + 2], 16).unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

#[test]
fn a_viewer_registers_against_a_live_directory() {
    let Ok(address) = std::env::var("NEARRTC_TEST_DIRECTORY") else {
        return;
    };
    let directory: SocketAddr = address.parse().unwrap();
    let local: SocketAddr = "0.0.0.0:45781".parse().unwrap();
    let answer = nearrtc_probe::pairing::query(&secret(), directory, &[7u8; 16], &local);
    eprintln!("query: {answer:?}");
    let pair = answer.expect("the directory must authenticate its answer");
    if let Some((epoch, peer)) = pair {
        eprintln!("host {peer}, epoch {:02x?}", &epoch[..4]);
    }
}

#[test]
fn a_closed_port_is_an_error_not_an_answer() {
    let error = nearrtc_probe::pairing::query(
        &[1u8; 32],
        "127.0.0.1:1".parse().unwrap(),
        &[7u8; 16],
        &"127.0.0.1:45781".parse().unwrap(),
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
}
