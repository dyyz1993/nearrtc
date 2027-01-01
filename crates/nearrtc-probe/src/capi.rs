//! C ABI for the iOS probe app's Swift bridge: the same viewer behind plain
//! functions, and the sender behind the same kind of functions so a host app
//! embeds the transport without the worker's pipe. This module holds the
//! crate's only `unsafe`: reading the caller's pointers and writing its
//! buffers. Nothing here dereferences a pointer the caller did not just pass
//! in.
#![allow(unsafe_code)]
use crate::{Config, Status, Viewer};
use nearrtc_netlab::video::send::{self, Sender};
use nearrtc_netlab::video::Path;
use std::ffi::{c_char, CStr};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static VIEWER: Mutex<Option<Viewer>> = Mutex::new(None);
static STATUS: Mutex<Option<String>> = Mutex::new(None);
static SENDER: Mutex<Option<Sender>> = Mutex::new(None);

const NO_VIEWER: i64 = -1;
const TOO_SMALL: i64 = -2;
const BAD_CONFIG: i32 = -2;
const RUNNING: i32 = -1;
const NO_SENDER: i32 = -1;
const BAD_FRAME: i32 = -2;
const NOTHING_SENT: i32 = 1;

fn status(text: impl Into<String>) {
    *STATUS.lock().unwrap() = Some(text.into());
}

unsafe fn text(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller keeps the C string alive for the call.
    unsafe { CStr::from_ptr(pointer) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

fn parse(text: Option<String>, what: &str) -> io::Result<SocketAddr> {
    text.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing {what}")))?
        .parse()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{what} must be ip:port"),
            )
        })
}

/// The 32-byte session secret from its 64 hex characters.
fn secret(hex: Option<String>, what: &str) -> io::Result<[u8; 32]> {
    let hex =
        hex.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing {what}")))?;
    let bytes = (0..32)
        .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2).unwrap_or(""), 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{what} must be 64 hex characters"),
            )
        })?;
    Ok(bytes.try_into().unwrap())
}

/// Copies `text` into `buffer` and returns its length; `TOO_SMALL` leaves
/// the needed length in `needed` when the caller passed one.
unsafe fn copy_out(text: &str, buffer: *mut u8, capacity: usize, needed: *mut usize) -> i64 {
    let bytes = text.as_bytes();
    if (capacity as usize) < bytes.len() + 1 {
        if !needed.is_null() {
            // SAFETY: the caller keeps `needed` writable for the call.
            unsafe { *needed = bytes.len() + 1 };
        }
        return TOO_SMALL;
    }
    // SAFETY: `capacity` bytes of `buffer` are the caller's to give.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        buffer.add(bytes.len()).write(0);
    }
    bytes.len() as i64
}

/// `nearrtc_probe_start(pair_key_hex, directory, local)`: 0 once pairing
/// runs, -1 when a viewer runs already, -2 for a bad config (the reason is
/// in `nearrtc_probe_status`). The pair key is 64 hex characters.
#[no_mangle]
pub extern "C" fn nearrtc_probe_start(
    pair_key_hex: *const c_char,
    directory: *const c_char,
    local: *const c_char,
) -> i32 {
    let (key, directory, local) = unsafe { (text(pair_key_hex), text(directory), text(local)) };
    let result = (|| -> io::Result<bool> {
        let secret = secret(key, "pair key")?;
        let directory = parse(directory, "directory")?;
        let local = parse(local, "local")?;
        let mut slot = VIEWER.lock().unwrap();
        if slot.is_some() {
            return Ok(false);
        }
        *slot = Some(Viewer::start(Config {
            secret,
            directory,
            local,
        })?);
        Ok(true)
    })();
    match result {
        Ok(true) => {
            status("started");
            0
        }
        Ok(false) => {
            status("already running");
            RUNNING
        }
        Err(error) => {
            status(format!("start failed: {error}"));
            BAD_CONFIG
        }
    }
}

/// `nearrtc_probe_set_conceal(on)`: records past a gap go on to the decoder
/// instead of waiting for the keyframe; call before `nearrtc_probe_start`.
#[no_mangle]
pub extern "C" fn nearrtc_probe_set_conceal(on: i32) {
    crate::set_conceal(on != 0);
}

/// `nearrtc_probe_poll(buffer, capacity, timeout_ms)`: copies the next frame
/// (`index u32 ‖ flags u8 ‖ access unit`) into `buffer` and returns its
/// length; 0 on timeout or a session change, -1 without a viewer, -2 when
/// the buffer is too small.
#[no_mangle]
pub extern "C" fn nearrtc_probe_poll(buffer: *mut u8, capacity: usize, timeout_ms: i32) -> i64 {
    let frame = VIEWER
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|viewer| viewer.poll(Duration::from_millis(timeout_ms.max(0) as u64)));
    let Some(frame) = frame else {
        return if VIEWER.lock().unwrap().is_none() {
            NO_VIEWER
        } else {
            0
        };
    };
    let mut bytes = Vec::with_capacity(5 + frame.unit.len());
    bytes.extend_from_slice(&frame.index.to_be_bytes());
    bytes.push(frame.flags);
    bytes.extend_from_slice(&frame.unit);
    if capacity < bytes.len() {
        return TOO_SMALL;
    }
    // SAFETY: `capacity` bytes of `buffer` are the caller's to write.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
    }
    bytes.len() as i64
}

/// `nearrtc_probe_stats(buffer, capacity)`: the counters and note log as JSON.
#[no_mangle]
pub extern "C" fn nearrtc_probe_stats(buffer: *mut u8, capacity: usize) -> i64 {
    let text = VIEWER
        .lock()
        .unwrap()
        .as_ref()
        .map(Viewer::stats_json)
        .unwrap_or_else(|| "{}".into());
    unsafe { copy_out(&text, buffer, capacity, std::ptr::null_mut()) }
}

/// `nearrtc_probe_status(buffer, capacity)`: idle / pairing / streaming, then
/// the last message.
#[no_mangle]
pub extern "C" fn nearrtc_probe_status(buffer: *mut u8, capacity: usize) -> i64 {
    let state = VIEWER
        .lock()
        .unwrap()
        .as_ref()
        .map(|viewer| match viewer.status() {
            Status::Idle => "idle",
            Status::Pairing => "pairing",
            Status::Streaming => "streaming",
        })
        .unwrap_or("idle")
        .to_owned();
    let text = match STATUS.lock().unwrap().clone() {
        Some(message) => format!("{state}: {message}"),
        None => state,
    };
    unsafe { copy_out(&text, buffer, capacity, std::ptr::null_mut()) }
}

/// `nearrtc_probe_stop()`: halts the receiver and the pairing loop; the UDP
/// port is free when this returns.
#[no_mangle]
pub extern "C" fn nearrtc_probe_stop() {
    if let Some(mut viewer) = VIEWER.lock().unwrap().take() {
        viewer.stop();
    }
    status("stopped");
}

fn sender_status(text: impl Into<String>) {
    *STATUS.lock().unwrap() = Some(text.into());
}

// One path with the worker's arms: `replay` is the rd-bench arm (repair
// tail, replay history, the quick records), `balanced` the chunked arm with
// parity, `plain` chunks without parity. Keyframe requests are counted, not
// written to stdout.
fn start_sender(
    secret: [u8; 32],
    local: SocketAddr,
    peer: SocketAddr,
    mode: &str,
) -> io::Result<Sender> {
    let path = Path::new(UdpSocket::bind(local)?, peer, &secret, 0, true)?;
    let paths: Vec<Arc<Path>> = vec![Arc::clone(&path)];
    match mode {
        "replay" => {
            path.enable_repair();
            path.enable_replay();
            path.set_output(Box::new(io::sink()));
            Ok(Sender::new(&paths, 0, false, true, true, true, true))
        }
        "balanced" => Ok(Sender::new(&paths, 0, false, true, true, true, false)),
        "plain" => Ok(Sender::new(&paths, 0, false, false, false, false, false)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mode must be replay, balanced or plain",
        )),
    }
}

/// `nearrtc_sender_start(local, peer, pair_key_hex, mode)`: 0 once the path
/// runs, -1 when a sender runs already, -2 for a bad config (the reason is
/// in `nearrtc_sender_status`). `local` is the port to send from (`ip:0`
/// picks one), `peer` the viewer, `pair_key_hex` the session secret as 64
/// hex characters, `mode` `replay`, `balanced` or `plain`.
#[no_mangle]
pub extern "C" fn nearrtc_sender_start(
    local: *const c_char,
    peer: *const c_char,
    pair_key_hex: *const c_char,
    mode: *const c_char,
) -> i32 {
    let (local, peer, key, mode) =
        unsafe { (text(local), text(peer), text(pair_key_hex), text(mode)) };
    let result = (|| -> io::Result<bool> {
        let secret = secret(key, "pair key")?;
        let local = parse(local, "local")?;
        let peer = parse(peer, "peer")?;
        let mode = mode.unwrap_or_else(|| "replay".into());
        let mut slot = SENDER.lock().unwrap();
        if slot.is_some() {
            return Ok(false);
        }
        *slot = Some(start_sender(secret, local, peer, &mode)?);
        Ok(true)
    })();
    match result {
        Ok(true) => {
            sender_status("started");
            0
        }
        Ok(false) => {
            sender_status("already running");
            RUNNING
        }
        Err(error) => {
            sender_status(format!("start failed: {error}"));
            BAD_CONFIG
        }
    }
}

/// `nearrtc_sender_push(flags, data, len)`: one access unit, numbered in the
/// order pushed. Bit 0 of `flags` is a keyframe, bit 1 a pause after it,
/// bit 2 the delayed form of the replay arm. 0 once sent, -1 without a
/// sender, -2 for a frame that is not 1..=2 MB or a push after `stop`.
#[no_mangle]
pub extern "C" fn nearrtc_sender_push(flags: u32, data: *const u8, len: u32) -> i32 {
    if data.is_null() {
        return BAD_FRAME;
    }
    // SAFETY: `len` bytes of `data` are the caller's for the call.
    let frame = unsafe { std::slice::from_raw_parts(data, len as usize) };
    let bit = |mask: u32, flag: u32| if flags & mask != 0 { flag } else { 0 };
    let raw = len | bit(1, send::INDEPENDENT) | bit(2, send::PAUSE) | bit(4, send::DELAYED);
    let mut slot = SENDER.lock().unwrap();
    let Some(sender) = slot.as_mut() else {
        return NO_SENDER;
    };
    match sender.push(raw, frame) {
        Ok(()) => 0,
        Err(_) => BAD_FRAME,
    }
}

/// `nearrtc_sender_requests()`: the keyframe requests the viewer has sent so
/// far, -1 without a sender. The host compares with its last reading and
/// produces a keyframe for the next push.
#[no_mangle]
pub extern "C" fn nearrtc_sender_requests() -> i64 {
    SENDER
        .lock()
        .unwrap()
        .as_ref()
        .map(|sender| sender.refreshes() as i64)
        .unwrap_or(NO_SENDER as i64)
}

/// `nearrtc_sender_link_kbps()`: the rate the viewer last saw a packet train
/// arrive at, -1 without a sender and 0 before the first one — what an
/// encoder's target follows.
#[no_mangle]
pub extern "C" fn nearrtc_sender_link_kbps() -> i64 {
    SENDER
        .lock()
        .unwrap()
        .as_ref()
        .map(|sender| sender.link_kbps() as i64)
        .unwrap_or(NO_SENDER as i64)
}

/// `nearrtc_sender_stats(buffer, capacity)`: frames pushed, datagrams sent /
/// in error / skipped per path, keyframe requests and the link rate as JSON.
#[no_mangle]
pub extern "C" fn nearrtc_sender_stats(buffer: *mut u8, capacity: usize) -> i64 {
    let text = SENDER
        .lock()
        .unwrap()
        .as_ref()
        .map(|sender| {
            format!(
                "{{\"pushed\":{},\"sent\":{:?},\"errors\":{:?},\"skipped\":{:?},\"requests\":{},\"link_kbps\":{}}}",
                sender.pushed(),
                sender.sent(),
                sender.errors(),
                sender.skipped(),
                sender.refreshes(),
                sender.link_kbps()
            )
        })
        .unwrap_or_else(|| "{}".into());
    unsafe { copy_out(&text, buffer, capacity, std::ptr::null_mut()) }
}

/// `nearrtc_sender_status(buffer, capacity)`: the last message.
#[no_mangle]
pub extern "C" fn nearrtc_sender_status(buffer: *mut u8, capacity: usize) -> i64 {
    let text = STATUS
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| "idle".into());
    unsafe { copy_out(&text, buffer, capacity, std::ptr::null_mut()) }
}

/// `nearrtc_sender_stop()`: 0 when the stream sent something, 1 when nothing,
/// -1 without a sender. The path's thread ends within one read timeout and
/// the port is free after that.
#[no_mangle]
pub extern "C" fn nearrtc_sender_stop() -> i32 {
    let ended = SENDER
        .lock()
        .unwrap()
        .take()
        .map(|mut sender| sender.finish());
    match ended {
        None => NO_SENDER,
        Some(Ok(())) => {
            sender_status("stopped");
            0
        }
        Some(Err(_)) => {
            sender_status("stopped: nothing was sent");
            NOTHING_SENT
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn the_sender_api_takes_frames_and_reports_until_stopped() {
        let (local, peer) = (
            CString::new("127.0.0.1:0").unwrap(),
            CString::new("127.0.0.1:9").unwrap(),
        );
        let (key, mode) = (
            CString::new("00".repeat(32)).unwrap(),
            CString::new("replay").unwrap(),
        );
        assert_eq!(
            nearrtc_sender_start(local.as_ptr(), peer.as_ptr(), key.as_ptr(), mode.as_ptr()),
            0
        );
        assert_eq!(
            nearrtc_sender_start(local.as_ptr(), peer.as_ptr(), key.as_ptr(), mode.as_ptr()),
            RUNNING
        );
        // A keyframe of three shards, then a null pointer is not a frame.
        let frame = [7u8; 3000];
        assert_eq!(
            nearrtc_sender_push(1, frame.as_ptr(), frame.len() as u32),
            0
        );
        assert_eq!(nearrtc_sender_push(0, std::ptr::null(), 10), BAD_FRAME);
        let mut stats = [0u8; 256];
        let len = nearrtc_sender_stats(stats.as_mut_ptr(), stats.len());
        let text = std::str::from_utf8(&stats[..len as usize]).unwrap();
        assert!(text.contains("\"pushed\":1"), "{text}");
        let sent: u64 = text
            .split("\"sent\":[")
            .nth(1)
            .unwrap()
            .split(']')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        // Three shards and at least their light parity.
        assert!(sent >= 3, "{text}");
        assert!(nearrtc_sender_requests() >= 0);
        assert!(nearrtc_sender_link_kbps() >= 0);
        assert_eq!(nearrtc_sender_stop(), 0);
        assert_eq!(nearrtc_sender_stop(), NO_SENDER);
        assert_eq!(nearrtc_sender_push(0, frame.as_ptr(), 3), NO_SENDER);
        assert_eq!(nearrtc_sender_requests(), NO_SENDER as i64);
    }
}
