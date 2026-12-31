package nearrtc.probe;

// The native transport (crates/nearrtc-probe, JNI). One viewer per process.
final class Transport {
    private Transport() {}

    // pairKey: the 32-byte lab pair key; directory and local: "ip:port".
    static native boolean start(byte[] pairKey, String directory, String local);

    // The next frame as `index u32 ‖ flags u8 ‖ access unit`, or null on
    // timeout and across a session change.
    static native byte[] poll(int timeoutMs);

    static native String stats();

    static native String status();

    // Halts the receiver and the pairing loop; the UDP port is free when it returns.
    static native void stop();

    static {
        System.loadLibrary("nearrtc_probe");
    }
}
