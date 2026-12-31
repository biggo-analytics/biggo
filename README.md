# biggo

biggo is a programming language for data analytics, with a compiler and an engine written in Rust.
A program reads data in as tables, transforms them with pipelines, and prints or writes the result.
Everything is type-checked before the program runs, including the name and type of every column,
and queries run on a columnar engine that uses every core of the machine.

**Status:** version 0.3.0. It works as documented, but the language can still change. Its tests
run on macOS, Linux and Windows; it has been used by hand on macOS (Apple Silicon) only. See the
[known limitations](#known-limitations) and the [roadmap](ROADMAP.md).

This page and the [documentation](docs) describe the code in this repository. Where that is ahead of the
latest release, [CHANGELOG.md](CHANGELOG.md) says what is different, under "Not released yet". The pages
of a release are at its tag, such as [v0.3.0](https://github.com/biggo-analytics/biggo/tree/v0.3.0).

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
- **Fast.** A query over a 5-million-row CSV file takes about 0.15 seconds on an 8-core laptop,
  in the same range as DuckDB and Polars ([Performance](#performance) shows where it is ahead
  and where it is behind). It computes column by column on Apache Arrow, has an optimizer, and
  runs every stage in parallel.
- **Reproducible results.** The result is identical bit for bit, however many threads are used.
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

To build it yourself, you need Rust (tested with 1.99 and with the newest stable version) and the
system's C compiler:

```sh
git clone https://github.com/biggo-analytics/biggo.git && cd biggo
cargo build --release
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

The [VS Code extension](docs/07-tools.md#vs-code) is a file of each release.

## Performance

5 million rows on an Apple M1 Pro with 8 cores, in seconds. biggo's times include process
start-up; the others' do not.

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

These are the times of the code in this repository on 30 December 2026, which is faster than the release
0.2.0. In the 22 queries of TPC-H, which join up to eight tables, biggo gives the same answers as DuckDB
and takes about twice as long.

The method, the detailed results, scaling with thread count, the speed of the VM, and the slow
spots are in [Performance](docs/09-performance.md).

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
| [Roadmap](ROADMAP.md) | What comes next |
| [Changes](CHANGELOG.md) | What is new, and what programs written for an older version may need |

Every example program in the documentation is run by `cargo test`, and the output shown is
compared with the real output.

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
ROADMAP.md        what comes next
CHANGELOG.md      what is new in each version
docs/             documentation and sample data
editors/vscode/   VS Code extension
bench/            benchmarks, and scripts that compare with DuckDB / Polars / CPython
testdata/         sample programs and their expected output (golden files)
```

## Development

```sh
cargo test                     # unit tests, golden files, documentation, CLI
BIGGO_BLESS=1 cargo test       # rewrite the expected output (then read the diff)
cargo clippy --all-targets
cargo fmt
python3 bench/run.py           # benchmarks (build with --release and generate the data first)
```

## Known limitations

- The data of a query that sorts a whole table, uses `window`, joins two large tables, or groups
  into many groups has to fit in RAM (nothing spills to disk yet).
- A `where` in biggo is not made part of the SQL that a database runs: filter a large table in
  the query. Of the database servers, PostgreSQL, MySQL and MariaDB can be read and written.
- There are no `for` or `while` loops (use `map`, `filter`, `fold`, `each`, or recursion), and a
  variable cannot be assigned a new value.
- The VS Code extension is not in the Marketplace, and has to be installed from a file.
- The tests run on macOS, Linux and Windows on every change. On Windows nothing more than the
  tests has been tried.

## Roadmap

The goals, in the order in which they are worked on and with no dates. [ROADMAP.md](ROADMAP.md) lists
every function and feature that is planned, with its priority.

| Goal | Built | Still to come |
| --- | --- | --- |
| 0.2: the standard library | Math, safe conversion, dates, aggregates with totals, window functions, joins with the nearest row, checks of a table, sampling, lists, labels for codes and ranges, number formatting, strings with values in them; CI and prebuilt executables | |
| 0.3: data in and out | `biggo infer`, Excel, many files by a pattern, PostgreSQL and MySQL, time zones, numbers and dates in the form a file has them, objects and lists inside JSON, packed files, appending, standard input and output, Markdown and HTML output | `where` as a part of the SQL |
| 0.4: a language with more reuse | Functions of the program on columns, over any table that has the columns they name, and for values of any type; defaults for parameters; a name for an imported file; a `match` with ranges, records and conditions; comments that an editor shows | |
| 0.5: a faster engine, and data larger than memory | Readers of its own for CSV and JSON, faster keys for `group` and `join`, results made a batch at a time | Queries that run as pipelines, a parallel `join`, a memory limit, spilling to disk |
| 1.0: stable | | A frozen language, fuzzing, random queries compared with DuckDB |

Found a bug, want to propose a feature, or to change something?
[CONTRIBUTING.md](CONTRIBUTING.md) says how.

## License

biggo is released under the [MIT License](LICENSE).
