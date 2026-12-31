package nearrtc.probe;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;
import android.view.PixelCopy;
import android.view.SurfaceView;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

// MediaCodec decodes each access unit straight to the SurfaceView. After a
// frame is let go to the screen, and MediaCodec reports it rendered, the
// probe's patch is read back with PixelCopy — the Android stand-in for the
// desktop viewer reading the pixel buffer before presentation. Runs on its
// own thread; the render callbacks arrive on another.
final class DecoderLoop implements Runnable {
    private static final String TAG = "NearRTCProbe";
    private static final Pattern SESSIONS = Pattern.compile("\"sessions\":(\\d+)");
    private static final long RENDER_WAIT_NS = 50_000_000L;

    private final SurfaceView view;
    private final Config config;
    private final Probe probe;
    private final HandlerThread renderThread = new HandlerThread("neartc.render");
    private final Handler renderHandler;
    // sequence → System.nanoTime at which MediaCodec rendered that frame
    private final Map<Long, Long> rendered = new HashMap<>();
    private volatile boolean running = true;
    private MediaCodec codec;
    private int frames;
    private int copies;
    private int unrendered;
    private int fallbacks;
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
        return frames + " shown, " + copies + " copies (" + unrendered + " without a render stamp, "
                + fallbacks + " copy failures), luma " + (lastLuma < 0 ? "-" : String.format(Locale.ROOT, "%.3f", lastLuma));
    }

    @Override
    public void run() {
        try {
            decode();
        } catch (IOException | RuntimeException failure) {
            error = String.valueOf(failure);
            Log.e(TAG, "decoder failed: " + error);
        }
    }

    private void decode() throws IOException {
        codec = MediaCodec.createDecoderByType("video/avc");
        MediaFormat format = MediaFormat.createVideoFormat("video/avc", config.width, config.height);
        codec.configure(format, view.getHolder().getSurface(), null, 0);
        codec.setOnFrameRenderedListener(
                (encoder, presentationTimeUs, nanoTimestamp) -> {
                    synchronized (rendered) {
                        rendered.put(presentationTimeUs, nanoTimestamp);
                    }
                },
                renderHandler);
        codec.start();
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        long sequence = 0;
        int sessions = -1;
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
                continue;
            }
            int unit = frame.length - 5;
            int input = codec.dequeueInputBuffer(100_000);
            if (input < 0) {
                continue;
            }
            ByteBuffer buffer = codec.getInputBuffer(input);
            buffer.clear();
            buffer.put(frame, 5, unit);
            boolean keyframe = (frame[4] & 1) != 0;
            codec.queueInputBuffer(input, 0, unit, sequence, keyframe ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
            sequence++;
            for (;;) {
                int output = codec.dequeueOutputBuffer(info, 0);
                if (output < 0) {
                    break;
                }
                long shown = info.presentationTimeUs;
                codec.releaseOutputBuffer(output, true);
                frames++;
                if (probe != null) {
                    sample(shown);
                }
            }
        }
        codec.stop();
        codec.release();
    }

    private int sessions() {
        Matcher matcher = SESSIONS.matcher(Transport.stats());
        return matcher.find() ? Integer.parseInt(matcher.group(1)) : -1;
    }

    // The frame is on its way to the screen: wait for its render stamp, then
    // read the probe's patch back while it is still the newest frame.
    private void sample(long sequence) {
        long deadline = System.nanoTime() + RENDER_WAIT_NS;
        Long stamp;
        for (;;) {
            synchronized (rendered) {
                stamp = rendered.remove(sequence);
            }
            if (stamp != null || System.nanoTime() >= deadline) {
                break;
            }
            SystemClock.sleep(1);
        }
        if (stamp == null) {
            unrendered++;
        }
        Rect patch = patch();
        Bitmap bitmap = Bitmap.createBitmap(Math.max(1, patch.width()), Math.max(1, patch.height()), Bitmap.Config.ARGB_8888);
        CountDownLatch done = new CountDownLatch(1);
        int[] result = {-1};
        long requested = System.nanoTime();
        try {
            PixelCopy.request(view.getHolder().getSurface(), patch, bitmap, code -> {
                result[0] = code;
                done.countDown();
            }, renderHandler);
        } catch (RuntimeException failure) {
            fallbacks++;
            bitmap.recycle();
            return;
        }
        try {
            done.await(100, java.util.concurrent.TimeUnit.MILLISECONDS);
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
        }
        copies++;
        if (result[0] != PixelCopy.SUCCESS) {
            fallbacks++;
            bitmap.recycle();
            return;
        }
        // The copy is the presentation moment when the device gives no stamp:
        // it reads what the compositor is showing.
        long presented = stamp != null ? stamp : System.nanoTime();
        lastLuma = luma(bitmap);
        bitmap.recycle();
        probe.observe(lastLuma, sequence, presented);
        if (System.nanoTime() - requested > 40_000_000L) {
            Log.w(TAG, "slow copy " + (System.nanoTime() - requested) / 1_000_000 + " ms");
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
