//! The transport of `crates/nearrtc-probe` for the iOS probe app and for any
//! host app: the viewer (pairing, the Rust receiver, decryption and the
//! keyframe gate in-process) and the sender (the worker's frame loop behind
//! plain functions), so neither side needs the worker's pipe.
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

/// The viewer without pairing: `media_key_hex` (64 hex characters) opens the
/// records, `host` is where they come from, `local` where to listen (a
/// nonzero port). The host is `nearrtc_sender_start` with the same key.
/// Same returns as `nearrtc_probe_start`; `nearrtc_probe_stop` stops it.
int32_t nearrtc_probe_start_direct(const char *media_key_hex, const char *host, const char *local);

/// 0 once the path runs, -1 when a sender runs already, -2 for a bad config
/// (`nearrtc_sender_status` says which). `local` is the port to send from
/// (`ip:0` picks one), `peer` the viewer, `media_key_hex` the session's
/// media key as 64 hex characters (the viewer's `nearrtc_probe_start_direct`
/// opens records with it), `mode` one of `replay` (the measured arm: repair
/// tail, replay history, quick records), `balanced` (chunked, with parity)
/// or `plain` (chunked, no parity). Every frame is sealed as a record before
/// it goes on the wire, as the lab's supervisor does for the worker.
int32_t nearrtc_sender_start(const char *local, const char *peer, const char *media_key_hex, const char *mode);

/// One access unit, sealed and numbered in the order pushed; 0 once sent,
/// -1 without a sender, -2 for a frame over 2 MB minus the record's 33
/// bytes, or a push after `stop`. Bit 0 of `flags` is a keyframe, bit 1 a
/// pause after it, bit 2 the delayed form of the replay arm.
int32_t nearrtc_sender_push(uint32_t flags, const uint8_t *data, uint32_t len);

/// The keyframe requests the viewer has sent so far (-1 without a sender):
/// the host compares with its last reading and makes the next push a keyframe.
int64_t nearrtc_sender_requests(void);

/// The rate the viewer last saw a packet train arrive at, in kbit/s: -1
/// without a sender, 0 before the first one. An encoder's target follows it.
int64_t nearrtc_sender_link_kbps(void);

/// Frames pushed, datagrams sent / in error / skipped per path, keyframe
/// requests and the link rate as JSON; returns the length, -2 when too small.
int64_t nearrtc_sender_stats(uint8_t *buffer, uintptr_t capacity);

/// The last message.
int64_t nearrtc_sender_status(uint8_t *buffer, uintptr_t capacity);

/// 0 when the stream sent something, 1 when nothing, -1 without a sender.
/// The path's thread ends within one read timeout and the port is free after it.
int32_t nearrtc_sender_stop(void);

#endif
