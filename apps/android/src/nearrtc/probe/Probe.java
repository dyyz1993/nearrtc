package nearrtc.probe;

import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;

// Input-to-screen latency, the desktop viewer's Probe.swift on Android:
// click the host's probe target every so often and time from the click
// leaving this device to the frame that shows that click being presented.
// Both stamps are on this device's own clock (System.nanoTime).
//
// The host's probe window paints its surround at `level(count)` grey for
// click count mod 10, so a frame names the click it shows and the pairing
// is exact. State is guarded by `this`: the timer runs on a handler thread,
// the decoder thread reports frames, the activity reads the summary.
final class Probe {
    static double level(int count) {
        return 0.10 + 0.08 * (count % 10);
    }

    // The count a surround of this luma shows, -1 for black or white.
    static int count(double luma) {
        double steps = (luma - 0.10) / 0.08;
        int count = (int) Math.round(steps);
        if (count < 0 || count > 9 || Math.abs(steps - count) >= 0.45) {
            return -1;
        }
        return count;
    }

    private static final String TAG = "NearRTCProbe";
    private static final long MISSED_AFTER_NS = 3_000_000_000L;

    private final HandlerThread thread = new HandlerThread("neartc.probe");
    private final Handler queue;
    private final double interval;
    private final InputChannel input;
    private final ArrayDeque<long[]> pending = new ArrayDeque<>(); // {id, sentNs}
    private long[] flip; // {sequence, id, sentNs}
    private Double last;
    private int lastCount = -1;
    private Long lastPresented;
    private int id;
    private final List<Double> samples = new ArrayList<>();
    private int missed;
    private boolean started;

    Probe(double interval, InputChannel input) {
        this.interval = interval;
        this.input = input;
        thread.start();
        queue = new Handler(thread.getLooper());
    }

    // Clicks start three seconds in and then keep their pace whatever the
    // video does: a freeze must show up as slow clicks, not as a probe that
    // politely waits for the picture to come back.
    void start() {
        queue.postDelayed(this::tick, 3000);
    }

    void stop() {
        queue.post(() -> {
            synchronized (this) {
                started = false;
                missed += pending.size();
                pending.clear();
            }
        });
        thread.quitSafely();
    }

    private void tick() {
        synchronized (this) {
            started = true;
            // Clicks need a frame shown and a channel to the host.
            if (input.isReady() && lastPresented != null) {
                id++;
                long sent = System.nanoTime();
                input.send(InputChannel.button(0.5f, 0.5f, 0, true));
                queue.postDelayed(() -> input.send(InputChannel.button(0.5f, 0.5f, 0, false)), 40);
                // A click whose flip never shows up is counted, not waited for.
                pending.addLast(new long[] {id, sent});
            }
        }
        queue.postDelayed(this::tick, (long) (interval * 1000));
    }

    // The decoder thread, once the frame reached the screen: a patch in the
    // probe target's surround (an eighth of the short side right and below
    // the centre) and the time the frame was presented.
    void observe(double luma, long sequence, long presentedNs) {
        queue.post(() -> {
            synchronized (this) {
                long now = System.nanoTime();
                int count = count(luma);
                if (count >= 0) {
                    if (count != lastCount) {
                        expire(now);
                        // The frame shows click `count`: pair it with that
                        // click, and with nothing when that click is gone.
                        long[] probe = take(count);
                        if (probe != null) {
                            flip = new long[] {sequence, probe[0], probe[1]};
                        }
                    }
                } else if (last != null && Math.abs(luma - last) > 0.4) {
                    // A flip that names nothing (the synthetic source): the oldest click.
                    expire(now);
                    long[] probe = pending.pollFirst();
                    if (probe == null) {
                        missed++;
                    } else {
                        flip = new long[] {sequence, probe[0], probe[1]};
                    }
                }
                last = luma;
                lastCount = count;
                // The frame carrying the flip reached the screen.
                lastPresented = presentedNs;
                if (flip != null && flip[0] == sequence) {
                    long[] probe = flip;
                    flip = null;
                    double ms = (presentedNs - probe[2]) / 1_000_000.0;
                    samples.add(ms);
                    Log.i(TAG, String.format(Locale.ROOT, "probe {\"id\":%d,\"ms\":%.1f}", probe[1], ms));
                }
            }
        });
    }

    // A click whose flip takes this long is a stall, not a latency sample.
    private void expire(long now) {
        while (!pending.isEmpty() && now - pending.peekFirst()[1] > MISSED_AFTER_NS) {
            pending.pollFirst();
            missed++;
        }
    }

    private long[] take(int count) {
        for (Iterator<long[]> it = pending.iterator(); it.hasNext(); ) {
            long[] probe = it.next();
            if (probe[0] % 10 == count) {
                it.remove();
                return probe;
            }
        }
        return null;
    }

    // Nearest-rank percentiles, as the desktop viewer's summary.
    String summary() {
        List<Double> sorted;
        int misses;
        synchronized (this) {
            sorted = new ArrayList<>(samples);
            misses = missed;
        }
        Collections.sort(sorted);
        if (sorted.isEmpty()) {
            return "{\"n\":0,\"missed\":" + misses + "}";
        }
        return String.format(
                Locale.ROOT,
                "{\"n\":%d,\"median_ms\":%.1f,\"p95_ms\":%.1f,\"max_ms\":%.1f,\"missed\":%d}",
                sorted.size(),
                sorted.get((int) ((sorted.size() - 1) * 0.5)),
                sorted.get((int) ((sorted.size() - 1) * 0.95)),
                sorted.get(sorted.size() - 1),
                misses);
    }

    String line() {
        synchronized (this) {
            return samples.size() + " samples, " + missed + " missed, luma "
                    + (last == null ? "-" : String.format(Locale.ROOT, "%.3f", last)) + ", waiting " + pending.size();
        }
    }
}
