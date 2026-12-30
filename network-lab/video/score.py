"""Check simulated viewer recordings with the upstream barcode analyzer."""

import argparse
import json
import statistics
import subprocess
import sys
from pathlib import Path

CASES = ("steady", "dip", "roomy")
REV = "b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd"


def score(benchmark, directory, case, tool):
    label = f"{case}-{tool}"
    trace = json.loads((directory / f"{label}.json").read_text())
    recording = directory / f"{label}.mkv"
    result = directory / f"{label}.rd.json"
    subprocess.run(
        [
            sys.executable,
            "-m",
            "rd_bench",
            "analyze",
            recording,
            "--source-fps",
            "60",
            "--network",
            "simulated-240ms",
            "--tool",
            label,
            "--out",
            result,
        ],
        cwd=benchmark,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    analysis = json.loads(result.read_text())
    return verify(trace, analysis)


def verify(trace, analysis):
    stats = trace["stats"]
    measured = analysis["overall"]
    if (
        analysis["total_video_frames"] != 1320
        or measured["decoded_frames"] != 1320 - stats["blank"]
        or measured["unique_frames"] != stats["unique"]
        or stats["unique"] == 0
    ):
        raise ValueError("recording disagrees with frame trace")
    return {**measured, **stats}


def source_quality(logs, low):
    # Score spatial quality on the source timeline. Display stalls are
    # measured separately so a missing frame cannot inflate this score.
    values = []
    for path in logs:
        frames = []
        for i, line in enumerate(path.read_text().splitlines(), 1):
            fields = dict(token.split(":", 1) for token in line.split() if ":" in token)
            if int(fields["n"]) != i:
                raise ValueError("non-contiguous SSIM log")
            frames.append(float(fields["All"]))
        if len(frames) != 1320:
            raise ValueError("expected SSIM for 1320 source frames")
        values.append(frames)
    return round(statistics.mean(values[int(i // 60 in low)][i] for i in range(1320)), 6)


def passes(a, b):
    # A higher frame rate alone cannot excuse a stale display.
    return (
        b["delivered_fps"] >= 58
        and b["drop_pct"] <= 3
        and b["interval_p95_ms"] <= 20
        and b["freeze_count"] == 0
        and b["age_p95_ms"] <= 220
        and b["delivered_fps"] > a["delivered_fps"]
        and b["drop_pct"] < a["drop_pct"]
        and b["age_p95_ms"] <= a["age_p95_ms"]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--cases", nargs="+", choices=CASES, default=CASES)
    parser.add_argument("--ssim", nargs=2, type=Path, metavar=("HIGH_LOG", "LOW_LOG"))
    args = parser.parse_args()
    revision = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=args.benchmark, text=True
    ).strip()
    if revision != REV:
        parser.error(f"expected rd-bench {REV}")
    passed = True
    for case in args.cases:
        a, b = (
            score(args.benchmark, args.directory.resolve(), case, name)
            for name in ("tailrtc", "nearrtc")
        )
        if args.ssim:
            for row in (a, b):
                row["source_ssim"] = source_quality(args.ssim, row.get("fallback_seconds", []))
        ok = passes(a, b)
        print(json.dumps({"case": case, "tailrtc": a, "nearrtc": b, "pass": ok}), flush=True)
        passed &= ok
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
