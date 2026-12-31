# Working with larger data

Biggo 1.0.0 includes all the milestones below. Run the examples from the root of a source
checkout or extracted archive with the matching `biggo` executable on your PATH.

## Hardware and languages

- [Parallel CPU execution and GPU compute](workflows/compute.md)
- [ข้อมูลภาษาไทย เลขไทย และวันที่ พ.ศ.](workflows/thai.md)
- [Word boundaries, normalization and locale-aware sorting](workflows/languages.md)

Run `biggo run docs/workflows/sales-th.bgo` to read [the multilingual example](workflows/sales-th.csv).
The program uses Thai identifiers, Thai dates, prices and numbers in several writing systems.

## 0.5 — Memory and execution

By default Biggo keeps its in-memory execution strategy. Set a positive number of bytes, for example
`BIGGO_MEMORY_LIMIT=268435456 biggo run report.bgo`, to give the supported operators a soft input
budget of 256 MiB each. The operating system's temporary directory needs free space for uncompressed
data and intermediate merge runs. Use a private temporary directory on an encrypted volume for
sensitive data. The files are anonymous and close on cancellation and on errors.

- A large sort merges sorted Arrow IPC runs. Equal keys keep their input order.
- A keyed aggregation without totals, a partitioned window, and a join on equality keys can
  divide work into 16 hash partitions. A join tests the size of its right input. Each key stays
  together and the result is sorted by original row number. Full joins and joins with a
  one-match check keep their usual strategy.
- A batch, the largest partition, its hash tables and scratch buffers must still fit. Skew,
  overlapping operators and explicit `collect` can exceed the budget. The variable does not
  enforce a process RSS ceiling.
- Large eligible joins build the index in parallel. Parquet scans can retain dictionary codes
  through simple string comparisons and materialize surviving values after filtering.

For reproducible comparisons, run the same program with the variable unset and with a small
budget, on one and several threads. The integration test `cargo test -p biggo-cli --test spill`
does this with the example programs.

## 0.6 — Repeated scans, joins and database filters

Each execution can reuse identical completed CSV, JSON or Parquet scans. The cache is shared by
branches of the same query, including later inputs of a union. It skips lenient reads, standard
input, databases, partial results and failures. The total allowance is 32 MiB or an eighth of
`BIGGO_MEMORY_LIMIT` if smaller, divided over repeated scans. Treat the files as fixed for the
duration of a query. A new execution sees changes. A join uses known row counts and upper bounds
from the plan to decide how many left rows to sample before building the right index.

Database pushdown is opt-in. It can change row order or batch boundaries and thus the last digits
of floating-point sums. Biggo rechecks conditions locally. Unsupported queries use local filtering.

- `BIGGO_POSTGRES_PUSHDOWN=1` sends eligible leading integer or boolean comparisons and boolean
  columns to PostgreSQL. The prepared result types must match the declared integer, boolean and
  text fields. A custom spelling disables the optimization.
- `BIGGO_SQLITE_PUSHDOWN=1` targets simple integer filters on `SELECT * FROM table` with integer
  fields. Dynamic values that need Biggo conversion are kept for the reader.

## 0.7 — Files and data quality

- [Partition or combine a CSV dataset](workflows/partition.md)
- [Read and write objects on S3, GCS and Azure Blob](workflows/cloud.md)
- [Validate a delivery or evolve a CSV schema](workflows/quality.md)

### Incremental processing

Put one input file per delivery into a dedicated folder. Put the program, its outputs and the
checkpoint directory outside that folder. For example, save this as `process.bgo`.

```text
type Sale = { region: string, qty: int }
read_csv<Sale>(args()[0]) |> group(region) |> agg(units = sum(qty)) |> print()
```

Run `biggo incremental inbox checkpoints process.bgo`. For every new or changed regular file
directly in the inbox, Biggo runs the program with the absolute input path as its first argument.
Names are visited in sorted order. Subfolders and symlinks are skipped. A checkpoint is committed
after success and a second content check. Concurrent use of a checkpoint directory fails.

The SHA-256 checkpoint covers input and main program content and paths. It hashes the entire
file, then processes the whole changed file. Imported modules and environment settings are outside
the checkpoint. Use a fresh directory to reprocess after changing them. Removal of a file does
not remove previous results. Keep writes idempotent because a crash after output and before
checkpointing may cause the last file to run again.

## 0.8 — Analysis and diagnostics

- [Summary statistics, approximate aggregates and time buckets](workflows/analytics.md)
- [Interactive dashboard](workflows/dashboard.md)
- [Query profiling](workflows/profile.md)

Run `biggo doctor` to check the local worker and memory settings, temporary storage and optional
rclone availability. It reports enabled SQL options. It does not contact cloud providers.

Run `biggo lineage docs/workflows/sales.bgo` to see JSON Lines for the logical tables consumed by a
program. Each line has an output (`sink`, optional file `path`), a root node number and `nodes`
in input-first order. Each node describes an operation, the IDs of its inputs and its output
columns. File scans include the source path. SQL, server addresses and expression values are
omitted. Paths and column names can still be sensitive.

Like `explain`, lineage interprets the program and can run queries needed by later statements.
It skips table and text writes. Materialization and scalar calculations can break the chain,
so the result describes individual table queries. Use trusted programs.

### Python and R

Both adapters use a local executable. Put it on PATH as `biggo` or set `BIGGO_BIN` to its
absolute path. Pass trusted source. Use program arguments for untrusted values. The transform
helpers send CSV to standard input and read CSV from standard output, so use one output table.
They buffer input and output, return character fields and use empty cells for missing values.
For large jobs use files inside the Biggo program.

```python
# With bindings/python on PYTHONPATH
import biggo
code = 'write_csv(read_csv<{ n: int }>("-") |> derive(double = n * 2), "-")'
print(biggo.transform(code, [{"n": 3}]))
```

```r
source("bindings/R/biggo.R")
code <- 'write_csv(read_csv<{ n: int }>("-") |> derive(double = n * 2), "-")'
biggo_transform(code, data.frame(n = 3))
```

For arbitrary stdout use Python's `biggo.run(source, *args)` or R's
`biggo_run(source, args = character())`. A nonzero CLI exit raises an error.

## 0.9 — Compatibility and diagnostics

`biggo diagnose path` checks files and folders without running programs. Each error is a JSON
line with the fields from `biggo check --format json`, plus a category `code` and recovery
`hint`. The exit status is 1 for diagnostics and 0 for a successful check. Use
`biggo help BG0201` to look up a code. The grouping currently uses diagnostic wording. It
covers common static errors and keeps the original details for other cases.

| Code | What to check |
| --- | --- |
| BG0001 | Source path, read permissions and UTF-8 encoding |
| BG0100 | Other diagnostics. Start with the first reported problem |
| BG0101 | Syntax and paired delimiters |
| BG0201 | Missing name or import |
| BG0202 | Missing input column |
| BG0203 | Function signature or operand types |
| BG0204 | Null handling |
| BG0205 | Import path or cycle |
| BG1001 | Memory and thread settings in `doctor` |
| BG1002 | Temporary file permissions in `doctor` |

[Performance checks](workflows/performance.md) compare answers and timings for the base and
proposed changes. Compare results on the same machine and keep the raw measurements.
