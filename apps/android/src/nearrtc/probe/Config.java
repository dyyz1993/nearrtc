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
// `probe.properties` (directory, local, input, width, height, probe) and
// `pair.key` (the 32-byte lab pair key, raw or 64 hex characters).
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

    private Config(byte[] pairKey, Properties p) throws IOException {
        this.pairKey = pairKey;
        directory = required(p, "directory");
        local = p.getProperty("local", "0.0.0.0:45781");
        input = p.getProperty("input", "");
        width = Integer.parseInt(p.getProperty("width", "1280"));
        height = Integer.parseInt(p.getProperty("height", "720"));
        probe = Double.parseDouble(p.getProperty("probe", "0"));
    }

    static Config load(Path files) throws IOException {
        Properties properties = new Properties();
        try (InputStream in = new FileInputStream(files.resolve("probe.properties").toFile())) {
            properties.load(new InputStreamReader(in, StandardCharsets.UTF_8));
        }
        byte[] key = Files.readAllBytes(files.resolve("pair.key"));
        if (key.length == 64) {
            byte[] raw = new byte[32];
            for (int i = 0; i < raw.length; i++) {
                raw[i] = (byte) Integer.parseInt(new String(key, i * 2, 2, StandardCharsets.US_ASCII), 16);
            }
            key = raw;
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
