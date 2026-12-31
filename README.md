# biggo

biggo is a programming language for data analytics, with a compiler and an engine written in Rust.
A program reads data in as tables, transforms them with pipelines, and prints or writes the result.
Everything is type-checked before the program runs, including the name and type of every column,
and the columnar engine can distribute work across CPU cores.

The [Biggo 1.0.0 workflow guide](docs/12-workflows.md)
covers disk-backed execution, file processing, data quality, statistics, dashboards and profiling.
See [CPU and GPU execution](docs/workflows/compute.md), [multilingual text](docs/workflows/languages.md)
and [ข้อมูลภาษาไทย](docs/workflows/thai.md) for the hardware settings and language examples.
See the [compatibility policy](docs/13-compatibility.md) and [known limitations](#known-limitations).

Upgrading from 0.4.0? Read the [changes to type inference and execution](CHANGELOG.md#100).
Run `biggo version` to check your installation and `biggo doctor` to see available resources.

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }

read_csv<Sale>("docs/data/sales.csv")
  |> where(qty > 0 and date >= @2026-01-01)
  |> derive(revenue = qty * (price ?? 0.0))
  |> group(region, month = month(date))
  |> agg(total = sum(revenue), orders = count())
  |> sort(desc(total))
  |> take(3)
  |> print()
```

```text output
+--------+-------+-------+--------+
| region | month | total | orders |
+--------+-------+-------+--------+
| east   |     2 | 199.8 |      1 |
| north  |     3 | 100.0 |      1 |
| north  |     1 |  55.0 |      2 |
+--------+-------+-------+--------+
```

## Highlights

- **Errors are caught before the program runs.** The whole language is statically typed: a
  misspelled column name, a mismatched type, or a null you forgot to handle is a compile error
  with a location and a hint, before a single row of data is read.
- **No guessing about data.** A number that does not fit its column, a time with an offset from UTC and
  no word on how to read it, or a row that a `pivot` has no column for is not rounded, moved or left
  out. It stops the program, with a message that names the place and says what to write.
- **Parallel execution.** The optimizer plans columnar queries on Apache Arrow. Large scans,
  joins, groups and windows can use multiple workers. Eligible integer comparisons and
  aggregations can use a compatible GPU. Check the [compute guide](docs/workflows/compute.md)
  for supported operations and how to verify that a kernel actually ran.
- **Reproducible results.** Changing the thread count preserves the results for deterministic
  programs with fixed, ordered inputs.
- **A small but complete language.** Functions, also for values of any type or for any table,
  lambdas, `match`, records, maps, lists, `import`, `decimal` for money, `datetime` and `duration`
  for time, regular expressions, and program arguments.
- **Reads and writes several formats.** CSV (any delimiter, encodings such as TIS-620, files
  with titles or without a header, numbers and dates such as `1.234,50` and `31/12/2569`), Excel,
  Parquet, JSON, SQLite, PostgreSQL and MySQL, many files at once by a pattern, files packed with
  gzip or Zstandard, and standard input and output.
  `biggo infer` writes the row type of a file for you.
- **All the tools in one executable.** A runner, a REPL, a formatter, a test runner, a language
  server for [VS Code, Neovim, Helix](docs/07-tools.md#language-server-and-editors) and others, and a
  builder of standalone executables.

## Getting started

On macOS and Linux, this puts the latest release in `~/.local/bin`, after checking it against the
checksums of the release. The [releases](https://github.com/biggo-analytics/biggo/releases) also have an
executable for Windows.

```sh
curl -fsSL https://raw.githubusercontent.com/biggo-analytics/biggo/main/install.sh | sh

biggo run hello.bgo          # run a program
biggo repl                   # try things one line at a time
biggo check hello.bgo        # type-check only
```

Or with [Homebrew](https://brew.sh):

```sh
brew tap biggo-analytics/biggo https://github.com/biggo-analytics/biggo
brew install biggo-analytics/biggo/biggo
```

To build this release, use a current stable Rust toolchain and the system's C compiler.

```sh
git clone --branch v1.0.0 https://github.com/biggo-analytics/biggo.git && cd biggo
cargo build --locked --release -p biggo-cli
cp target/release/biggo ~/.local/bin/      # or anywhere on your PATH
```

Read on: [Getting started](docs/01-getting-started.md)

## The language at a glance

Ordinary code: functions, lambdas, `match`, records and strings with values in them:

```biggo
fn tier(score: int?) -> string {
  match score {
    null => "no score"
    100 => "full marks"
    >= 50 => "pass"
    _ => "fail"
  }
}

let students = [
  { name: "Ann", score: 100 },
  { name: "Bo", score: 45 },
  { name: "Cy", score: null },
]
each(students, fn(s) { print(f"{s.name}: {tier(s.score)}") })

let passed = filter(students, fn(s) { (s.score ?? 0) >= 50 })
print(map(passed, fn(s) { s.name }), len(passed))
```

```text output
Ann: full marks
Bo: fail
Cy: no score
["Ann"] 1
```

Money and time: `decimal` has no floating-point error, and subtracting one `datetime` from
another gives a `duration`:

```biggo
print(0.1 + 0.2, 0.1d + 0.2d)

let start = @2026-01-31T22:30:00
let stop = @2026-02-01T01:15:30
print(stop - start, start + hours(36), to_date(stop))
```

```text output
0.30000000000000004 0.3
02:45:30 2026-02-02T10:30:00 2026-02-01
```

Tables: joins, windows, pivots and statistics:

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("docs/data/sales.csv")

// units per product, one column per region
print(sales |> group(product) |> pivot(region, ["north", "south", "east"], sum(qty)) |> sort(product))

// the best-selling product of each region
sales
  |> window(by = region, order = desc(qty), place = row_number())
  |> where(place == 1)
  |> select(region, product, qty)
  |> sort(region)
  |> print()

print(describe(sales |> select(qty, price)))
```

```text output
+---------+-------+-------+------+
| product | north | south | east |
+---------+-------+-------+------+
| gadget  |     3 |     5 |    1 |
| gizmo   |     1 |  null |    2 |
| widget  |    17 |    12 |    4 |
+---------+-------+-------+------+
+--------+---------+-----+
| region | product | qty |
+--------+---------+-----+
| east   | widget  |   4 |
| north  | widget  |  10 |
| south  | widget  |  12 |
+--------+---------+-----+
+--------+--------+-------+-------+--------------------+--------------------+-----+--------+-------+
| column | type   | count | nulls |               mean |             stddev | min | median |   max |
+--------+--------+-------+-------+--------------------+--------------------+-----+--------+-------+
| qty    | int    |    10 |     0 |  4.5               |  4.034572812303401 | 0.0 |    3.5 |  12.0 |
| price  | float? |     9 |     1 | 25.822222222222223 | 42.14584136595739  | 2.5 |    2.5 | 100.0 |
+--------+--------+-------+-------+--------------------+--------------------+-----+--------+-------+
```

The type of a table is tracked through the whole pipeline:

```biggo error
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
read_csv<Sale>("docs/data/sales.csv")
  |> group(region)
  |> agg(units = sum(qty))
  |> where(product == "widget")
  |> print()
```

```text output
error: there is no column or variable `product`; the table has region, units; the function of that name is called, as in `product(...)`
 --> example.bgo:5:12
  |
5 |   |> where(product == "widget")
  |            ^^^^^^^
```

After `agg` the table has only `region` and `units`. The compiler knows this, and says so before
anything runs.

Tests are written in the same language (`biggo test` runs every `test_...` function in the
`*_test.bgo` files):

```biggo
fn total(amounts: list<float>) -> float { fold(amounts, 0.0, fn(sum, x) { sum + x }) }

fn test_total() {
  assert_eq(total([1.5, 2.5]), 4.0)
  assert_eq(total([]), 0.0)
}
test_total()
print("ok")
```

```text output
ok
```

## Tools

| Command | What it does |
| --- | --- |
| `biggo run file.bgo` | Runs a program; `biggo run -e '...'` runs one given on the command line |
| `biggo repl` | Interactive mode, with line editing, history, `:type` and `:help` |
| `biggo check paths` | Reports syntax and type errors without running the programs. A path is a file or a folder |
| `biggo explain file.bgo` | Shows each query's plan before and after optimization, in place of its result; with `--timings`, the rows and the time of each step |
| `biggo test [path]` | Runs the tests in `*_test.bgo` files, all or those that `--filter` names |
| `biggo fmt [--check] paths` | Formats code, or lists the files that need it |
| `biggo build file.bgo -o app` | Builds a standalone executable |
| `biggo infer data.csv` | Prints the row type of a data file, or of all files that a pattern matches, and the call that reads it |
| `biggo help substring` | What a function, a keyword or an operator does; `biggo help --list` names them all |
| `biggo lsp` | Language server for editors: errors as you type, completion, hover, go to definition, rename, the columns after each step of a pipeline, formatting |

See [Tools](docs/07-tools.md) for all commands. To try a report in a source checkout or
extracted release, put the binary on your PATH and run

```sh
biggo run --threads 4 docs/workflows/sales-th.bgo
biggo profile docs/workflows/sales.bgo
biggo lineage docs/workflows/sales.bgo
biggo dashboard docs/workflows/sales-th.csv sales-th.html
```

The [VS Code extension](docs/07-tools.md#vs-code) is a file of each release.

## Performance

Historical results for **biggo 0.3.0** on an Apple M1 Pro with 8 cores and 5 million rows,
measured on 30 December 2026 in seconds. Only biggo's measurements include process start-up.

| Query | biggo | DuckDB 1.5.6 | Polars 2.0.0 |
| --- | --- | --- | --- |
| Filter + group (CSV) | 0.14 | 0.26 | 0.14 |
| Group into 1 million groups (CSV) | 0.25 | 0.29 | 0.13 |
| Join + group (CSV) | 0.14 | 0.26 | 0.12 |
| Top 5 by a computed value (CSV) | 0.13 | 0.26 | 0.13 |
| Filter + group (Parquet) | 0.06 | 0.02 | 0.02 |
| Pivot (CSV) | 0.19 | 0.26 | 0.12 |
| Window over 1 million partitions (CSV) | 0.38 | 0.44 | 0.46 |
| Filter + group (JSON Lines) | 0.35 | 0.18 | 0.54 |
| Count distinct (CSV) | 0.15 | 0.28 | 0.18 |
| Decimal sum (CSV) | 0.12 | 0.24 | 0.13 |

To compare two builds of Biggo 1.x or check an upgrade, use the
[regression and DuckDB checks](docs/workflows/performance.md). For thread scaling
and device selection, see [CPU and GPU execution](docs/workflows/compute.md).

## Documentation

| Page | Contents |
| --- | --- |
| [Getting started](docs/01-getting-started.md) | Installing, a first program, the REPL |
| [The language](docs/02-language.md) | Syntax, variables, functions, lambdas, `if`, `match`, lists, records, maps, `import` |
| [The type system](docs/03-types.md) | Every type, nullable types, conversions, type inference |
| [Working with tables](docs/04-tables.md) | `where` `select` `group` `agg` `join` `window` `pivot`, statistics and more |
| [Data sources](docs/05-data-sources.md) | CSV, Excel, Parquet, JSON, SQLite, PostgreSQL, MySQL, many files at once, packed files, standard input and output |
| [Built-in reference](docs/06-builtins.md) | Every built-in function |
| [Tools](docs/07-tools.md) | Every command, `biggo test`, the formatter, editors |
| [Architecture](docs/08-architecture.md) | How the compiler and the engine work, and how to add a feature |
| [Performance](docs/09-performance.md) | Benchmarks, method, limitations |
| [Grammar](docs/10-grammar.md) | The formal grammar |
| [Cookbook](docs/11-cookbook.md) | "How do I ...?": recipes, and SQL and pandas beside the biggo for the same thing |
| [Workflows](docs/12-workflows.md) | Memory budgets, SQL options, incremental files, cloud transfers, analytics, Python and R |
| [Compatibility](docs/13-compatibility.md) | The 1.x language and CLI policy, release checks and safe operations |
| [Roadmap](ROADMAP.md) | What comes next |
| [Changes](CHANGELOG.md) | What is new, and what programs written for an older version may need |

`cargo test` checks annotated Biggo examples and their expected output, as well as both
sales reports with one and four workers. See [release checks](docs/13-compatibility.md#before-tagging)
for integrations that require additional software.

## Project layout

```text
crates/
  biggo-syntax/   lexer, parser, AST, diagnostics
  biggo-types/    type checker, HIR
  biggo-plan/     schemas, logical plans, optimizer
  biggo-exec/     execution engine on Apache Arrow
  biggo-eval/     bytecode compiler, virtual machine, sessions
  biggo-fmt/      formatter
  biggo-lsp/      language server
  biggo-cli/      the biggo command
bindings/         Python and R adapters
ROADMAP.md        what comes next
CHANGELOG.md      what is new in each version
docs/             documentation and sample data
editors/vscode/   VS Code extension
bench/            benchmarks, and scripts that compare with DuckDB / Polars / CPython
testdata/         sample programs and their expected output (golden files)
```

## Development

```sh
cargo test --locked --workspace --no-fail-fast
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
python3 bench/run.py           # benchmarks (build with --release and generate the data first)
```

## Known limitations

- [Disk spilling](docs/12-workflows.md) is opt-in. A batch, the largest hash partition and
  working buffers must still fit in memory. The configured budget applies per operator.
- PostgreSQL and SQLite can prefilter selected queries when enabled. For other filters, including
  MySQL, put the restriction in the SQL if the server should do the work.
- Cloud transfers require a configured rclone remote. Partitioning and the analysis commands
  currently take CSV files.
- There are no `for` or `while` loops (use `map`, `filter`, `fold`, `each`, or recursion), and a
  variable cannot be assigned a new value.
- The VS Code extension is not in the Marketplace, and has to be installed from a file.
- Native CI covers Linux, macOS and Windows. GPU availability depends on the driver and
  hardware. CPU execution is available on all three systems.

## Roadmap

[ROADMAP.md](ROADMAP.md) tracks the implementation milestones and the remaining work.

| Goal | Built | Still to come |
| --- | --- | --- |
| 0.2: the standard library | Math, safe conversion, dates, aggregates with totals, window functions, joins with the nearest row, checks of a table, sampling, lists, labels for codes and ranges, number formatting, strings with values in them; CI and prebuilt executables | |
| 0.3: data in and out | `biggo infer`, Excel, many files by a pattern, PostgreSQL and MySQL, time zones, numbers and dates in the form a file has them, objects and lists inside JSON, packed files, appending, standard input and output, Markdown and HTML output | Additional SQL predicates |
| 0.4: a language with more reuse | Functions of the program on columns, over any table that has the columns they name, and for values of any type; defaults for parameters; a name for an imported file; a `match` with ranges, records and conditions; comments that an editor shows | |
| 0.5 | Disk-backed sort and partitioning, parallel numeric joins, filtering dictionary-encoded Parquet | Whole-process memory accounting |
| 0.6 | Join size estimates, query-local scan reuse, selected SQL filters | File statistics and join reordering |
| 0.7 | Incremental processing, CSV evolution and partitions, cloud transfers, validation | Direct range reads from object stores |
| 0.8 | Profile, lineage, doctor, statistics, resampling, dashboards, Python and R | More input formats for the analysis commands |
| 0.9 | Benchmark checks, randomized comparisons with DuckDB, diagnostic categories | More precise compiler-generated error codes |
| 1.0 | Reserved name baseline and compatibility policy | Complete the release checklist on every supported platform |

Found a bug, want to propose a feature, or to change something?
[CONTRIBUTING.md](CONTRIBUTING.md) says how.

## License

biggo is released under the [MIT License](LICENSE).
