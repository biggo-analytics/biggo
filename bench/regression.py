"""Compare two Biggo binaries on identical, deterministic CSV queries."""

import argparse
from pathlib import Path
import os
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

QUERIES = ("q1_filter_group", "q2_many_groups", "q3_join", "q5_parquet", "q7_window")
RATIO = 1.35
SECONDS = 0.010


def measure(binary, query, expected=None):
    env = os.environ.copy()
    env.pop("BIGGO_MEMORY_LIMIT", None)
    start = perf_counter()
    result = subprocess.run(
        [binary, "run", "--threads", "2", query],
        cwd=query.parent,
        env=env,
        capture_output=True,
        timeout=120,
    )
    elapsed = perf_counter() - start
    if result.returncode:
        raise SystemExit(f"{query.stem} failed with status {result.returncode}")
    if not result.stdout.strip():
        raise SystemExit(f"{query.stem} returned no output")
    if expected is not None and result.stdout != expected:
        raise SystemExit(f"{query.stem} output differs from the base warm-up")
    return elapsed, result.stdout


def compare(binaries, query, pairs):
    _, expected = measure(binaries[0], query)
    measure(binaries[1], query, expected)
    # Alternate the first process to reduce bias from frequency and temperature.
    for trial in range(2):
        samples = [[], []]
        for pair in range(pairs):
            first = (pair + trial) % 2
            for index in (first, 1 - first):
                elapsed, _ = measure(binaries[index], query, expected)
                samples[index].append(elapsed)
        base, head = map(median, samples)
        slow = head > RATIO * base and head - base > SECONDS
        status = "retry" if slow and not trial else "slow" if slow else "ok"
        print(
            f"| {query.stem} | {trial + 1} | {base * 1000:.1f} | "
            f"{head * 1000:.1f} | {head / base:.2f}× | {status} |",
            flush=True,
        )
        if not slow:
            return False
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("head", type=Path)
    parser.add_argument("--bench", type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument("--rows", type=int, default=1_000_000)
    parser.add_argument("--pairs", type=int, default=5)
    args = parser.parse_args()
    if args.rows < 1 or args.pairs < 3:
        parser.error("use at least one row and at least three pairs")
    binaries = [args.base.resolve(strict=True), args.head.resolve(strict=True)]
    with TemporaryDirectory(prefix="biggo-benchmark-") as folder:
        work = Path(folder)
        generator = shutil.copyfile(args.bench / "gen.py", work / "gen.py")
        subprocess.run(
            [sys.executable, generator, str(args.rows)], check=True, cwd=work, timeout=180
        )
        converter = shutil.copyfile(args.bench / "to_parquet.bgo", work / "to_parquet.bgo")
        subprocess.run(
            [binaries[0], "run", "--threads", "2", converter],
            cwd=work, check=True, capture_output=True, timeout=120,
        )
        print(f"### Biggo on {args.rows:,} rows, {args.pairs} pairs, two threads\n")
        print("| Query | Trial | Base ms | Head ms | Ratio | Result |")
        print("| --- | ---: | ---: | ---: | ---: | --- |")
        slower = []
        for name in QUERIES:
            filename = f"{name}.bgo"
            query = shutil.copyfile(args.bench / filename, work / filename)
            if compare(binaries, query, args.pairs):
                slower.append(name)
        if slower:
            raise SystemExit("Repeated slowdown in " + ", ".join(slower))


if __name__ == "__main__":
    main()
