/* Bridge the external checkout's Linux software encoder to the video lab.
 * The library owns the packet only during the callback. One context per run.
 */
#include "tr_encoder.h"
#include <string.h>

extern void *tr_sw_create(const tr_encoder_cfg_t *, tr_packet_cb, void *);
extern int tr_sw_encode(void *, const tr_frame_t *, bool);
extern const char *tr_sw_backend_name(const void *);
extern void tr_sw_destroy(void *);

static void *context;
static uint8_t *destination;
static size_t capacity, produced;
static bool key;

static void collect(const tr_encoded_pkt_t *p, void *unused) {
    (void)unused;
    if (p->size > capacity || produced != 0) {
        produced = SIZE_MAX;
        return;
    }
    memcpy(destination, p->data, p->size);
    produced = p->size;
    key = p->is_keyframe;
}

const char *start_encoder(unsigned rate) {
    const tr_encoder_cfg_t cfg = {
        .codec = TR_CODEC_H264, .width = 1920, .height = 1080,
        .fps = 30, .bitrate_bps = rate, .h264_profile_idc = 100,
    };
    context = tr_sw_create(&cfg, collect, NULL);
    return context ? tr_sw_backend_name(context) : NULL;
}

int encode_nv12(const uint8_t *nv12, int tick, int request, uint8_t *out, size_t cap) {
    const tr_frame_t frame = {
        .width = 1920, .height = 1080, .stride = 1920,
        .drm_format = TR_DRM_FORMAT_NV12, .shm_data = nv12,
        .shm_size = 1920 * 1080 * 3 / 2, .pts_us = (int64_t)tick * 1000000 / 30,
    };
    destination = out;
    capacity = cap;
    produced = 0;
    if (!context || tr_sw_encode(context, &frame, request || tick == 0) != 0 ||
        produced == 0 || produced > cap) return 0;
    return key ? (int)produced : -(int)produced;
}

void close_encoder(void) {
    if (context) tr_sw_destroy(context);
    context = NULL;
}
