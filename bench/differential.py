"""Check Biggo's grouped queries against DuckDB on seeded, nullable CSV data."""

import argparse
import csv
import json
from pathlib import Path
import random
import subprocess
from tempfile import TemporaryDirectory

import duckdb


MODES = ("none", "inner", "left", "semi", "anti")


def generate(folder, rng, size):
    # Matching, missing and null keys. These fixed rows also exercise a group
    # in which every amount is missing, regardless of the seed.
    with (folder / "sales.csv").open("w", newline="", encoding="utf-8") as stream:
        write = csv.writer(stream).writerow
        write(["sku", "region", "qty", "amount"])
        for key in (1, None, 1001):
            write([key, "null-only", 0, None])
        labels = [None, "north", "A,B", "east", 'a"b', "กรุงเทพ"]
        for _ in range(size):
            key = None if rng.randrange(10) == 0 else rng.randrange(100)
            amount = None if rng.randrange(4) == 0 else rng.randint(-5000, 5000)
            write([key, rng.choice(labels), rng.randint(-20, 30), amount])
    with (folder / "items.csv").open("w", newline="", encoding="utf-8") as stream:
        write = csv.writer(stream).writerow
        write(["sku", "tier"])
        # Repeated right keys exercise join multiplicity and semi-join deduplication.
        for key in [None, 1, 1, *range(80)]:
            write([key, rng.choice([1, 2, 3, None])])


def programs(rng, mode):
    low, high = rng.randint(-19, -1), rng.randint(1, 29)
    keys = ["region"]
    if mode in ("inner", "left"):
        keys.append("tier")
    if rng.choice([False, True]):
        keys.append("sku")
    if rng.choice([False, True]):
        keys.reverse()
    groups = ", ".join(keys)
    direction = rng.choice(["asc", "desc"])
    biggo = f"""
type Sale = {{ sku: int?, region: string?, qty: int, amount: int? }}
type Item = {{ sku: int?, tier: int? }}
read_csv<Sale>("sales.csv")
  |> where(qty >= {low} and qty < {high})
"""
    sql_join = ""
    if mode != "none":
        biggo += f'  |> join(read_csv<Item>("items.csv"), on = sku, how = "{mode}")\n'
        sql_join = f"{mode} JOIN items USING (sku)"
    biggo += f"""  |> group({groups})
  |> agg(n = count(), present = count(amount), units = sum(qty),
         total = sum(amount), least = min(amount), greatest = max(amount))
  |> sort({direction}(units), {groups})
  |> write_json("-")
"""
    order = ", ".join(f"{key} ASC NULLS LAST" for key in keys)
    sql = f"""
SELECT {groups}, count(*) AS n, count(amount) AS present, sum(qty) AS units,
       sum(amount) AS total, min(amount) AS least, max(amount) AS greatest
FROM sales {sql_join}
WHERE qty >= {low} AND qty < {high}
GROUP BY {groups}
ORDER BY units {direction} NULLS LAST, {order}
"""
    return biggo, sql


def reference(db, sql):
    result = db.execute(sql)
    names = [desc[0] for desc in result.description]
    # write_json omits null fields. Compare complete, ordered arrays of objects.
    return [
        {name: value for name, value in zip(names, row) if value is not None}
        for row in result.fetchall()
    ]


def compare(args, folder, case, mode, program, expected):
    for threads in (1, 4):
        context = f"seed {args.seed}, case {case}, {mode}, {threads} threads"
        run = subprocess.run(
            [args.binary, "run", "--threads", str(threads), "-e", program],
            cwd=folder,
            capture_output=True,
            timeout=120,
        )
        if run.returncode:
            raise SystemExit(f"{context}: Biggo exited {run.returncode}\n{program}")
        actual = [json.loads(line) for line in run.stdout.splitlines()]
        # Compare serialized rows so a changed type (true, 1, 1.0) also fails.
        actual = [json.dumps(row, sort_keys=True) for row in actual]
        oracle = [json.dumps(row, sort_keys=True) for row in expected]
        if not oracle or actual != oracle:
            # Never copy arbitrary program output into a CI workflow command.
            index = next(
                (i for i, (left, right) in enumerate(zip(actual, oracle)) if left != right),
                min(len(actual), len(oracle)),
            )
            raise SystemExit(
                f"{context}: first difference at row {index + 1}; "
                f"expected {len(expected)} rows, got {len(actual)}\n{program}"
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--seed", type=int, default=9047)
    parser.add_argument("--cases", type=int, default=15)
    parser.add_argument("--rows", type=int, default=120_000)
    args = parser.parse_args()
    if args.cases < len(MODES) or args.rows < 1:
        parser.error("use at least five cases and one generated row")
    args.binary = args.binary.resolve(strict=True)
    rng = random.Random(args.seed)
    with TemporaryDirectory(prefix="biggo-differential-") as temp, duckdb.connect() as db:
        folder = Path(temp)
        generate(folder, rng, args.rows)
        db.execute(
            """CREATE TABLE sales AS SELECT * FROM read_csv(?, header=true,
               columns={'sku':'BIGINT','region':'VARCHAR','qty':'BIGINT','amount':'BIGINT'})""",
            [str(folder / "sales.csv")],
        )
        db.execute(
            """CREATE TABLE items AS SELECT * FROM read_csv(?, header=true,
               columns={'sku':'BIGINT','tier':'BIGINT'})""",
            [str(folder / "items.csv")],
        )
        for case in range(args.cases):
            mode = MODES[case % len(MODES)]
            program, sql = programs(rng, mode)
            compare(args, folder, case + 1, mode, program, reference(db, sql))
    print(
        f"{args.cases} queries matched DuckDB {duckdb.__version__} at 1 and 4 threads "
        f"(seed {args.seed}, {args.rows} generated sales rows + 3 fixed rows)."
    )


if __name__ == "__main__":
    main()
