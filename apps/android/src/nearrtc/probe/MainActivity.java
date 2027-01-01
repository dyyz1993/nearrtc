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
    private boolean transportStarted;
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
        // MIUI 11 on the Redmi Note 7 leaves the manifest's landscape alone;
        // asking from here turns the picture. Either way the probe reads the
        // surface's own buffer, so the numbers do not depend on it.
        setRequestedOrientation(android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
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
        }
        // Pairing runs from here on; frames arrive once the host registers.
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
        if (decoder != null) {
            return;
        }
        if (config == null) {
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
