"""Render a fixed 60 Hz input clip from a local, unmodified rd-bench workload."""

import argparse
import base64
import shutil
import subprocess
from pathlib import Path

from playwright.sync_api import sync_playwright

DRAW = """index => {
    window.step(index * 1000 / 60);
    const stage = document.getElementById('stage');
    const gl = document.getElementById('gl-stage');
    const frame = window.frameCanvas ??= document.createElement('canvas');
    if (!index) { frame.width = stage.width; frame.height = stage.height; }
    const ctx = frame.getContext('2d');
    ctx.clearRect(0, 0, frame.width, frame.height);
    if (getComputedStyle(gl).display !== 'none') ctx.drawImage(gl, 0, 0);
    ctx.drawImage(stage, 0, 0);
    return frame.toDataURL('image/png').split(',')[1];
}"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--seconds", type=int, choices=(22, 32), default=22)
    args = parser.parse_args()
    frames = args.seconds * 60
    assets = args.benchmark / "workload"
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=shutil.which("chromium"), headless=True)
        page = browser.new_page(viewport={"width": args.width, "height": args.height})

        def route(request):
            name = request.request.url.split("?")[0].split("/")[-1]
            if name in {"index.html", "texture.avif"}:
                request.fulfill(path=assets / name)
            else:
                request.abort()

        page.route("**/*", route)
        # Drive the original animation callback, including the original CRC barcode.
        page.add_init_script("window.requestAnimationFrame = f => {window.step=f; return 1}")
        page.goto("http://localhost/index.html?fps=60")
        page.evaluate("document.fonts.ready")
        with subprocess.Popen(
            [
                "ffmpeg",
                "-loglevel",
                "error",
                "-n",
                "-f",
                "image2pipe",
                "-framerate",
                "60",
                "-c:v",
                "png",
                "-i",
                "pipe:0",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                str(args.output),
            ],
            stdin=subprocess.PIPE,
        ) as converter:
            for index in range(frames):
                if index % 120 == 0:
                    print(index, flush=True)
                if index == 1023:
                    page.wait_for_function(
                        "performance.getEntriesByType('resource').some(r => r.name.endsWith('texture.avif'))",
                        polling=50,
                    )
                    page.wait_for_timeout(200)
                converter.stdin.write(base64.b64decode(page.evaluate(DRAW, index)))
        browser.close()
        if (
            converter.returncode
            or args.output.stat().st_size != args.width * args.height * 3 // 2 * frames
        ):
            raise RuntimeError("incomplete input clip")


if __name__ == "__main__":
    main()
