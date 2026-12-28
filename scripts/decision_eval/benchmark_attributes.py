"""Measure two-worker scan time with unrelated extended attributes on synthetic files.

Run on an idle Mac with a release decision_audit. A second, locally built
executable can serve as the baseline. Measurements include process launch.
"""

import argparse
import csv
import json
import os
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from recovery import mark
from regression import AUDIT


def scan(binary, home):
    command = [str(binary), str(home)]
    env = {**os.environ, "HOME": str(home)}
    start = time.perf_counter_ns()
    data = subprocess.check_output(command, input=b'["data"]', env=env, timeout=120)
    elapsed = (time.perf_counter_ns() - start) / 1_000_000
    (item,) = json.loads(data)
    if item["bytes"] < 1 << 20:
        raise RuntimeError("incomplete scan of benchmark fixture")
    return elapsed, item["bytes"]


def measure(folder, baseline, runs):
    binaries = {"current": AUDIT}
    if baseline:
        binaries["baseline"] = baseline
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        root = home / "data"
        root.mkdir()
        if folder == "target":
            (root / "Cargo.toml").write_text("[package]")
            root /= "target"
        extensions = ("tmp", "cache", "rlib", "pyc", "js", "d", "json", "md", "png", "o")
        paths = []
        for i in range(240):
            subdir = root / str(i)
            subdir.mkdir(parents=True)
            for j in range(100):
                path = subdir / f"part-{j}.{extensions[j % len(extensions)]}"
                path.write_bytes(b"generated")
                paths.append(path)
        for percent in (0, 1, 100):
            if percent:
                for path in paths[::100] if percent == 1 else paths:
                    mark(path, "org.byteward.test.metadata")
            sizes = {scan(binary, home)[1] for binary in binaries.values()}
            samples = {key: [] for key in binaries}
            for index in range(runs):
                order = list(binaries) if index % 2 == 0 else reversed(binaries)
                for key in order:
                    elapsed, size = scan(binaries[key], home)
                    sizes.add(size)
                    if len(sizes) != 1:
                        raise RuntimeError("inconsistent allocated size in comparison")
                    samples[key].append(elapsed)
                    yield (folder, len(paths), percent, index + 1, key, size, f"{elapsed:.3f}")
            for key, times in samples.items():
                print(f"{folder}, {percent}% marked, {key} median {statistics.median(times):.2f} ms")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, help="optional earlier release decision_audit executable")
    parser.add_argument("--runs", type=int, default=9)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("expected at least one measured run")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("w", newline="", encoding="utf-8") as out:
        writer = csv.writer(out)
        writer.writerow(("scope", "files", "marked_percent", "run", "version", "bytes", "ms"))
        for scope in ("ordinary", "target"):
            writer.writerows(measure(scope, args.baseline, args.runs))
