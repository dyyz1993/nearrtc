//! NearRTC probe viewer: the viewer half of the Python supervisor — directory
//! pairing, worker boot and rotation, record decryption, the keyframe gate
//! and the hold indication — as a library, so a phone app runs the same Rust
//! receiver the desktop viewer runs (docs/VIDEO_USAGE_ZH.md §2).
//!
//! Platform bindings sit behind features: `android` binds through JNI for
//! the Android probe app; by default the C ABI is exposed for the iOS Swift
//! app. The transport itself is platform-neutral and `deny(unsafe_code)`.
#![deny(unsafe_code)]
pub mod pairing;
mod record;
mod supervisor;
#[cfg(feature = "android")]
mod jni;
#[cfg(not(feature = "android"))]
mod capi;

pub use supervisor::{Config, Status, Viewer};
