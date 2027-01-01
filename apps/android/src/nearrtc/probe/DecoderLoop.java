package nearrtc.probe;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.view.PixelCopy;
import android.view.SurfaceView;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

// MediaCodec decodes each access unit straight to the SurfaceView. Once a
// frame is let go to the screen, the probe's patch is read back with
// PixelCopy — the Android stand-in for the desktop viewer reading the pixel
// buffer before presentation. The readback never holds up the decoder: one
// copy is in flight at most, and when it lands it speaks for the newest
// frame let go. Runs on its own thread; the copies land on another.
final class DecoderLoop implements Runnable {
    private static final String TAG = "NearRTCProbe";
    private static final Pattern SESSIONS = Pattern.compile("\"sessions\":(\\d+)");

    private final SurfaceView view;
    private final Config config;
    private final Probe probe;
    private final HandlerThread renderThread = new HandlerThread("neartc.render");
    private final Handler renderHandler;
    // sequence → System.nanoTime at which MediaCodec rendered that frame
    private final Map<Long, Long> rendered = new HashMap<>();
    // sequence → System.nanoTime at which the frame left the transport
    private final Map<Long, Long> arrived = new HashMap<>();
    // sequence → System.nanoTime at which the decoder handed the frame out
    private final Map<Long, Long> decoded = new HashMap<>();
    private final Object sampling = new Object();
    // the newest frame let go to the screen; guarded by sampling
    private long latestSequence = -1;
    private boolean copyInFlight;
    private volatile boolean running = true;
    private MediaCodec codec;
    private final MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
    private int frames;
    private int copies;
    private int stamped;
    private int fallbacks;
    private int slowCopies;
    private int spsRewritten;
    private double lastLuma = -1;
    private String error;

    DecoderLoop(SurfaceView view, Config config, Probe probe) {
        this.view = view;
        this.config = config;
        this.probe = probe;
        renderThread.start();
        renderHandler = new Handler(renderThread.getLooper());
    }

    void stop() {
        running = false;
        renderThread.quitSafely();
    }

    String error() {
        return error;
    }

    String line() {
        return frames + " shown, " + copies + " copies (" + stamped + " with a render stamp, "
                + slowCopies + " slow, " + fallbacks + " copy failures), " + spsRewritten + " sps rewritten"
                + (config.paceMs > 0 ? ", " + paced + " paced" : "") + ", luma "
                + (lastLuma < 0 ? "-" : String.format(Locale.ROOT, "%.3f", lastLuma));
    }

    @Override
    public void run() {
        try {
            decode();
        } catch (IOException | RuntimeException failure) {
            // The surface is already gone when the activity closes; the
            // codec's complaint about that is not a failure.
            if (running) {
                error = String.valueOf(failure);
                Log.e(TAG, "decoder failed: " + error, failure);
            } else {
                Log.i(TAG, "decoder stopped: " + failure);
            }
        }
    }

    private void decode() throws IOException {
        codec = MediaCodec.createDecoderByType("video/avc");
        if (!config.lowLatency || !configureLowLatency()) {
            codec.configure(MediaFormat.createVideoFormat("video/avc", config.width, config.height), view.getHolder().getSurface(), null, 0);
        }
        codec.setOnFrameRenderedListener(
                (encoder, presentationTimeUs, nanoTimestamp) -> {
                    synchronized (rendered) {
                        rendered.put(presentationTimeUs, nanoTimestamp);
                    }
                },
                renderHandler);
        codec.start();
        long sequence = 0;
        int sessions = -1;
        try {
            while (running) {
                byte[] frame = Transport.poll(250);
                if (frame == null) {
                    // A new session brings a new decoder chain: start it clean.
                    int now = sessions();
                    if (sessions >= 0 && now != sessions) {
                        codec.flush();
                        Log.i(TAG, "session " + now + ": decoder flushed");
                    }
                    sessions = now;
                    drain();
                    continue;
                }
                int unit = frame.length - 5;
                long leftTransport = System.nanoTime();
                if (sequence == 0) {
                    // The headers ride in the first keyframe: the SPS says how
                    // many frames a decoder may buffer, worth seeing in the log.
                    Log.i(TAG, "first frame " + frame.length + " bytes: " + hex(frame, 5, 96));
                }
                if (config.spsVui) {
                    frame = withVui(frame);
                    unit = frame.length - 5;
                }
                // The stream is AVCC (4-byte length prefixes) because VideoToolbox
                // takes that; MediaCodec's AVC decoder wants Annex B start codes.
                // Both are four bytes, so the prefixes turn into start codes in place.
                for (int at = 5; at + 4 <= 5 + unit; ) {
                    int length = ((frame[at] & 0xff) << 24) | ((frame[at + 1] & 0xff) << 16) | ((frame[at + 2] & 0xff) << 8) | (frame[at + 3] & 0xff);
                    if (length <= 0 || at + 4 + length > 5 + unit) {
                        break;
                    }
                    frame[at] = 0;
                    frame[at + 1] = 0;
                    frame[at + 2] = 0;
                    frame[at + 3] = 1;
                    at += 4 + length;
                }
                int input = codec.dequeueInputBuffer(100_000);
                if (input < 0) {
                    drain();
                    continue;
                }
                ByteBuffer buffer = codec.getInputBuffer(input);
                buffer.clear();
                buffer.put(frame, 5, unit);
                boolean keyframe = (frame[4] & 1) != 0;
                codec.queueInputBuffer(input, 0, unit, sequence, keyframe ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
                synchronized (arrived) {
                    arrived.put(sequence, leftTransport);
                }
                sequence++;
                drain();
            }
        } finally {
            try {
                codec.stop();
            } finally {
                codec.release();
            }
        }
    }

    private int sessions() {
        Matcher matcher = SESSIONS.matcher(Transport.stats());
        return matcher.find() ? Integer.parseInt(matcher.group(1)) : -1;
    }

    // Every SPS in the access unit gets the bitstream restriction (Sps),
    // for decoders that buffer frames while the SPS is silent about it.
    private byte[] withVui(byte[] frame) {
        int unit = frame.length - 5;
        ByteArrayOutputStream out = null;
        int copied = 5;
        for (int at = 5; at + 4 <= 5 + unit; ) {
            int length = ((frame[at] & 0xff) << 24) | ((frame[at + 1] & 0xff) << 16) | ((frame[at + 2] & 0xff) << 8) | (frame[at + 3] & 0xff);
            if (length <= 0 || at + 4 + length > 5 + unit) {
                break;
            }
            if ((frame[at + 4] & 0x1f) == 7) {
                byte[] fixed = Sps.lowLatency(Arrays.copyOfRange(frame, at + 4, at + 4 + length));
                if (fixed != null) {
                    if (out == null) {
                        out = new ByteArrayOutputStream(frame.length + 16);
                    }
                    out.write(frame, 0, copied);
                    out.write((fixed.length >>> 24) & 0xff);
                    out.write((fixed.length >>> 16) & 0xff);
                    out.write((fixed.length >>> 8) & 0xff);
                    out.write(fixed.length & 0xff);
                    out.write(fixed, 0, fixed.length);
                    copied = at + 4 + length;
                    spsRewritten++;
                    if (spsRewritten == 1) {
                        Log.i(TAG, "sps rewritten with bitstream_restriction: " + hex(fixed, 0, 32));
                    }
                }
            }
            at += 4 + length;
        }
        if (out == null) {
            return frame;
        }
        out.write(frame, copied, frame.length - copied);
        return out.toByteArray();
    }

    // What Android 10 has instead of KEY_LOW_LATENCY (API 30): the realtime
    // priority and operating rate every decoder knows, and Qualcomm's
    // low-latency switch for its own. Decoders differ in what they take, so
    // the keys are offered from most to least and the first set that
    // configures wins; the choice goes into the log.
    private boolean configureLowLatency() {
        String[][] ladders = {
            {"vendor.qti-ext-dec-low-latency.enable", "priority", "operating-rate"},
            {"priority", "operating-rate"},
            {"vendor.qti-ext-dec-low-latency.enable"},
        };
        for (String[] keys : ladders) {
            MediaFormat format = MediaFormat.createVideoFormat("video/avc", config.width, config.height);
            for (String key : keys) {
                switch (key) {
                    case "priority":
                        format.setInteger(MediaFormat.KEY_PRIORITY, 0);
                        break;
                    case "operating-rate":
                        format.setInteger(MediaFormat.KEY_OPERATING_RATE, 60);
                        break;
                    default:
                        format.setInteger(key, 1);
                        break;
                }
            }
            try {
                codec.configure(format, view.getHolder().getSurface(), null, 0);
                Log.i(TAG, "decoder low-latency keys: " + String.join("+", keys));
                return true;
            } catch (IllegalArgumentException | IllegalStateException refused) {
                Log.i(TAG, "decoder refused " + String.join("+", keys) + ": " + refused);
            }
        }
        return false;
    }

    // The frame is on its way to the screen: start a readback of the patch
    // unless one is already in flight (that one will catch up to this frame).
    private void released(long sequence) {
        synchronized (sampling) {
            latestSequence = sequence;
            if (copyInFlight) {
                return;
            }
            copyInFlight = true;
        }
        copy(sequence);
    }

    private void copy(long sequence) {
        Rect patch = patch();
        Bitmap bitmap = Bitmap.createBitmap(Math.max(1, patch.width()), Math.max(1, patch.height()), Bitmap.Config.ARGB_8888);
        long requested = System.nanoTime();
        try {
            PixelCopy.request(view.getHolder().getSurface(), patch, bitmap, code -> landed(sequence, requested, bitmap, code), renderHandler);
        } catch (RuntimeException failure) {
            bitmap.recycle();
            synchronized (sampling) {
                copyInFlight = false;
            }
            fallbacks++;
        }
    }

    // The copy has read what the compositor is showing. Where MediaCodec
    // reports render stamps, the stamp is the presentation moment; where it
    // does not (Android 10 on the Redmi Note 7), the copy landing is — a
    // refresh or so after the frame was queued.
    private void landed(long sequence, long requested, Bitmap bitmap, int code) {
        long done = System.nanoTime();
        copies++;
        if (code != PixelCopy.SUCCESS) {
            fallbacks++;
            bitmap.recycle();
        } else {
            Long stamp;
            synchronized (rendered) {
                stamp = rendered.remove(sequence);
                rendered.keySet().removeIf(older -> older < sequence);
            }
            if (stamp != null) {
                stamped++;
            }
            Long leftTransport;
            Long decodedAt;
            synchronized (arrived) {
                leftTransport = arrived.remove(sequence);
                arrived.keySet().removeIf(older -> older < sequence);
            }
            synchronized (decoded) {
                decodedAt = decoded.remove(sequence);
                decoded.keySet().removeIf(older -> older < sequence);
            }
            lastLuma = luma(bitmap);
            bitmap.recycle();
            if (done - requested > 40_000_000L) {
                slowCopies++;
                Log.w(TAG, "slow copy " + (done - requested) / 1_000_000 + " ms");
            }
            if (probe != null) {
                probe.observe(lastLuma, sequence, stamp != null ? stamp : done, leftTransport == null ? 0 : leftTransport,
                        decodedAt == null ? 0 : decodedAt);
            }
        }
        long next;
        boolean again;
        synchronized (sampling) {
            copyInFlight = false;
            again = latestSequence != sequence;
            next = latestSequence;
        }
        if (again) {
            released(next);
        }
    }

    // Everything the codec has finished is let go to the screen; the
    // presentation time carries our sequence number through. The first
    // look waits a little (Config.drainWaitMs) so a frame the decoder
    // finishes just after a queue is not left sitting until the next one.
    // With Config.paceMs each frame also gets its own refresh: it is let go
    // for a slot one stream interval after the last one, because two frames
    // let go within one refresh both reach the compositor and only the
    // newer one reaches the panel.
    private long nextSlot;
    private int paced;

    private void drain() {
        long wait = config.drainWaitMs * 1000L;
        long period = (long) (config.paceMs * 1_000_000L);
        long lead = (long) (config.paceLeadMs * 1_000_000L);
        for (;;) {
            int output = codec.dequeueOutputBuffer(info, wait);
            wait = 0;
            if (output < 0) {
                return;
            }
            long shown = info.presentationTimeUs;
            synchronized (decoded) {
                decoded.put(shown, System.nanoTime());
            }
            if (period > 0) {
                long now = System.nanoTime();
                // After a stall the line has run far ahead of the frames:
                // a new line starts here rather than showing old frames late.
                if (nextSlot - now > 2 * period) {
                    nextSlot = 0;
                }
                long slot = Math.max(nextSlot, now + lead);
                codec.releaseOutputBuffer(output, slot);
                nextSlot = slot + period;
                paced++;
            } else {
                codec.releaseOutputBuffer(output, true);
            }
            frames++;
            if (probe != null) {
                released(shown);
            }
        }
    }

    // A 16 × 16 patch of video pixels, an eighth of the short side right and
    // below the centre (Probe.swift's point), in surface coordinates.
    private Rect patch() {
        int surfaceWidth = view.getWidth();
        int surfaceHeight = view.getHeight();
        float scale = Math.min((float) surfaceWidth / config.width, (float) surfaceHeight / config.height);
        float left = (surfaceWidth - config.width * scale) / 2f;
        float top = (surfaceHeight - config.height * scale) / 2f;
        int shorter = Math.min(config.width, config.height);
        int px = config.width / 2 + shorter / 8;
        int py = config.height / 2 + shorter / 8;
        int x0 = Math.round(left + (px - 8) * scale);
        int y0 = Math.round(top + (py - 8) * scale);
        int x1 = Math.round(left + (px + 8) * scale);
        int y1 = Math.round(top + (py + 8) * scale);
        return new Rect(Math.max(0, x0), Math.max(0, y0), Math.min(surfaceWidth, x1), Math.min(surfaceHeight, y1));
    }

    private static String hex(byte[] bytes, int from, int length) {
        StringBuilder out = new StringBuilder();
        for (int at = from; at < Math.min(bytes.length, from + length); at++) {
            out.append(String.format(Locale.ROOT, "%02x", bytes[at] & 0xff));
        }
        return out.toString();
    }

    private static double luma(Bitmap bitmap) {
        long total = 0;
        int count = 0;
        int[] row = new int[bitmap.getWidth()];
        for (int y = 0; y < bitmap.getHeight(); y++) {
            bitmap.getPixels(row, 0, row.length, 0, y, row.length, 1);
            for (int pixel : row) {
                total += ((pixel >> 16) & 0xff) + ((pixel >> 8) & 0xff) + (pixel & 0xff);
                count++;
            }
        }
        return count == 0 ? 0 : total / (3.0 * 255 * count);
    }
}
