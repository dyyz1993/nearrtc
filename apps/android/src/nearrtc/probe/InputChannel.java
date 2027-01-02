package nearrtc.probe;

import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

// Sends input events to the host's InputServer (apps/macos InputServer.swift)
// over plain TCP and reconnects by itself, as the desktop viewer does.
final class InputChannel {
    // kind 1 move / 2 button / 3 wheel / 4 key, button, down, pad, x y dx dy
    // (little-endian floats, normalised), keycode u16, CGEventFlags u32.
    static byte[] button(float x, float y, int button, boolean down) {
        ByteBuffer out = ByteBuffer.allocate(32).order(ByteOrder.LITTLE_ENDIAN);
        out.put(0, (byte) 2);
        out.put(1, (byte) button);
        out.put(2, (byte) (down ? 1 : 0));
        out.putFloat(4, x);
        out.putFloat(8, y);
        return out.array();
    }

    private final String address;
    private final HandlerThread thread = new HandlerThread("neartc.input");
    private final Handler handler;
    private final Object lock = new Object();
    private Socket socket;
    private OutputStream out;
    private int sent;
    private int failed;
    private boolean stopped;

    InputChannel(String address) {
        this.address = address;
        thread.start();
        handler = new Handler(thread.getLooper());
        handler.post(this::connect);
    }

    private void connect() {
        synchronized (lock) {
            if (stopped) {
                return;
            }
            try {
                String[] parts = address.split(":");
                Socket fresh = new Socket();
                fresh.connect(new InetSocketAddress(parts[0], Integer.parseInt(parts[1])), 2000);
                fresh.setTcpNoDelay(true);
                out = fresh.getOutputStream();
                socket = fresh;
            } catch (IOException | RuntimeException error) {
                Log.w(TAG, "input channel failed: " + error + "; retrying in 1 s");
                handler.postDelayed(this::connect, 1000);
            }
        }
    }

    // Called from the probe thread; drops the event when no connection holds.
    void send(byte[] event) {
        synchronized (lock) {
            if (out == null) {
                failed++;
                return;
            }
            try {
                out.write(event);
                out.flush();
                sent++;
            } catch (IOException error) {
                failed++;
                close();
                handler.post(this::connect);
            }
        }
    }

    boolean isReady() {
        synchronized (lock) {
            return out != null;
        }
    }

    String tally() {
        synchronized (lock) {
            return "sent=" + sent + " failed=" + failed;
        }
    }

    void stop() {
        synchronized (lock) {
            stopped = true;
            close();
        }
        thread.quitSafely();
    }

    private void close() {
        try {
            if (socket != null) {
                socket.close();
            }
        } catch (IOException ignored) {
        }
        socket = null;
        out = null;
    }

    private static final String TAG = "NearRTCProbe";
}
