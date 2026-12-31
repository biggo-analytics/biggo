# Checking for performance regressions

The Performance workflow runs on pull requests that touch the Rust workspace, benchmarks or the workflow itself. It checks out the base and head commits separately and builds both release binaries on the same Linux runner with stable Rust and their locked dependencies. The head's comparison script uses the base's data generator and query files so edits to the workloads take effect after merge. The job summary reports process wall times in milliseconds.

- The default dataset contains one million generated sales rows and a product lookup table. Each process uses two threads.
- The queries cover filtering and grouping (q1), many groups (q2), a join (q3), a Parquet scan (q5) and a window (q7). The base binary writes the shared Parquet file before timing begins. Each program prints a small result.
- Each binary runs once to warm up. Every run must succeed and print exactly the same nonempty output as the base warm-up. A changed answer or output format needs investigation even when timings improve.
- Each trial takes the median of five runs per binary. The script alternates which binary runs first. A head median more than 35% **and** more than 10 ms slower triggers a second trial. Exceeding both thresholds again fails the job. One-off slow trials remain visible in the summary.
- A timeout or command error fails the comparison. A passing job establishes only that these five programs did not trigger the checks. Runner load, CPU scaling and other workloads can still affect results.

## Reproduce locally

Use two release binaries built for the same machine. From the repository root, run

```sh
python3 bench/regression.py /path/to/base/biggo /path/to/head/biggo
```

Use `--bench /path/to/base/bench` to select another copy of the generator and query files. All data is generated in a temporary directory. The script leaves any existing `bench/data` alone.

For a quick check of the harness, run the same binary twice with fewer rows and pairs.

```sh
python3 bench/regression.py target/debug/biggo target/debug/biggo --rows 10000 --pairs 3
```

Use release builds and the default sample size when investigating a real slowdown. Recheck on an idle machine and inspect `biggo explain --timings` for the affected query before attributing the change to one operator.

## Compare query results with DuckDB

With the Python package `duckdb==1.4.4` installed, run

```sh
python3 bench/differential.py target/release/biggo --cases 15 --rows 120000 --seed 9047
```

The script generates a temporary sales file with the requested number of random rows plus three fixed rows, and a lookup file with duplicate and missing keys. It varies filter bounds, grouping columns and sort direction across five query forms. Each cycle includes a grouped scan and an inner, left, semi and anti join. At least five cases are required to cover all forms.

Every case compares the full sorted result from Biggo on one and four threads with DuckDB. It checks group keys, row counts, non-null counts, integer sums and extrema. Nullable fields are omitted from the expected JSON to match Biggo's output. All groups have explicit tie breakers. Results use exact integer comparisons, so this check does not cover floating-point rounding. Reproduce a failure using the same seed, row count, case count and Python environment. The error reports the first different row and the generated Biggo program.
