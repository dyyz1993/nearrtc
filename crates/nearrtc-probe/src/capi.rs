//! C ABI for the iOS probe app's Swift bridge: the same viewer behind plain
//! functions. This module holds the crate's only `unsafe`: reading the
//! caller's pointers and writing its buffers. Nothing here dereferences a
//! pointer the caller did not just pass in.
#![allow(unsafe_code)]
use crate::{Config, Status, Viewer};
use std::ffi::{c_char, CStr};
use std::io;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Duration;

static VIEWER: Mutex<Option<Viewer>> = Mutex::new(None);
static STATUS: Mutex<Option<String>> = Mutex::new(None);

const NO_VIEWER: i64 = -1;
const TOO_SMALL: i64 = -2;
const BAD_CONFIG: i32 = -2;
const RUNNING: i32 = -1;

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
        let hex =
            key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing pair key"))?;
        let secret: [u8; 32] = (0..32)
            .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2).unwrap_or(""), 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "pair key must be 64 hex characters",
                )
            })?
            .try_into()
            .unwrap();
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
