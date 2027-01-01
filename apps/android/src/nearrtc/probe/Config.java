package nearrtc.probe;

import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Properties;

// Everything the app needs comes from its private files directory, pushed
// with `adb shell run-as nearrtc.probe`, never from a command line:
// `probe.properties` (directory, local, input, width, height, probe, lowlatency, lowlatencykey, async,
// drainwait, spsvui, hud, play, pace, pacelag) and `pair.key` (the 32-byte lab pair key, raw or 64 hex characters).
final class Config {
    final byte[] pairKey;
    final String directory;
    final String local;
    // The host's input TCP server, "ip:port"; empty sends no clicks.
    final String input;
    final int width;
    final int height;
    // Click interval in seconds, as the desktop viewer's --probe; 0 sends none.
    final double probe;
    // Ask the decoder for its low-latency mode (realtime priority, operating
    // rate, Qualcomm's switch); the alternative is a plain configuration.
    final boolean lowLatency;
    // The standard switch (Android 11+): MediaFormat.KEY_LOW_LATENCY, without
    // the vendor keys above.
    final boolean lowLatencyKey;
    // How long the decoder thread looks for a finished frame after handing
    // one in, in milliseconds; 0 takes whatever is there and moves on.
    final int drainWaitMs;
    // The codec calls back for every buffer instead: a finished frame is let
    // go the moment the decoder emits it, and inputs are never held back by a
    // wait for output.
    final boolean asyncDecode;
    // Rewrite the stream's SPS to carry the bitstream restriction (no
    // reordering, one frame buffered) before it reaches the decoder.
    final boolean spsVui;
    // Show the numbers over the picture; a benchmark that records the
    // screen wants the picture alone.
    final boolean hud;
    // A video file in the files directory for the platform player to show
    // instead of the stream: the same screen at its best, to tell what a
    // recorder catches from what the stream delivers.
    final String play;
    // Show one decoded frame per refresh, each in its own refresh: the
    // stream's frame interval in milliseconds (16.7 for 60 fps), 0 to let
    // each frame go as soon as it is decoded. Costs up to one frame of
    // delay, and only makes sense without the click probe, whose
    // presentation stamp is taken when a frame is let go.
    final double paceMs;
    // With pacing, how many milliseconds before its refresh a frame is let
    // go: the compositor latches a refresh a little before it happens, and
    // a frame let go inside that window reaches the panel one refresh late
    // and the screen recorder not at all.
    final double paceLeadMs;
    // After every frame an access unit delimiter of its own goes in, so a
    // decoder that emits a frame only once the next one is in does not hold it
    // for a frame interval.
    final boolean nudge;
    // A decoder by name (MediaCodecList), empty for the default AVC one.
    final String codecName;
    // How many frames the decoder may hold back to put them in order
    // (Android 12+, MediaFormat.KEY_OUTPUT_REORDER_DEPTH); 0 for none, -1 to
    // leave the decoder's own.
    final int reorderDepth;
    // Records past a gap go on to the decoder, which papers over the missing
    // picture until the keyframe asked for arrives, and a missing record is
    // given up after 120 ms instead of the replay budget. Off, every record
    // after a gap waits for the next keyframe: under steady loss a freeze
    // each time.
    final boolean conceal;

    private Config(byte[] pairKey, Properties p) throws IOException {
        this.pairKey = pairKey;
        directory = required(p, "directory");
        local = p.getProperty("local", "0.0.0.0:45781");
        input = p.getProperty("input", "");
        width = Integer.parseInt(p.getProperty("width", "1280"));
        height = Integer.parseInt(p.getProperty("height", "720"));
        probe = Double.parseDouble(p.getProperty("probe", "0"));
        lowLatency = Boolean.parseBoolean(p.getProperty("lowlatency", "false"));
        lowLatencyKey = Boolean.parseBoolean(p.getProperty("lowlatencykey", "false"));
        drainWaitMs = Integer.parseInt(p.getProperty("drainwait", "0"));
        asyncDecode = Boolean.parseBoolean(p.getProperty("async", "false"));
        nudge = Boolean.parseBoolean(p.getProperty("nudge", "false"));
        codecName = p.getProperty("codec", "");
        reorderDepth = Integer.parseInt(p.getProperty("reorder", "-1"));
        conceal = Boolean.parseBoolean(p.getProperty("conceal", "false"));
        spsVui = Boolean.parseBoolean(p.getProperty("spsvui", "false"));
        hud = !"false".equals(p.getProperty("hud"));
        play = p.getProperty("play", "");
        paceMs = Double.parseDouble(p.getProperty("pace", "0"));
        paceLeadMs = Double.parseDouble(p.getProperty("pacelag", "2"));
    }

    static Config load(Path files) throws IOException {
        Properties properties = new Properties();
        try (InputStream in = new FileInputStream(files.resolve("probe.properties").toFile())) {
            properties.load(new InputStreamReader(in, StandardCharsets.UTF_8));
        }
        // The hex form may arrive with a trailing newline (a shell `echo`);
        // a raw 32-byte key is taken as is.
        byte[] file = Files.readAllBytes(files.resolve("pair.key"));
        String text = new String(file, StandardCharsets.US_ASCII).trim();
        byte[] key = file;
        if (text.length() == 64 && text.chars().allMatch(c -> Character.digit(c, 16) >= 0)) {
            key = new byte[32];
            for (int i = 0; i < key.length; i++) {
                key[i] = (byte) Integer.parseInt(text.substring(i * 2, i * 2 + 2), 16);
            }
        }
        if (key.length != 32) {
            throw new IOException("pair.key must hold 32 bytes or 64 hex characters, got " + key.length);
        }
        return new Config(key, properties);
    }

    private static String required(Properties p, String name) throws IOException {
        String value = p.getProperty(name);
        if (value == null || value.isEmpty()) {
            throw new IOException("probe.properties is missing " + name);
        }
        return value;
    }
}
