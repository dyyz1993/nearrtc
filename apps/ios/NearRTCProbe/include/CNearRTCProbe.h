//! The viewer transport of `crates/nearrtc-probe` for the iOS probe app:
//! pairing, the Rust receiver, decryption and the keyframe gate in-process.
#ifndef CNearRTCProbe_h
#define CNearRTCProbe_h

#include <stdint.h>

/// 0 once pairing runs, -1 when a viewer runs already, -2 for a bad config
/// (`nearrtc_probe_status` says which). `pair_key_hex`: 64 hex characters.
int32_t nearrtc_probe_start(const char *pair_key_hex, const char *directory, const char *local);

/// Records past a gap go on to the decoder instead of waiting for the
/// keyframe, and a missing record is given up after 120 ms; before `start`.
void nearrtc_probe_set_conceal(int32_t on);

/// Copies the next frame (`index u32 ‖ flags u8 ‖ access unit`) into `buffer`
/// and returns its length; 0 on timeout or a session change, -1 without a
/// viewer, -2 when the buffer is too small.
int64_t nearrtc_probe_poll(uint8_t *buffer, uintptr_t capacity, int32_t timeout_ms);

/// The counters and note log as JSON; returns the length, -2 when too small.
int64_t nearrtc_probe_stats(uint8_t *buffer, uintptr_t capacity);

/// idle / pairing / streaming, then the last message.
int64_t nearrtc_probe_status(uint8_t *buffer, uintptr_t capacity);

/// Halts the receiver and the pairing loop.
void nearrtc_probe_stop(void);

#endif
