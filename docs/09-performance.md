# Performance

## Measuring Biggo 1.0.0

Run the release build on the target machine. Check the output before drawing conclusions
from timings. These commands use the source checkout and Python 3.

```sh
cargo build --release --locked -p biggo-cli
target/release/biggo doctor
python3 bench/parallel.py target/release/biggo --threads 4 --gpu auto
```

The [parallel benchmark](../bench/parallel.py) compares one worker with the selected
worker count on generated data. It reports median wall time, including process startup.
The integer workload also compares CPU execution and the selected GPU mode. Check the
dispatch count to see whether a GPU actually ran work. Driver initialization, compilation
and data transfer can dominate smaller queries. A software Vulkan adapter can verify the
kernels but cannot establish physical GPU throughput.

- [Compute settings](workflows/compute.md) cover CPU worker counts, GPU eligibility,
  fallback and platform requirements.
- [Profiling](workflows/profile.md) explains the time, memory and I/O measurements.
  It runs the program, including its writes. Counter definitions vary between operating systems.
- [Regression checks](workflows/performance.md) compare two builds on one runner and
  validate generated queries against DuckDB. Record the OS, hardware, data size, settings
  and results for both builds.

## Historical measurements

The tables below record the **0.3.0** benchmarks from 30 December 2026, with separate
comparisons for 0.2.0 and 0.4.0. They describe one machine and those versions of the
engine. The scripts in [`bench/`](../bench) can run the workloads again on a new build.
The historical tables use the best observed time. The newer comparison scripts use medians.

## Summary

5 million rows of data on an Apple M1 Pro with 8 cores:

- Typical analytical queries on a 187 MB CSV (filter + compute + group, join, top-n, pivot, count
  distinct) take **0.13–0.19 seconds**, which is about 26–38 million rows per second, including
  process start-up time and compilation.
- The same query on Parquet takes **0.06 seconds** (79 million rows per second).
- Compared with DuckDB 1.5.6: biggo is faster in 8 of 10 queries (1.2–2.0 times), and slower in 2
  (Parquet 2.7 times, JSON 1.9 times).
- Compared with Polars 2.0.0: biggo is faster in 3 of 10 queries, equal in 3, and slower in 4
  (1.1–1.9 times, and 2.9 times on Parquet).
- In the 22 queries of TPC-H, which join up to eight tables, biggo takes about twice the time of
  DuckDB, and gives the same answers.
- Using 8 cores is about 4 times faster than a single core, and **results are identical bit for
  bit** however many threads are used.
- Ordinary code on the VM is in the same speed class as CPython 3.14 (1.0–1.4 times slower).
- Starting the process and running `print("hello")` takes 7 milliseconds; the type checker handles
  about 510,000 lines per second.

## Machine and method

| | |
| --- | --- |
| Machine | Apple M1 Pro: 8 cores (6 performance + 2 efficiency), 32 GB RAM, internal SSD |
| System | macOS 27.2.1 |
| biggo | 0.3.0, before the last update of its libraries (see "Since then" below), `cargo build --release` (Rust 1.99.0, thin LTO, `codegen-units = 1`) |
| Main libraries | arrow 60.0, parquet 60.0, rayon 1.12, rusqlite 0.44 (bundled SQLite) |
| The other engines | DuckDB 1.5.6 and Polars 2.0.0 on CPython 3.14.7 |

**How biggo is timed**: `bench/run.py` runs `biggo run <query>` as a new process every time and
times it from the start of the process until it exits, so the time **includes** loading the
executable, parsing, type checking, compiling and printing the result. Each query gets 1 warm-up run
and then 5 measured runs, and the best value is reported. Memory is the peak resident set size of
the process (from `wait4`).

**How the other engines are timed**: `bench/compare.py` runs queries with the same meaning in a
Python process that has already imported the libraries, and times only the query itself (best of 3
runs), so the time **does not include** Python start-up and imports. This comparison therefore leans
slightly in favor of the other engines (about 7 milliseconds per query).

**Rounds**: the two scripts took turns, four times each within five minutes, so that all three
engines met the same conditions. The tables have the best time of all rounds and the largest
memory. The VM, the tools and TPC-H were measured in the same way, in rounds of their own.

**Correctness**: the first row of the result from all three engines was compared for every query,
and they match (`float` sums can differ at the 15th–16th decimal place because the order of
addition differs). `bench/run.py` also confirms every time that biggo prints the same result when
run with 8 threads and with 1 thread.

**Caveats**: the machine was not idle during the measurements. Other programs were running (load
average 15–32). Taking the best value reduces the effect, but each number can still vary by about
±10% from one set of measurements to the next. Differences smaller than that should not be treated
as significant, and count as equal below. The measurements were made on one machine, one system, and
one data size.

**Since then**: the libraries were updated on 31 December 2026 to versions without known holes (arrow
60.2, serde_json 1.0.157 and others). Run in turns, the executables from before and after the update
take the same time for every query but two, within a few percent: q6 takes about 28% less, and q8
about 12% more, because the JSON library now checks every value twice.

## Data and queries

`bench/gen.py` generates random data that comes out the same every time (fixed seed):

| File | Contents | Size |
| --- | --- | --- |
| `sales.csv` | 5,000,000 rows: `date`, `region` (8 values), `product_id` (2,000 values), `customer_id` (1 million values), `qty`, `price` (2% are empty) | 187 MB |
| `products.csv` | 2,000 rows: `product_id`, `category`, `cost` | 32 KB |
| `sales.parquet` | `sales.csv` written with `write_parquet` (Snappy) | 65 MB |
| `sales.json` | `sales.csv` written with `write_json` | 500 MB |
| `sales.db` | the first 1,000,000 rows, written with `write_sql` | 42 MB |

| Query | What it does |
| --- | --- |
| q1 | filter on 2 conditions, compute `revenue`, group by `region` and month (96 groups), 3 aggregates, top 5 |
| q2 | group by `customer_id` (1 million groups), 3 aggregates, sort, top 5 |
| q3 | join with `products` (2,000 rows), compute margin, group by `category` |
| q4 | compute `revenue`, then take the 5 largest rows (sorted by 3 keys) |
| q5 | q1 reading from Parquet |
| q6 | `pivot`: totals per month, split into 4 columns by `region` |
| q7 | `window` partitioned by `customer_id` (1 million partitions), ordered by 3 keys: `row_number` and `cumsum` |
| q8 | q1 reading from JSON Lines |
| q9 | `count_distinct` of `customer_id` and `product_id` per `region` |
| q10 | read `price` as `decimal`, then sum `qty * price` exactly |
| q11 | q1 reading from SQLite (1 million rows) |

The program for each query is a `bench/q*.bgo` file.

## biggo results

| Query | 8 cores | 1 core | Speedup | Rows per second (8 cores) | Peak memory |
| --- | --- | --- | --- | --- | --- |
| q1 filter + group (CSV) | 0.141 s | 0.566 s | 4.0x | 35 million | 237 MB |
| q2 group into 1 million groups (CSV) | 0.250 s | 0.774 s | 3.1x | 20 million | 457 MB |
| q3 join + group (CSV) | 0.136 s | 0.477 s | 3.5x | 37 million | 238 MB |
| q4 top 5 (CSV) | 0.130 s | 0.499 s | 3.8x | 38 million | 234 MB |
| q5 q1 on Parquet | 0.063 s | 0.231 s | 3.7x | 79 million | 53 MB |
| q6 pivot (CSV) | 0.189 s | 0.806 s | 4.3x | 26 million | 238 MB |
| q7 window, 1 million partitions (CSV) | 0.376 s | 1.034 s | 2.8x | 13 million | 713 MB |
| q8 q1 on JSON Lines | 0.346 s | 1.443 s | 4.2x | 14 million | 536 MB |
| q9 count distinct (CSV) | 0.145 s | 0.517 s | 3.6x | 34 million | 311 MB |
| q10 decimal sum (CSV) | 0.122 s | 0.465 s | 3.8x | 41 million | 250 MB |
| q11 q1 on SQLite (1 million rows) | 0.248 s | 0.261 s | 1.1x | 4 million | 55 MB |

Observations:

- **CSV is limited by finding and converting the text.** q1, q3, q4 and q9 take similar times
  (0.13–0.15 s) even though they do very different work, because most of the time goes to turning
  the 187 MB CSV into values (about 1.3 GB/s on 8 cores). q5, which does the same work as q1 on
  Parquet, is 2.2 times faster.
- **q10 is faster than q1** even though it uses `decimal`, because it uses one column fewer (it does
  not have to convert `date`): the cost of 128-bit `decimal` arithmetic is very small compared with
  converting the CSV.
- **Memory** for streaming queries (q1, q3, q4, q6) is about 240 MB, most of which is the mapped CSV
  file (pages that have been read count as resident). Queries that must hold the whole table (sort,
  window, many groups) use more, and q7 holds all 5 million rows together with their encoded keys.
- **SQLite** is read on a single thread and converted one value at a time, so it reaches 4 million
  rows per second and does not get faster with more cores.

### Packed files

`sales.csv` as it is, and packed with the `gzip` and `zstd` programs. The query sums `qty * price` per
region for the rows with `qty > 2`:

| File | Size | biggo | Peak memory | DuckDB |
| --- | --- | --- | --- | --- |
| `sales.csv` | 187 MB | 0.11 s | 245 MB | 0.24 s |
| `sales.csv.zst` | 70 MB | 0.36 s | 144 MB | 0.47 s |
| `sales.csv.gz` | 67 MB | 0.49 s | 143 MB | 0.87 s |

One core unpacks the file, and the time is almost all its. The other cores read the rows as they come. A
packed file takes less memory than the plain one, because that is mapped as a whole. For data that is
read more than once, Parquet is as small as a packed file and faster than the plain one.

Dates such as `31/12/2026` and numbers such as `1.234,50` take 1.2 times as long to read as the usual
forms do. That is still faster than reading them as text and converting them in the program with
`parse_date` and `parse_number`, which takes 1.9 times as long.

## Compared with DuckDB and Polars

Times are in seconds, and lower is better. Bold marks the fastest in each row.

| Query | biggo | DuckDB 1.5.6 | Polars 2.0.0 | biggo vs DuckDB | biggo vs Polars |
| --- | --- | --- | --- | --- | --- |
| q1 filter + group | 0.141 | 0.261 | **0.139** | 1.9x faster | equal |
| q2 group into 1 million groups | 0.250 | 0.294 | **0.133** | 1.2x faster | 1.9x slower |
| q3 join + group | 0.136 | 0.258 | **0.120** | 1.9x faster | 1.1x slower |
| q4 top 5 | **0.130** | 0.262 | **0.130** | 2.0x faster | equal |
| q5 Parquet | 0.063 | 0.023 | **0.022** | 2.7x slower | 2.9x slower |
| q6 pivot | 0.189 | 0.257 | **0.124** | 1.4x faster | 1.5x slower |
| q7 window | **0.376** | 0.444 | 0.457 | 1.2x faster | 1.2x faster |
| q8 JSON Lines | 0.346 | **0.183** | 0.540 | 1.9x slower | 1.6x faster |
| q9 count distinct | **0.145** | 0.282 | 0.181 | 1.9x faster | 1.2x faster |
| q10 decimal sum | **0.122** | 0.235 | 0.129 | 1.9x faster | equal |

A frank reading of the results:

- biggo is in **the same class** as the two leading engines: no query is more than 3 times apart.
- **On CSV, biggo is faster than DuckDB** in every query, and about as fast as Polars, except when
  there are very many groups (q2) or many sums at once (q6).
- **On Parquet both others are clearly faster**, and on JSON DuckDB is.
- biggo's numbers include process start-up time (7 ms), which affects q5 the most: after subtracting
  it, biggo is still about 2.5 times slower.

### Queries over many tables: TPC-H

[`bench/tpch`](../bench/tpch) has the 22 queries of the TPC-H benchmark, and a program that makes its
eight tables with values of our own. `check.py` there answers the same questions in SQL with DuckDB.
At size 1, which is 6 million lines of orders in Parquet files:

- **All 22 answers are the same.** With the tables of size 0.01, this is also one of the tests of
  biggo, on 1 and on 7 threads.
- biggo takes 2.1 seconds for all of them together, and DuckDB 1.0 seconds. By query, biggo takes
  between 1.2 times (q01, sums over most of the lines) and 4.1 times as long (q21, three passes over
  the lines), and about twice as long in the middle.

## Scaling with thread count

| Query | 1 thread | 2 threads | 4 threads | 8 threads |
| --- | --- | --- | --- | --- |
| q1 | 0.565 s | 0.302 s | 0.167 s | 0.139 s |
| q2 | 0.779 s | 0.487 s | 0.291 s | 0.260 s |
| q3 | 0.474 s | 0.268 s | 0.155 s | 0.132 s |
| q4 | 0.503 s | 0.272 s | 0.156 s | 0.125 s |
| q5 | 0.232 s | 0.133 s | 0.078 s | 0.069 s |

- 1 → 2 threads is 1.6–1.9 times faster, and 1 → 4 is 2.7–3.4 times faster: the parts that can run
  in parallel scale well.
- 4 → 8 gains only a further 1.1–1.25 times, for two reasons: 2 of the 8 cores of the M1 Pro are
  efficiency cores, which are much slower, and other programs were competing for cores during the
  measurements. On an idle machine where every core is a performance core, this number should be
  better, but that was not measured.
- The measured version built join indexes and merged small aggregations on one thread.
  Biggo 1.0.0 can build eligible numeric and date join indexes in parallel.

Set the number of threads with `--threads n`, or with the variable `RAYON_NUM_THREADS=n`.

## Virtual machine

Code that does not work on tables runs on a bytecode VM (no JIT). Here it is compared with CPython
3.14.7 running equivalent programs (`bench/vm_compare.py`; the CPython times do not include
interpreter start-up, the biggo times do):

| Program | What it does | biggo | CPython 3.14 | biggo memory |
| --- | --- | --- | --- | --- |
| `vm_fib` | `fib(32)`: 7 million function calls | 0.317 s | 0.238 s | 9 MB |
| `vm_loops` | `map` / `filter` / `fold` over 3 million elements, with closures | 0.385 s | 0.361 s | 287 MB |
| `vm_records` | 300,000 records, strings, `match`, maps | 0.156 s | 0.114 s | 82 MB |

The VM is in the same speed class as CPython: equal in loops, 1.3 times slower in function calls,
and 1.4 times slower in record/map work. This speed is intentional: the heavy work of a
data-analysis program should be in table operations, which are hundreds of times faster than the VM
per row. The VM is there to tie queries together.

`vm_loops` uses 287 MB because a list of 3 million values takes 24 bytes per value, and there are
3 lists alive at the same time.

## Tools

| Task | Time | Rate |
| --- | --- | --- |
| process start-up + running `print("hello")` | 6.8 ms | — |
| `biggo check` on a 27,997-line program (4,000 functions) | 55 ms | 510,000 lines/second |
| `biggo fmt` on the same program | 54 ms | 515,000 lines/second |
| CSV → Parquet, 5 million rows | 0.80 s | 6.3 million rows/second |
| CSV → JSON Lines, 5 million rows | 1.43 s | 3.5 million rows/second |
| CSV → CSV, 4 columns, 5 million rows | 0.40 s | 12 million rows/second |
| CSV → CSV packed with Zstandard, the same rows | 1.0 s | 5 million rows/second |
| CSV → CSV packed with gzip, the same rows | 2.5 s | 2 million rows/second |
| CSV → SQLite, 1 million rows | 0.75 s | 1.3 million rows/second |

The type checker is fast enough for the language server to re-analyze the whole file on every
keystroke.

## What makes it fast

1. **Computing one column at a time, not one row at a time**: a column expression becomes calls to
   Arrow kernels on contiguous arrays of 32,768 rows, where the CPU can process several values per
   instruction (SIMD), and no bytecode is interpreted per row.
2. **Types are known at compile time**: the engine does not need to check the type of a value at run
   time, and it can choose type-specific accumulators in advance.
3. **The optimizer**: filters are applied while the file is being decoded, parts of a Parquet file
   that a filter rules out are not read, unused columns are not converted, `sort` + `take` becomes a
   top-n, and `take` stops the file read.
4. **Parallel work.** Workers decode independent chunks, filter and project several batches
   at once, aggregate small runs of batches and sort large inputs in parallel.
5. **No unnecessary copies**: files are mapped into memory, batches are passed along by reference
   count, and selecting columns does not copy data.
6. **A single executable that starts fast**: there is no runtime to start, so it takes 7 ms from
   command to result.

### Since 0.2.0

The executables of 0.2.0 and 0.3.0, run in turns on the same data. Both print the same values.

| Query | 0.2.0 | 0.3.0 | 0.2.0, 1 core | 0.3.0, 1 core | Memory, 0.2.0 | Memory, 0.3.0 |
| --- | --- | --- | --- | --- | --- | --- |
| q1 filter + group (CSV) | 0.215 s | 0.145 s | 0.924 s | 0.554 s | 272 MB | 234 MB |
| q2 group into 1 million groups (CSV) | 0.391 s | 0.247 s | 1.411 s | 0.761 s | 534 MB | 455 MB |
| q3 join + group (CSV) | 0.227 s | 0.133 s | 0.955 s | 0.471 s | 285 MB | 234 MB |
| q4 top 5 (CSV) | 0.243 s | 0.134 s | 0.944 s | 0.504 s | 388 MB | 233 MB |
| q5 q1 on Parquet | 0.073 s | 0.064 s | 0.263 s | 0.233 s | 71 MB | 51 MB |
| q6 pivot (CSV) | 0.246 s | 0.191 s | 1.034 s | 0.806 s | 273 MB | 233 MB |
| q7 window, 1 million partitions (CSV) | 0.495 s | 0.385 s | 1.370 s | 1.019 s | 825 MB | 694 MB |
| q8 q1 on JSON Lines | 0.448 s | 0.355 s | 1.867 s | 1.438 s | 582 MB | 533 MB |
| q9 count distinct (CSV) | 0.217 s | 0.138 s | 0.860 s | 0.511 s | 347 MB | 310 MB |
| q10 decimal sum (CSV) | 0.176 s | 0.128 s | 0.772 s | 0.467 s | 295 MB | 245 MB |
| q11 q1 on SQLite (1 million rows) | 0.350 s | 0.249 s | 0.364 s | 0.271 s | 54 MB | 52 MB |

What changed:

- **Readers of its own** for CSV and JSON find the fields of a block first, and then convert only the
  columns that the query wants.
- **Keys as they are**: `group` and `join` hold a single number, date or text as such, not as bytes
  that are made for every row.
- **A top-n keeps only the best rows of each batch**, and does not hold the whole table first.
- **Parquet**: row groups that the filter rules out are not read, and of the others the columns of
  the filter are decoded first.
- **Results a batch at a time**: a sort, a window and a join hold each row once, and Excel files,
  reports and `assert_eq` go through a table instead of building all of it.

0.4.0 takes as long as 0.3.0 for these queries and for the programs of the VM: run in turns, they differ
by 3% at most. It writes CSV and JSON on all cores, and reads a JSON file that is one array on all cores
too: 114 MB in 0.12 seconds, instead of 0.23.

## Slow spots and limitations

The historical comparison identified several workloads worth measuring again.

| Workload | Earlier observation | What to check in 1.0.0 |
| --- | --- | --- |
| Parquet (q5) | 2.7–2.9 times slower than DuckDB and Polars | Selected string filters retain dictionary codes. Grouping can still materialize strings. |
| Grouping (q2, q6) | 1.9 and 1.5 times slower than Polars | Key distribution, number of groups and width of the aggregate list affect how well workers share the load. |
| JSON (q8) | 1.9 times slower than DuckDB | Compare decoding with the same data in columnar form. |
| Multi-table joins | TPC-H took roughly twice as long as DuckDB overall | Check join sizes, eligibility for parallel index builds and time spent in repeated scans. |
| SQLite (q11) | Rows were read on one thread before filtering | A selected filter may move into the SQL with explicit opt-in. Reading the returned rows is still serial. |

The 1.0.0 engine can [spill selected operations to disk](12-workflows.md). The
threshold is per operator. The largest partition, hash tables and scratch space must
still fit in memory. Skewed keys can concentrate work in one partition. The optimizer
uses rules and row-count bounds and preserves the specified join order. The bytecode
VM interprets ordinary code.

## Writing fast programs

- For repeated scans of a large CSV, measure the cost of converting it to Parquet once
  and reading the smaller set of projected columns in later queries.
- Keep calculations on tables with `derive` and `agg` when possible. Converting a large
  table to rows for a loop adds allocation and VM work.
- Prefer `map` and `filter` when constructing lists. In a `fold`, `xs + [x]` copies
  the list on every step.
- Biggo can reuse a complete, identical file scan within a query. To materialize a table
  for several separate queries, select the necessary columns before `collect`. Budget
  memory for the full result.
- When the output order and join kind allow, put the smaller of two large tables on the
  right. A small left input can also reduce the amount of data held during a join.
- When filtering database rows, specify the condition in SQL or check whether a supported
  [pushdown setting](12-workflows.md) applies. Preserve the ordering required by your query.
- Use `decimal` when a fixed number of decimal places matters. Use `float` when binary
  floating-point precision fits the calculation.
- Inspect the optimized plan with `biggo explain file.bgo`. For a timed run, use
  [`biggo explain --timings file.bgo`](07-tools.md#where-the-time-goes).

## Reproducing the results

For a historical comparison, use the relevant source revision and the versions listed
under [Machine and method](#machine-and-method). The commands below regenerate benchmark
files under `bench/data`. Use a clean benchmark directory.

```sh
cargo build --release --locked -p biggo-cli

python3 bench/gen.py 5000000                    # sales.csv, products.csv
target/release/biggo run bench/to_parquet.bgo
target/release/biggo run bench/to_json.bgo
target/release/biggo run bench/to_sqlite.bgo

python3 bench/run.py                            # all of biggo's tables (a few minutes)
python3 bench/run.py --only vm --runs 10        # select a subset: queries, scaling, vm, tools

pip install duckdb polars
python3 bench/compare.py                        # the same queries in DuckDB and Polars
python3 bench/vm_compare.py                     # the VM programs in CPython

target/release/biggo run bench/tpch/gen.bgo 1   # the tables of TPC-H, 250 MB
python3 bench/tpch/check.py                     # its queries in biggo and DuckDB
```

`bench/data/` takes about 800 MB and is not kept in version control.
