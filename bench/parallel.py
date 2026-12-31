"""Measure CPU scaling and check GPU dispatch on an isolated synthetic sales dataset."""

import argparse
import os
from pathlib import Path
from statistics import median
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

INTEGER_QUERY = """type Sale = {
  date: date, region: string, product_id: int, customer_id: int, qty: int, price: float?,
}
read_csv<Sale>("data/sales.csv")
  |> where((qty >= 8 and product_id < 1000) or (qty == 3 and product_id > 700) or customer_id < 100)
  |> agg(total = sum(qty), smallest = min(product_id), largest = max(customer_id), n = count())
  |> print()
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--rows", type=int, default=1_000_000)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--gpu", choices=("on", "auto", "software"), default="auto")
    args = parser.parse_args()
    if args.threads < 2 or args.samples < 1 or args.rows < 1:
        parser.error("use at least two threads and a positive number of rows and samples")
    binary = args.binary.resolve(strict=True)
    bench = Path(__file__).resolve().parent
    with TemporaryDirectory(prefix="biggo-parallel-") as folder:
        work = Path(folder)
        generator = shutil.copyfile(bench / "gen.py", work / "gen.py")
        subprocess.run([sys.executable, generator, str(args.rows)], cwd=work, check=True)
        (work / "integer.bgo").write_text(INTEGER_QUERY, encoding="utf-8")

        def execute(action, query, threads, mode):
            env = os.environ.copy()
            env.pop("BIGGO_MEMORY_LIMIT", None)
            env["BIGGO_GPU"] = mode
            before = perf_counter()
            output = subprocess.check_output(
                [binary, action, "--threads", str(threads), query],
                env=env, cwd=work, timeout=300,
            )
            return output, (perf_counter() - before) * 1000

        print(f"{args.rows:,} rows, median of {args.samples} runs in ms, {args.threads} workers")
        print("| Workload | CPU 1 | CPU parallel | CPU speedup |")
        print("| --- | ---: | ---: | ---: |")
        for name in ["q2_many_groups", "q3_join", "q7_window", "integer"]:
            query = f"{name}.bgo"
            if name != "integer":
                shutil.copyfile(bench / query, work / query)
            modes = [(1, "off"), (args.threads, "off")]
            if name == "integer":
                modes.append((args.threads, args.gpu))
            baseline = execute("run", query, 1, "off")[0]
            if not baseline.strip():
                raise SystemExit(f"missing result in {name}")
            timings = [[] for _ in modes]
            for sample in range(args.samples + 1):
                for i in range(len(modes)):
                    index = (i + sample) % len(modes)
                    output, elapsed = execute("run", query, *modes[index])
                    if output != baseline:
                        raise SystemExit(f"result mismatch in {name}, mode {modes[index]}")
                    if sample:
                        timings[index].append(elapsed)
            a, b = [median(values) for values in timings[:2]]
            print(f"| {name} | {a:.1f} | {b:.1f} | {a / b:.2f}× |", flush=True)
            if name == "integer":
                profile = execute("profile", query, *modes[2])[0].decode("utf-8")
                summary = profile.splitlines()[-1]
                print(f"\nInteger workload with BIGGO_GPU={args.gpu}: {median(timings[2]):.1f} ms")
                print(summary)
                if args.gpu != "auto" and ("dispatches" not in summary or ", 0 dispatches" in summary):
                    raise SystemExit("no compute dispatch, check biggo doctor")


if __name__ == "__main__":
    main()
