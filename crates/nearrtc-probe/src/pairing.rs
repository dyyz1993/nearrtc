//! Directory pairing: the HMAC challenge exchange of `resumption.py::query`,
//! in-process so a phone needs no Python. The directory is the only party
//! that learns both ends; it answers with the host's entry and a fresh epoch,
//! and the session's media key follows from that epoch.
use ring::hmac;
use ring::rand::SecureRandom;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

/// The directory drops a registration that takes longer (`asyncio.timeout(3)`).
const EXCHANGE: Duration = Duration::from_secs(3);
/// `!B16s4sH`: role, boot id, IPv4, port.
const ENTRY: usize = 1 + 16 + 4 + 2;

pub fn mac(secret: &[u8], purpose: &[u8], data: &[u8]) -> [u8; 32] {
    let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, secret));
    context.update(b"nearrtc/resume/v1/");
    context.update(purpose);
    context.update(data);
    context.sign().as_ref().try_into().unwrap()
}

/// `video.py::transport_secret`: the 32 bytes the worker takes as its secret.
pub fn transport_secret(media_key: &[u8]) -> [u8; 32] {
    hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, media_key),
        b"NearRTC lab transport v2",
    )
    .as_ref()
    .try_into()
    .unwrap()
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// `ring` keeps its failure reasons to itself.
fn ring_failed() -> io::Error {
    io::Error::new(io::ErrorKind::Other, "ring rejected the key or the entropy source")
}

fn pack_entry(role: u8, boot: &[u8; 16], ip: Ipv4Addr, port: u16) -> [u8; ENTRY] {
    let mut entry = [0u8; ENTRY];
    entry[0] = role;
    entry[1..17].copy_from_slice(boot);
    entry[17..21].copy_from_slice(&ip.octets());
    entry[21..].copy_from_slice(&port.to_be_bytes());
    entry
}

/// A fresh boot id: the directory hands a new epoch to a new registration,
/// so a rebooted viewer gets fresh traffic keys and sequence spaces.
pub fn boot_id() -> io::Result<[u8; 16]> {
    let mut boot = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut boot)
        .map_err(|_| ring_failed())?;
    Ok(boot)
}

/// Registers a viewer at `local` and returns the host's epoch and UDP
/// address, `None` while no host is registered. An unspecified address in
/// `local` advertises whatever address the directory connection leaves from.
pub fn query(
    secret: &[u8; 32],
    directory: SocketAddr,
    boot: &[u8; 16],
    local: &SocketAddr,
) -> io::Result<Option<([u8; 32], SocketAddr)>> {
    let mut stream = TcpStream::connect_timeout(&directory, EXCHANGE)?;
    stream.set_read_timeout(Some(EXCHANGE))?;
    stream.set_write_timeout(Some(EXCHANGE))?;
    let mut challenge = [0u8; 32];
    stream.read_exact(&mut challenge)?;
    let ip = match local.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => ip,
        _ => match stream.local_addr()?.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(_) => return Err(invalid("directory connection is not IPv4")),
        },
    };
    let mut nonce = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| ring_failed())?;
    let mut message = [0u8; 32 + ENTRY];
    message[..32].copy_from_slice(&nonce);
    message[32..].copy_from_slice(&pack_entry(0, boot, ip, local.port()));
    let mut signed = Vec::with_capacity(32 + message.len() + 32 + ENTRY);
    signed.extend_from_slice(&challenge);
    signed.extend_from_slice(&message);
    stream.write_all(&message)?;
    stream.write_all(&mac(secret, b"register", &signed))?;
    let mut answer = [0u8; 32 + ENTRY];
    stream.read_exact(&mut answer)?;
    let mut tag = [0u8; 32];
    stream.read_exact(&mut tag)?;
    signed.extend_from_slice(&answer);
    if std::env::var_os("NEARRTC_PAIRING_DEBUG").is_some() {
        let expected = mac(secret, b"answer", &signed);
        eprintln!(
            "pairing debug: signed={signed:02x?} tag={tag:02x?} expected={expected:02x?}"
        );
    }
    if hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, secret),
        &signed,
        &tag,
    )
    .is_err()
    {
        return Err(invalid("unauthenticated directory response"));
    }
    if answer.iter().all(|&byte| byte == 0) {
        return Ok(None);
    }
    let role = answer[32];
    let remote: [u8; 4] = answer[49..53].try_into().unwrap();
    let port = u16::from_be_bytes(answer[53..55].try_into().unwrap());
    if role == 0 || port == 0 {
        return Err(invalid("unexpected peer"));
    }
    let mut epoch = [0u8; 32];
    epoch.copy_from_slice(&answer[..32]);
    Ok(Some((
        epoch,
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(remote), port)),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn macs_match_the_supervisor() {
        // `hmac.digest(secret, b"nearrtc/resume/v1/register" + challenge + msg, "sha256")`
        let secret: Vec<u8> = (0..32).collect();
        let mut data = vec![1u8; 32];
        data.extend_from_slice(b"abc");
        assert_eq!(
            mac(&secret, b"register", &data).to_vec(),
            hex("2ebbe011aeba0c8302465b31de73075709a036df6bf1ddfa3b9ca4cc197b0a1e")
        );
        assert_eq!(
            transport_secret(&secret).to_vec(),
            hex("04527b7bbfcef68f8a11ca494527f3667082e67a56ebb8961f966ed8e6b35ad3")
        );
        assert_eq!(
            mac(&secret, b"media", &[7u8; 32]).to_vec(),
            hex("de8258b6a34d3bf6b476d02f604ff10efb89841b8ba89152de59dba5c8905a72")
        );
    }

    #[test]
    fn entry_is_role_boot_address_port() {
        let entry = pack_entry(
            1,
            &[9u8; 16],
            Ipv4Addr::new(192, 168, 0, 18),
            45782,
        );
        assert_eq!(entry.len(), ENTRY);
        assert_eq!(entry[0], 1);
        assert_eq!(&entry[17..21], &[192, 168, 0, 18]);
        assert_eq!(&entry[21..], &45782u16.to_be_bytes());
    }

    #[test]
    fn boots_differ() {
        assert_ne!(boot_id().unwrap(), boot_id().unwrap());
    }
}
