//! NearRTC probe viewer: the viewer half of the Python supervisor — directory
//! pairing, worker boot and rotation, record decryption, the keyframe gate
//! and the hold indication — as a library, so a phone app runs the same Rust
//! receiver the desktop viewer runs (docs/VIDEO_USAGE_ZH.md §2).
//!
//! Platform bindings sit behind features: `android` binds through JNI for
//! the Android probe app; by default the C ABI is exposed for the iOS Swift
//! app. The transport itself is platform-neutral and `deny(unsafe_code)`.
#![deny(unsafe_code)]
#[cfg(not(feature = "android"))]
mod capi;
#[cfg(feature = "android")]
mod jni;
pub mod pairing;
mod record;
mod supervisor;

pub use supervisor::{Config, Direct, Status, Viewer};

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the record gate lets records past a gap through to the decoder
/// (`record::Decrypt`); set by the platform before `start`.
static CONCEAL: AtomicBool = AtomicBool::new(false);

pub fn set_conceal(on: bool) {
    CONCEAL.store(on, Ordering::Release);
}

pub fn conceal() -> bool {
    CONCEAL.load(Ordering::Acquire)
}
