"""Prepare a shared Annex B stream and measure matched-frame spatial SSIM."""

import argparse
import csv
import json
import re
import subprocess
from pathlib import Path
from statistics import mean

import av

RAW = ["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "2560x1440", "-r", "60"]


def prepare(source, folder, mbps, fps, *, rapid=False):
    stem = folder / (f"q{mbps}-{fps}" + ("-rapid" if rapid else ""))
    video = stem.with_suffix(".h264")
    stats = stem.with_suffix(".ssim")
    step = 60 // fps
    select = f"select=not(mod(n\\,{step})),setpts=N/({fps}*TB)"
    rate = mbps * 800
    run = ["ffmpeg", "-nostdin", "-loglevel", "error", "-n", "-filter_threads", "2"]
    subprocess.run(
        [
            *run,
            *RAW,
            "-i",
            source,
            "-vf",
            select,
            "-r",
            str(fps),
            "-c:v",
            "libx264",
            "-threads",
            "3",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-profile:v",
            "baseline",
            "-g",
            str(fps // 4 if rapid else fps),
            "-x264-params",
            "repeat-headers=1:scenecut=0:bframes=0",
            "-b:v",
            f"{rate}k",
            "-maxrate",
            f"{rate}k",
            "-bufsize",
            f"{rate // 8}k",
            video,
        ],
        check=True,
    )
    subprocess.run(
        [
            *run,
            "-filter_complex_threads",
            "2",
            *RAW,
            "-i",
            source,
            "-threads",
            "3",
            "-r",
            str(fps),
            "-i",
            video,
            "-filter_complex",
            f"[0:v]{select}[src];[1:v][src]ssim=stats_file=-:shortest=1",
            "-f",
            "null",
            "/dev/null",
        ],
        check=True,
        stdout=stats.open("xb"),
    )
    values = [float(x) for x in re.findall(r"All:([0-9.]+)", stats.read_text())]
    with av.open(str(video)) as container:
        packets = [(p.size, p.is_keyframe) for p in container.demux(video=0) if p.size]
    if (
        len(packets) != 22 * fps
        or len(values) != len(packets)
        or not all(p[1] for p in packets[:: fps // 4 if rapid else fps])
    ):
        raise ValueError((len(packets), len(values), fps))
    sizes = [p[0] for p in packets]
    sections = [0, 7, 12, 17, 22]
    summary = {
        "mbps": mbps,
        "fps": fps,
        "actual": round(sum(sizes) * 8 / 22e6, 3),
        "ssim": round(mean(values), 5),
    }
    for a, b, label in zip(sections, sections[1:], ["code", "ui", "sphere", "texture"]):
        summary[label] = round(mean(values[a * fps : b * fps]), 5)
    print(summary, flush=True)
    stem.with_suffix(".json").write_text(json.dumps({"summary": summary, "sizes": sizes}))


def report(folder, output):
    rows = []
    for mbps in (3, 6, 12, 18):
        for fps in (60, 30, 15):
            stem = folder / f"q{mbps}-{fps}"
            raw = json.loads(stem.with_suffix(".json").read_text())
            summary = raw["summary"]
            scores = [
                float(x)
                for x in re.findall(r"All:([0-9.]+)", stem.with_suffix(".ssim").read_text())
            ]
            if len(scores) != 22 * fps or len(raw["sizes"]) != len(scores):
                raise ValueError("missing quality measurements")
            if summary["ssim"] != round(mean(scores), 5) or summary["actual"] != round(
                sum(raw["sizes"]) * 8 / 22e6, 3
            ):
                raise ValueError("quality summary mismatch")
            rows.append(summary)
    writer = csv.DictWriter(output, fieldnames=list(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    args.folder.mkdir(parents=True, exist_ok=True)
    if args.source.stat().st_size != 2560 * 1440 * 3 // 2 * 1320:
        parser.error("expected 22 s 1440p60 I420")
    for budget in (18, 6, 3, 12):
        for cadence in (60, 30, 15):
            if not (args.folder / f"q{budget}-{cadence}.json").exists():
                prepare(args.source, args.folder, budget, cadence)

    with (args.folder / "quality-results.csv").open("w") as output:
        report(args.folder, output)
