package nearrtc.probe;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.TextView;

// The probe viewer: the stream fills the screen, a translucent line of
// numbers sits over it. Nothing here is a product surface — it is the
// desktop viewer's window, on a phone.
public final class MainActivity extends Activity implements android.view.SurfaceHolder.Callback {
    private static final String TAG = "NearRTCProbe";

    private final Handler main = new Handler(Looper.getMainLooper());
    private AspectSurface surface;
    private TextView hud;
    private Config config;
    private InputChannel input;
    private Probe probe;
    private DecoderLoop decoder;
    private Thread decoderThread;
    private android.media.MediaPlayer player;
    private boolean transportStarted;
    private long lastLogged;
    private final Runnable refresh = this::refresh;

    // The surface keeps the video's aspect ratio, so one scale maps video
    // pixels to surface pixels for the probe's patch.
    private static final class AspectSurface extends SurfaceView {
        int videoWidth = 16;
        int videoHeight = 9;

        AspectSurface(android.content.Context context) {
            super(context);
        }

        @Override
        protected void onMeasure(int widthSpec, int heightSpec) {
            int width = View.MeasureSpec.getSize(widthSpec);
            int height = View.MeasureSpec.getSize(heightSpec);
            if (width * videoHeight > height * videoWidth) {
                width = height * videoWidth / videoHeight;
            } else {
                height = width * videoHeight / videoWidth;
            }
            setMeasuredDimension(width, height);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        // The manifest leaves the orientation to the user's setting: on the
        // Redmi Note 7 (MIUI 11) a landscape request keeps the display upright
        // and shrinks the window to a 16:9 box in the middle of the screen
        // (mFrame [0,921][1080,1526]), where no layout can put the picture
        // where a benchmark's analyzer looks. Unforced, the window is the whole
        // screen. The probe reads the surface's own buffer either way, so its
        // numbers do not depend on it.
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        surface = new AspectSurface(this);
        root.addView(surface, new FrameLayout.LayoutParams(-1, -1, Gravity.CENTER));
        hud = new TextView(this);
        hud.setTextColor(Color.WHITE);
        hud.setBackgroundColor(0x88000000);
        hud.setTextSize(9);
        hud.setPadding(12, 6, 12, 6);
        root.addView(hud, new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
        setContentView(root);
        surface.getHolder().addCallback(this);
        try {
            config = Config.load(getFilesDir().toPath());
        } catch (Exception failure) {
            Log.e(TAG, "config: " + failure);
            hud.setText("config: " + failure);
            return;
        }
        surface.videoWidth = config.width;
        surface.videoHeight = config.height;
        if (!config.hud) {
            hud.setVisibility(View.GONE);
            // With the numbers hidden (a benchmark records the screen), the
            // picture sits at the window's top edge, screen wide: the analyzer
            // looks for the stream's barcode band in the top quarter of the
            // recording. Never taller than the window, though: a phone lying
            // in landscape has less height than a screen-wide picture needs,
            // and a picture clipped by its window moves the probe's patch off
            // the block (the Mi 8 read luma 0.44/0.56 and matched half its clicks).
            android.util.DisplayMetrics metrics = getResources().getDisplayMetrics();
            int w = metrics.widthPixels;
            int h = w * config.height / config.width;
            if (h > metrics.heightPixels) {
                h = metrics.heightPixels;
                w = h * config.width / config.height;
            }
            surface.setLayoutParams(new FrameLayout.LayoutParams(w, h, Gravity.TOP | Gravity.CENTER_HORIZONTAL));
        }
        // Pairing runs from here on; frames arrive once the host registers.
        // A local playback pairs with nothing.
        if (!config.play.isEmpty()) {
            main.post(refresh);
            return;
        }
        Transport.setConceal(config.conceal);
        if (Transport.start(config.pairKey, config.directory, config.local)) {
            transportStarted = true;
        } else {
            Log.e(TAG, "transport: " + Transport.status());
        }
        main.post(refresh);
    }

    private void refresh() {
        draw();
        main.postDelayed(refresh, 500);
    }

    @Override
    public void surfaceCreated(android.view.SurfaceHolder holder) {
        startDecoding();
    }

    @Override
    public void surfaceChanged(android.view.SurfaceHolder holder, int format, int width, int height) {}

    @Override
    public void surfaceDestroyed(android.view.SurfaceHolder holder) {
        stopDecoding();
    }

    private void startDecoding() {
        if (decoder != null || player != null) {
            return;
        }
        if (config == null) {
            return;
        }
        if (!config.play.isEmpty()) {
            // The platform player on a file: the screen at its best, looped.
            android.media.MediaPlayer started = new android.media.MediaPlayer();
            try {
                started.setDataSource(new java.io.File(getFilesDir(), config.play).getAbsolutePath());
                started.setDisplay(surface.getHolder());
                started.setLooping(true);
                started.prepare();
                started.start();
                player = started;
                Log.i(TAG, "playing " + config.play + " into " + surface.getWidth() + "x" + surface.getHeight());
            } catch (Exception failure) {
                Log.e(TAG, "player: " + failure);
                started.release();
            }
            return;
        }
        if (config.probe > 0 && !config.input.isEmpty()) {
            input = new InputChannel(config.input);
            probe = new Probe(config.probe, input);
            probe.start();
        }
        decoder = new DecoderLoop(surface, config, probe);
        decoderThread = new Thread(decoder, "neartc.decode");
        decoderThread.start();
        Log.i(TAG, "decoding into " + surface.getWidth() + "x" + surface.getHeight() + " for " + config.width + "x" + config.height);
    }

    private void stopDecoding() {
        if (player != null) {
            player.release();
            player = null;
        }
        if (decoder != null) {
            decoder.stop();
            decoder = null;
        }
        if (probe != null) {
            probe.stop();
            Log.i(TAG, "probe summary " + probe.summary());
            probe = null;
        }
        if (input != null) {
            input.stop();
            input = null;
        }
    }

    private void draw() {
        if (!config.hud) {
            // Nothing on screen, but the same numbers in the log every two
            // seconds, to tell what the decoder showed from what a recorder caught.
            long now = System.currentTimeMillis();
            if (now - lastLogged >= 2000) {
                lastLogged = now;
                Log.i(TAG, "viewer " + (decoder != null ? decoder.line() : player != null ? "playing " + player.getCurrentPosition() + " ms" : "-") + " " + Transport.stats());
            }
            return;
        }
        StringBuilder text = new StringBuilder();
        text.append(transportStarted ? Transport.status() : "transport not started");
        if (decoder != null) {
            text.append("\n").append(decoder.line());
        }
        if (probe != null) {
            text.append("\n").append(probe.summary());
            text.append("\n").append(probe.line()).append(", input ").append(input.tally());
        }
        if (decoder != null && decoder.error() != null) {
            text.append("\ndecoder: ").append(decoder.error());
        }
        text.append("\n").append(Transport.stats());
        hud.setText(text.toString());
    }

    @Override
    protected void onDestroy() {
        main.removeCallbacks(refresh);
        stopDecoding();
        if (transportStarted) {
            Transport.stop();
            transportStarted = false;
        }
        super.onDestroy();
    }
}
