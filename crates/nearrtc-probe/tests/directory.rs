//! The pairing exchange against a directory: an in-process one written with
//! the same `mac` as the supervisor, always; and, with
//! `NEARRTC_TEST_DIRECTORY=ip:port` plus the hex `NEARRTC_PAIR_KEY`, a live
//! Python directory. An unreachable directory must be an error, never an answer.
use nearrtc_probe::pairing::mac;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::thread;

fn secret() -> [u8; 32] {
    let key = std::env::var("NEARRTC_PAIR_KEY").expect("hex pairing key");
    (0..32)
        .map(|i| u8::from_str_radix(&key[i * 2..i * 2 + 2], 16).unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

/// One registration, answered the way `resumption.py::Directory.handle` does.
fn mock_directory(secret: [u8; 32], answer: Vec<u8>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let challenge = [3u8; 32];
        stream.write_all(&challenge).unwrap();
        let mut message = [0u8; 32 + 23];
        stream.read_exact(&mut message).unwrap();
        let mut tag = [0u8; 32];
        stream.read_exact(&mut tag).unwrap();
        if tag
            != mac(
                &secret,
                b"register",
                &[challenge.as_slice(), &message].concat(),
            )
        {
            return;
        }
        let proof = mac(
            &secret,
            b"answer",
            &[challenge.as_slice(), &message, &answer].concat(),
        );
        stream.write_all(&answer).unwrap();
        stream.write_all(&proof).unwrap();
    });
    address
}

#[test]
fn the_directory_answer_authenticates_with_the_registered_key() {
    let secret = [9u8; 32];
    let local: SocketAddr = "127.0.0.1:45781".parse().unwrap();
    let answer: Vec<u8> = [5u8; 32]
        .into_iter()
        .chain([1u8])
        .chain([2u8; 16])
        .chain([10, 0, 0, 9])
        .chain(45782u16.to_be_bytes())
        .collect();
    let directory = mock_directory(secret, answer.clone());
    let pair = nearrtc_probe::pairing::query(&secret, directory, &[7u8; 16], &local)
        .unwrap()
        .expect("a host is registered");
    assert_eq!(pair.0, [5u8; 32]);
    assert_eq!(pair.1, "10.0.0.9:45782".parse::<SocketAddr>().unwrap());
    // No host: the all-zero answer is still authenticated, and reads as None.
    let directory = mock_directory([9u8; 32], vec![0u8; 32 + 23]);
    assert!(
        nearrtc_probe::pairing::query(&secret, directory, &[7u8; 16], &local)
            .unwrap()
            .is_none()
    );
    // A directory with another key drops the registration without a word:
    // an error, never an answer.
    let directory = mock_directory([8u8; 32], answer);
    assert!(nearrtc_probe::pairing::query(&secret, directory, &[7u8; 16], &local).is_err());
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
