//! JNI bindings for the Android probe app (`nearrtc.probe.Transport`). One
//! viewer per process: the receiver owns a UDP port and the pairing loop.
//! No unsafe code — only the `no_mangle` exports, which the `unsafe_code`
//! lint counts since they bypass the linker's symbol discipline.
#![allow(unsafe_code)]
use crate::{Config, Status, Viewer};
use jni::objects::{JByteArray, JClass, JObject, JString};
use jni::sys::{jboolean, jint};
use jni::JNIEnv;
use std::io;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Duration;

static VIEWER: Mutex<Option<Viewer>> = Mutex::new(None);
static STATUS: Mutex<Option<String>> = Mutex::new(None);

fn status(text: impl Into<String>) {
    *STATUS.lock().unwrap() = Some(text.into());
}

fn text(env: &mut JNIEnv, value: JString) -> Option<String> {
    env.get_string(&value).ok().map(String::from)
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

fn start(key: Vec<u8>, directory: Option<String>, local: Option<String>) -> io::Result<bool> {
    let secret: [u8; 32] = key
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pair key must be 32 bytes"))?;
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
}

/// `start(pairKey, directory, local)`: false when a viewer runs already or
/// the config is bad; `status()` says which.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_start<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    key: JByteArray<'local>,
    directory: JString<'local>,
    local: JString<'local>,
) -> jboolean {
    let key = env.convert_byte_array(&key).map_err(io::Error::other);
    let directory = text(&mut env, directory);
    let local = text(&mut env, local);
    let outcome = match key {
        Ok(key) => start(key, directory, local),
        Err(error) => Err(error),
    };
    match outcome {
        Ok(true) => {
            status("started");
            true as jboolean
        }
        Ok(false) => {
            status("already running");
            false as jboolean
        }
        Err(error) => {
            status(format!("start failed: {error}"));
            false as jboolean
        }
    }
}

/// `setConceal(on)`: records past a gap go on to the decoder instead of
/// waiting for the keyframe; call before `start`.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_setConceal<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    on: jboolean,
) {
    crate::set_conceal(on != 0);
}

/// `poll(timeoutMs)`: the next frame as `index u32 ‖ flags u8 ‖ access unit`,
/// or null on timeout or a session change.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_poll<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    timeout_ms: jint,
) -> JObject<'local> {
    let frame = VIEWER
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|viewer| viewer.poll(Duration::from_millis(timeout_ms.max(0) as u64)));
    let Some(frame) = frame else {
        return JObject::null();
    };
    let mut bytes = Vec::with_capacity(5 + frame.unit.len());
    bytes.extend_from_slice(&frame.index.to_be_bytes());
    bytes.push(frame.flags);
    bytes.extend_from_slice(&frame.unit);
    env.byte_array_from_slice(&bytes)
        .map(JObject::from)
        .unwrap_or_else(|_| JObject::null())
}

/// `stats()`: the counters and note log as JSON.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_stats<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JObject<'local> {
    let text = VIEWER
        .lock()
        .unwrap()
        .as_ref()
        .map(Viewer::stats_json)
        .unwrap_or_else(|| "{}".into());
    env.new_string(text)
        .map(JObject::from)
        .unwrap_or_else(|_| JObject::null())
}

/// `status()`: idle / pairing / streaming, then the last message.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_status<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JObject<'local> {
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
    env.new_string(text)
        .map(JObject::from)
        .unwrap_or_else(|_| JObject::null())
}

/// `stop()`: halts the receiver and the pairing loop; the UDP port is free
/// when this returns.
#[no_mangle]
pub extern "system" fn Java_nearrtc_probe_Transport_stop(_env: JNIEnv, _class: JClass) {
    if let Some(mut viewer) = VIEWER.lock().unwrap().take() {
        viewer.stop();
    }
    status("stopped");
}
