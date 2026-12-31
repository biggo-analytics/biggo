# Getting started with biggo

biggo is a language for data analysis. A program is a single file (`.bgo`) that reads data in as tables,
transforms the tables with a pipeline (`|>`), and then prints or writes the result. The language checks
all types before the program runs, including the name and type of every column, so if you mistype a
column name, you find out before a single row of data has been read.

This page takes you from installing biggo to running your first program.

## Install

On macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/biggo-analytics/biggo/main/install.sh | sh
biggo version
```

This puts the latest release in `~/.local/bin`, after checking it against the checksums of the release.
If your shell then does not find `biggo`, add that folder to your `PATH`. `BIGGO_INSTALL` names another
folder, and `BIGGO_VERSION` a certain release:

```sh
curl -fsSL https://raw.githubusercontent.com/biggo-analytics/biggo/main/install.sh \
  | BIGGO_INSTALL="$HOME/bin" BIGGO_VERSION=v0.4.0 sh
```

With [Homebrew](https://brew.sh), which then also brings later releases with `brew upgrade`:

```sh
brew tap biggo-analytics/biggo https://github.com/biggo-analytics/biggo
brew install biggo-analytics/biggo/biggo
```

For Windows, download `biggo-x86_64-pc-windows-msvc.zip` from the
[releases](https://github.com/biggo-analytics/biggo/releases), and put the `biggo.exe` in it into a folder
of your `PATH`.

biggo is a single executable. You do not need to install a database or any other library.

These pages describe the code in the repository. Where that is ahead of the latest release,
[Changes](../CHANGELOG.md) says what is different, under "Not released yet". To have that too,
[build it yourself](#build-it-yourself). The pages of a release are at its tag, such as
[v0.4.0](https://github.com/biggo-analytics/biggo/tree/v0.4.0/docs).

### Build it yourself

You need:

- A current version of Rust, which you can install from <https://rustup.rs> (the project uses edition 2024,
  and is tested with Rust 1.99 and with the newest stable version)
- The system C compiler (used to build the SQLite that is bundled with biggo). On macOS, this is the
  Xcode Command Line Tools

```sh
git clone https://github.com/biggo-analytics/biggo.git && cd biggo
cargo build --release
cp target/release/biggo ~/.local/bin/
```

Always use `--release` when you measure speed or use biggo for real work. A debug build is tens of
times slower.

## Your first program

Create the file `hello.bgo`:

```biggo
let name = "biggo"
print("hello,", name)
print(1 + 2 * 3, 7 / 2, [1, 2, 3])
```

Then run `biggo run hello.bgo`. You get:

```text output
hello, biggo
7 3.5 [1, 2, 3]
```

`print` takes any number of values and separates them with a space when it prints. `/` always produces
a float (`7 / 2` is `3.5`).

## Your first data analysis program

The examples in this documentation use the file [`data/sales.csv`](data/sales.csv). To follow along, make
a folder `data` beside your program, and save these lines in it as `sales.csv`:

```text
date,region,product,qty,price
2026-01-05,north,widget,10,2.5
2026-01-17,north,gadget,3,10.0
2026-01-20,south,widget,0,2.5
2026-02-02,south,gadget,5,
2026-02-14,north,widget,7,2.5
2026-02-20,east,gizmo,2,99.9
2025-12-30,east,widget,4,2.5
2026-03-01,south,widget,12,2.5
2026-03-09,east,gadget,1,10.0
2026-03-15,north,gizmo,1,100.0
```

This program computes the total sales of each region:

```biggo
// Declares which columns each row of the file has, and their types
type Sale = { date: date, region: string, product: string, qty: int, price: float? }

let sales = read_csv<Sale>("data/sales.csv")

sales
  |> where(qty > 0)
  |> derive(revenue = qty * (price ?? 0.0))
  |> group(region)
  |> agg(total = sum(revenue), orders = count())
  |> sort(desc(total))
  |> print()
```

```text output
+--------+-------+--------+
| region | total | orders |
+--------+-------+--------+
| east   | 219.8 |      3 |
| north  | 172.5 |      4 |
| south  |  30.0 |      2 |
+--------+-------+--------+
```

You can read it from top to bottom:

1. `type Sale = {...}` declares the row type. `price: float?` means this column can be empty (the file
   has a row with no price). For a file of your own, `biggo infer file.csv` prints this
   declaration, worked out from what is in the file
2. `read_csv<Sale>(...)` gives a table whose columns follow `Sale`. The file path is relative to the
   location of the program file, not to the directory where you run the command
3. `a |> f(b)` is `f(a, b)`. The table on the left is passed as the first argument of the function on
   the right
4. `where` selects rows, `derive` adds columns, `group` + `agg` summarize by group, `sort` sorts
5. `price ?? 0.0` means "use `price` if it has a value, and use `0.0` if it is null"

A table in biggo is *an instruction that has not run yet* (lazy). The whole pipeline is combined into
a single plan, optimized, and run only when it reaches `print`: it reads only the columns that are used,
filters rows while reading the file, and uses every core of the machine.

## Errors are caught before the program runs

Try mistyping a column name:

```biggo error
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("data/sales.csv")
print(sales |> where(quantity > 0))
```

```text output
error: there is no column or variable `quantity`; the table has date, region, product, qty, price
 --> example.bgo:3:22
  |
3 | print(sales |> where(quantity > 0))
  |                      ^^^^^^^^
```

This error comes from the type checker. The data file has not been opened at all. If you only want to
check a program without running it, use `biggo check hello.bgo`.

## Try things line by line with the REPL

`biggo repl` opens an interactive mode. Type an expression and you see its value immediately. Variables
and functions that you declare stay available until you exit:

```text
$ biggo repl
biggo 0.4.0 (:help for commands, Ctrl-D to exit)
>> let x = 2
>> x * 21
42
>> fn double(n: int) -> int { n * 2 }
>> [1, 2, 3] |> map(double)
[2, 4, 6]
>> [x, x + 1] |>
..   print()
[2, 3]
```

If a line is not finished (for example, a parenthesis is still open, or the line ends with `|>`), the
REPL waits for the next line automatically.

## See what the engine will do

`biggo explain hello.bgo` prints the plan of every table that the program prints or writes, instead of
printing or writing it: first the plan as written, then the optimized one:

```biggo explain
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
read_csv<Sale>("data/sales.csv")
  |> where(qty > 0)
  |> group(region)
  |> agg(units = sum(qty))
  |> print()
```

```text output
plan:
  Aggregate: by region; units = sum(qty)
    Filter: qty > 0
      Scan csv "data/sales.csv": date, region, product, qty, price
optimized plan:
  Aggregate: by region; units = sum(qty)
    Scan csv "data/sales.csv": region, qty where qty > 0
```

The optimized plan reads only 2 of the 5 columns and applies the `qty > 0` filter in the file-reading
step itself.

## Where to go next

| To learn about | Read |
| --- | --- |
| "How do I ...?", and what the SQL or the pandas that you know is in biggo | [Cookbook](11-cookbook.md) |
| Syntax, variables, functions, `if`, `match`, lambdas | [The language](02-language.md) |
| All data types and the type conversion rules | [The type system](03-types.md) |
| `where`, `group`, `join`, `window`, `pivot`, and so on | [Working with tables](04-tables.md) |
| CSV, Excel, Parquet, JSON, SQLite, PostgreSQL, MySQL | [Data sources](05-data-sources.md) |
| Every built-in function | [Built-in reference](06-builtins.md) |
| `run`, `check`, `explain`, `test`, `fmt`, `infer`, `help`, `build`, and editors | [Tools](07-tools.md) |
| How the compiler works | [Architecture](08-architecture.md) |
| Benchmark results and how they are measured | [Performance](09-performance.md) |
| The formal grammar | [Grammar](10-grammar.md) |
| What is new, and what older programs may need | [Changes](../CHANGELOG.md) |

`biggo help round` describes a built-in function without leaving the terminal, and `biggo help --list`
names them all.
