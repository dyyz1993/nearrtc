"""Build a 4K desktop with a real rd-bench motion window and a static editor."""

import argparse
import shutil
from pathlib import Path

import cv2
import numpy as np
from playwright.sync_api import sync_playwright

LINES = [
    "The quick brown fox jumps over the lazy dog.",
    "Network latency affects remote desktop quality.",
    "Check the next frame before sending the update.",
    "Review the session log and compare both streams.",
    "Keep small text readable during rapid motion.",
    "Build 2048   Test 7031   Status 200   Port 8443",
]
PAGE = """<!doctype html><meta charset="utf-8"><style>
*{box-sizing:border-box}body{margin:0;font:17px 'Noto Sans CJK SC',sans-serif;color:#132439;background:#e8ecee}
header{height:80px;padding:34px 38px 0;color:#fff;background:#1a3040;font-size:18px;letter-spacing:1px}
header span{color:#72e1c7;margin-right:40px} main{position:absolute;left:32px;top:112px;width:800px;background:#fff;padding:28px 32px;height:904px}
h1{font-size:29px;margin:0 0 12px}p{margin:6px 0;line-height:1.65}small{color:#56677c;font-size:14px}
pre{font:17px/1.6 "DejaVu Sans Mono";padding:20px;background:#172636;color:#f7f8fa;border-radius:6px}
em{color:#68d7c0;font-style:normal}b{color:#9acbff}section{position:absolute;top:680px;left:64px;font:16px/30px "DejaVu Sans Mono";white-space:pre}
aside{position:absolute;left:864px;top:1018px;font:16px 'Noto Sans CJK SC';color:#385169}
</style><header><span>NEARRTC　/　DESKTOP LAB</span> 工作区　　编辑器　　预览</header>
<main><h1>弱网下的文字与运动画面</h1>
<p>在同一个桌面打开文档和视频，观察窗口边缘、标点和细小笔画。</p>
<small>小字号样本　清晰度、网络延迟、压缩质量　0123456789　Il1O0　{} []</small>
<pre><b>def</b> render_frame(frame, budget):
    motion = detect_changes(frame)
    <b>if</b> motion.any():
        frame = filter_pixels(frame, motion)
    <b>return</b> encoder.submit(frame, budget)

<em># 只更新变化的内容，保持文字清晰</em>
target_fps = 30
min_height = 1080
profile = <em>"desktop"</em></pre>
<p style="font-size:22px"><strong>Readability test　/　字符识别</strong></p></main>
<section></section><aside>运动窗口　/　滚动代码与自然纹理</aside>"""


def prepare(bench, out):
    cv2.setNumThreads(1)
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
        page = browser.new_page(viewport={"width": 1920, "height": 1080}, device_scale_factor=2)
        page.set_content(PAGE)
        page.locator("section").evaluate("(e,s)=>e.textContent=s", "\n".join(LINES))
        page.evaluate("document.fonts.ready")
        png = page.screenshot(path=out.with_suffix(".png"))
        browser.close()
    plate = cv2.imdecode(np.frombuffer(png, np.uint8), cv2.IMREAD_COLOR)
    if plate.shape != (2160, 3840, 3):
        raise ValueError("expected a UHD desktop")
    frames = np.memmap(bench, dtype=np.uint8, mode="r", shape=(1320, 2160, 2560))
    with out.open("xb") as file:
        for tick in range(240):
            # 2 s scroll, 4.8 s foliage, then hold the last frame for 1.2 s.
            index = 30 + 2 * tick if tick < 60 else min(1318, 1032 + 2 * (tick - 60))
            pic = cv2.cvtColor(frames[index], cv2.COLOR_YUV2BGR_I420)
            # Center crop without the workload's own barcode or controls.
            plate[240:2032, 1728:3776] = cv2.resize(pic[160:1392, 560:1968], (2048, 1792))
            file.write(cv2.cvtColor(plate, cv2.COLOR_BGR2YUV_I420))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("bench", type=Path)
    p.add_argument("output", type=Path)
    args = p.parse_args()
    prepare(args.bench, args.output)
