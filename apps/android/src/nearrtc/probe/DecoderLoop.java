package nearrtc.probe;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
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
    private int strayStamps;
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
        if (loop != null) {
            loop.quit();
        }
    }

    String error() {
        return error;
    }

    String line() {
        return frames + " shown, " + copies + " copies (" + stamped + " with a render stamp" + (strayStamps > 0 ? ", " + strayStamps + " from another clock" : "") + ", "
                + slowCopies + " slow, " + fallbacks + " copy failures), " + spsRewritten + " sps rewritten"
                + (config.paceMs > 0 ? ", " + paced + " paced" : "") + ", luma "
                + (lastLuma < 0 ? "-" : String.format(Locale.ROOT, "%.3f", lastLuma));
    }

    @Override
    public void run() {
        try {
            if (config.asyncDecode) {
                decodeAsync();
            } else {
                decode();
            }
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

    // Synchronous: this thread takes frames from the transport, hands them to
    // the decoder and picks up what it finished (drain). After every frame it
    // takes whatever the decoder has finished (without waiting) and feeds a
    // frame already waiting before it sits down to wait for more output: a
    // decoder that lets go of a frame only once the next one is in must not
    // be kept waiting for it, and with the host's duplicates (two frames a
    // picture) the old order — wait for output, then feed — left the inputs
    // waiting, while feeding without draining left the outputs waiting.
    private byte[] waiting;
    private long waitingAt;

    private void decode() throws IOException {
        open();
        renderedStamps();
        codec.start();
        int sessions = -1;
        try {
            while (running) {
                if (waiting == null) {
                    waiting = Transport.poll(250);
                    waitingAt = System.nanoTime();
                    if (waiting == null) {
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
                }
                int input = codec.dequeueInputBuffer(100_000);
                if (input < 0) {
                    drain();
                    continue;
                }
                feed(input, waiting, waitingAt);
                waiting = null;
                // What the decoder has finished goes out now; then a frame
                // already at the transport goes in before this thread sits
                // down to wait for more output.
                drain(0);
                waiting = Transport.poll(0);
                waitingAt = System.nanoTime();
                if (waiting == null) {
                    drain();
                }
            }
        } finally {
            close();
        }
    }

    // Asynchronous (Config.asyncDecode): the codec calls back on this thread
    // for every buffer, so a finished frame is let go the moment the decoder
    // emits it and inputs are never held back by a wait for output — a decoder
    // that only emits a frame once the next one is in still gets the next one
    // at once. A reader thread takes the frames from the transport.
    private void decodeAsync() throws IOException {
        Looper.prepare();
        loop = Looper.myLooper();
        Handler handler = new Handler();
        open();
        codec.setCallback(
                new MediaCodec.Callback() {
                    @Override
                    public void onInputBufferAvailable(MediaCodec codec, int index) {
                        feedIfAny(index);
                    }

                    @Override
                    public void onOutputBufferAvailable(MediaCodec codec, int index, MediaCodec.BufferInfo info) {
                        show(index, info);
                    }

                    @Override
                    public void onOutputFormatChanged(MediaCodec codec, MediaFormat format) {}

                    @Override
                    public void onError(MediaCodec codec, MediaCodec.CodecException failure) {
                        error = String.valueOf(failure);
                        Log.e(TAG, "decoder failed: " + error, failure);
                        running = false;
                        loop.quit();
                    }
                },
                handler);
        renderedStamps();
        codec.start();
        Thread reader = new Thread(
                () -> {
                    while (running) {
                        byte[] frame = Transport.poll(250);
                        if (frame == null) {
                            continue;
                        }
                        pending.offer(new Pending(frame, System.nanoTime()));
                        int index = freeInput.getAndSet(-1);
                        if (index >= 0) {
                            handler.post(() -> feedIfAny(index));
                        }
                    }
                },
                "neartc.read");
        reader.setDaemon(true);
        reader.start();
        Looper.loop();
        close();
    }

    private void open() throws IOException {
        // A named codec when asked for one: Qualcomm ships a separate
        // `.low_latency` decoder next to the usual one, and the usual one
        // holds a frame until the next one is in whatever the switches say.
        codec = config.codecName.isEmpty() ? MediaCodec.createDecoderByType("video/avc") : MediaCodec.createByCodecName(config.codecName);
        // Which one the platform handed over: a phone's default may be the software decoder.
        Log.i(TAG, "decoder " + codec.getName());
        if (!config.lowLatency || !configureLowLatency()) {
            configurePlain();
        }
    }

    private void renderedStamps() {
        codec.setOnFrameRenderedListener(
                (encoder, presentationTimeUs, nanoTimestamp) -> {
                    synchronized (rendered) {
                        rendered.put(presentationTimeUs, nanoTimestamp);
                    }
                },
                renderHandler);
    }

    private void close() {
        try {
            codec.stop();
        } finally {
            codec.release();
        }
    }

    // An input buffer the codec offered: the next frame if one has arrived,
    // otherwise it is remembered for the reader to fill.
    private void feedIfAny(int index) {
        Pending next = pending.poll();
        if (next == null) {
            freeInput.set(index);
            return;
        }
        feed(index, next.frame, next.leftTransport);
    }

    // One access unit into one input buffer; the presentation time carries our
    // sequence number through.
    private void feed(int input, byte[] frame, long leftTransport) {
        int unit = frame.length - 5;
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
            int length = ((frame[at] & 0xff) << 24) | ((frame[at + 1] & 0xff) << 16) | ((frame[at + 2] & 0xff) << 8) | ((frame[at + 3] & 0xff));
            if (length <= 0 || at + 4 + length > 5 + unit) {
                break;
            }
            frame[at] = 0;
            frame[at + 1] = 0;
            frame[at + 2] = 0;
            frame[at + 3] = 1;
            at += 4 + length;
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
        if (config.nudge) {
            // An access unit delimiter on its own: no picture, but it starts
            // the next unit, and a decoder that only emits a frame once the
            // next one is in need not wait for the next frame (a frame interval)
            // for it. Its presentation time is negative, so nothing claims it.
            int extra = codec.dequeueInputBuffer(0);
            if (extra >= 0) {
                ByteBuffer delimiter = codec.getInputBuffer(extra);
                delimiter.clear();
                delimiter.put(AUD);
                codec.queueInputBuffer(extra, 0, AUD.length, -sequence, 0);
            }
        }
    }

    private static final byte[] AUD = {0, 0, 0, 1, 9, (byte) 0xf0};

    private static final class Pending {
        final byte[] frame;
        final long leftTransport;

        Pending(byte[] frame, long leftTransport) {
            this.frame = frame;
            this.leftTransport = leftTransport;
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

    // The plain configuration, with the standard low-latency switch when asked
    // for and the Android has it (11+); a decoder that refuses the switch is
    // configured without it. Android 12+ also takes a reorder depth: how many
    // frames the decoder may hold back to put them in order (0 for none).
    private void configurePlain() {
        MediaFormat format = MediaFormat.createVideoFormat("video/avc", config.width, config.height);
        boolean key = config.lowLatencyKey && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R;
        if (key) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
        }
        boolean depth = config.reorderDepth >= 0 && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S;
        if (depth) {
            format.setInteger(MediaFormat.KEY_OUTPUT_REORDER_DEPTH, config.reorderDepth);
        }
        try {
            codec.configure(format, view.getHolder().getSurface(), null, 0);
            if (key) {
                Log.i(TAG, "decoder asked for KEY_LOW_LATENCY");
            }
            if (depth) {
                Log.i(TAG, "decoder asked for a reorder depth of " + config.reorderDepth);
            }
        } catch (IllegalArgumentException | IllegalStateException refused) {
            if (!key && !depth) {
                throw refused;
            }
            Log.i(TAG, "decoder refused KEY_LOW_LATENCY: " + refused);
            format = MediaFormat.createVideoFormat("video/avc", config.width, config.height);
            codec.configure(format, view.getHolder().getSurface(), null, 0);
        }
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
                // A stamp from another clock is no stamp: the Huawei tablet's
                // codec omits the device's sleep time (10 days off after a
                // week of standby). The copy lands within a refresh or two of
                // the frame, so anything further away is that.
                if (Math.abs(stamp - done) > 1_000_000_000L) {
                    if (strayStamps++ == 0) {
                        Log.w(TAG, "render stamp " + (stamp - done) / 1_000_000 + " ms off the copy: another clock, the copy's landing stands in");
                    }
                    stamp = null;
                } else {
                    stamped++;
                }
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
    private long nextSlot;
    private int paced;
    // asynchronous mode: the thread's looper, the frames the reader took from
    // the transport, and the input buffer waiting for one
    private Looper loop;
    private final java.util.concurrent.LinkedBlockingQueue<Pending> pending = new java.util.concurrent.LinkedBlockingQueue<>(8);
    private final java.util.concurrent.atomic.AtomicInteger freeInput = new java.util.concurrent.atomic.AtomicInteger(-1);
    private long sequence;

    private void drain() {
        drain(config.drainWaitMs * 1000L);
    }

    // `firstWait`: how long the first look waits (0 takes what is there).
    private void drain(long firstWait) {
        long wait = firstWait;
        for (;;) {
            int output = codec.dequeueOutputBuffer(info, wait);
            wait = 0;
            if (output < 0) {
                return;
            }
            show(output, info);
        }
    }

    // A finished frame: its stamp, then the screen — at once, or (Config.paceMs)
    // in its own refresh, a slot one stream interval after the last one,
    // because two frames let go within one refresh both reach the compositor
    // and only the newer one reaches the panel.
    private void show(int output, MediaCodec.BufferInfo info) {
        long shown = info.presentationTimeUs;
        if (shown < 0) {
            // A nudge's own buffer (Config.nudge), should the decoder hand one back.
            codec.releaseOutputBuffer(output, false);
            return;
        }
        synchronized (decoded) {
            decoded.put(shown, System.nanoTime());
        }
        long period = (long) (config.paceMs * 1_000_000L);
        long lead = (long) (config.paceLeadMs * 1_000_000L);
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
