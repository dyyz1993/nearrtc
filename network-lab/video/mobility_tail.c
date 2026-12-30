/* Link only inside the lab against an external pinned TailRTC checkout. */
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include "tailrtc.h"

static tailrtc_t *session;
static atomic_int refresh;
static unsigned max_rate = 8000000;

void set_max_rate(unsigned bps) { max_rate = bps; }

static void request_key(void *unused) {
    (void)unused;
    atomic_store(&refresh, 1);
}

static void message(void *unused, const uint8_t *data, size_t size) {
    if (size == 16 && !memcmp(data, "request-keyframe", size))
        request_key(unused);
}

void stop_tail(void) {
    if (session) tailrtc_destroy(session);
    session = NULL;
}

int answer_tail(const char *offer, char *answer, size_t capacity) {
    stop_tail();
    /* The two-host bench binds the host's own address; loopback otherwise. */
    const char *addr = getenv("TAILRTC_BIND");
    if (!addr || !*addr) addr = "127.0.0.1";
    tailrtc_config_t config = {
        .on_connected = request_key,
        .on_request_keyframe = request_key,
        .on_datachannel_message = message,
        .max_bitrate_bps = max_rate,
        .min_bitrate_bps = 300000,
        .mtu = 1200
    };
    session = tailrtc_create(&config);
    if (!session || tailrtc_handle_offer(session, offer, &addr, 1, answer, capacity))
        return -1;
    return tailrtc_local_port(session);
}

int take_refresh(void) {
    return atomic_exchange(&refresh, 0);
}

int send_tail(const uint8_t *data, size_t length, uint32_t timestamp, int key) {
    if (!session) return 0;
    const tailrtc_video_frame_t frame = {
        .codec = TAILRTC_CODEC_H264, .data = data, .len = length,
        .rtp_timestamp_90khz = timestamp, .is_keyframe = key
    };
    return tailrtc_send_video_frame_ex(session, &frame);
}
