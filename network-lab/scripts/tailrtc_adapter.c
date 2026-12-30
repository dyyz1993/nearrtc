/* Optional benchmark bridge. Link only against a separate TailRemote checkout.
 * One controller instance per experiment. All timestamps are microseconds. */
#include "tailrtc_bwe.h"

static tailrtc_bwe_t estimator;

uint32_t start(uint32_t min, uint32_t max, uint32_t rtt) {
    tailrtc_bwe_init(&estimator, min, max);
    uint32_t target = estimator.target_bps;
    tailrtc_bwe_on_initial_rtt(&estimator, rtt / 1000.0, &target);
    return target;
}

void sent(uint16_t seq, int64_t timestamp, uint16_t size) {
    tailrtc_bwe_on_packet_sent(&estimator, seq, timestamp, size, 0);
}

uint32_t feedback(int64_t now, uint32_t rtt, const uint8_t *packet, size_t size) {
    tailrtc_bwe_on_rtt(&estimator, rtt / 1000.0, now);
    uint32_t target = 0;
    int status = tailrtc_bwe_on_twcc_feedback(&estimator, packet, size, now, &target);
    if (status < 0) return 0;
    return estimator.last_notified_bps;
}
