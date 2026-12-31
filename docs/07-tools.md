# Tools

See [Workflows](12-workflows.md) for the data commands, diagnostics and optional dependencies.

The `biggo` executable includes the runner, the checker, the REPL, the
formatter, the test runner, the executable builder, and the language server for editors.

```text
usage: biggo <command> [args]

commands:
  run <file> [<arg>...]    run a program; `args()` gives it the arguments
  run -e <code> [<arg>...] run a program given on the command line
  repl                     evaluate code interactively
  check <path>...          report the syntax and type errors of programs
  explain <file> [<arg>...]  show the query plans of a program
  test [<path>...]         run the tests in the `*_test.bgo` files under the paths
  fmt [--check] <path>...  format programs in place, or list those that need it
  infer <file>             print the row type of a data file, to copy into a program
  help <name>              describe a built-in function, a keyword or an operator
  help --list [group]      list the built-in functions by group, or describe those of one
  build <file> [-o <out>]  make a standalone executable of a program
  lsp                      serve an editor over the Language Server Protocol
  parse <file>             print the syntax tree of a program
  cloud <source> <dest>    copy between a file and S3, GCS or Azure Blob
  incremental <dir> <state> <file.bgo>  process new and changed input files
  partition <csv> <key> <dir>  split a CSV by column value
  combine <dir> <out.csv>  combine a partitioned dataset
  evolve <old> <new> <out>  combine CSV files with additive columns
  validate <rules> <csv>   check data quality rules from a JSON file
  text <op> <locale> <csv> <column> <out.csv>  transform or sort multilingual text
  transcode <encoding> <input> <output>  decode a text file to UTF-8
  stats <csv> <column>     summarize a numeric column and estimate quantiles
  resample <csv> <time> <metric> <seconds>  aggregate fixed UTC time buckets
  dashboard <csv> <html>   generate an interactive local report
  profile <file> [<arg>...]  run a program and measure query resource use
  lineage <file> [<arg>...]  show table sources and transformations as JSON Lines
  doctor                   check the local execution environment
  diagnose <path>...       check programs with error codes and hints as JSON Lines
  version                  print the version

options, which stand before the file:
  --threads <n>            worker count for queries, tests, stats, resample, text, validate, evolve
  --timings                explain: run the program, and show the time and the rows of each step
  --filter <text>          test: run only the tests whose file or name has the text in it
  --jobs <n>               test: how many files run at the same time
  --format json            check: print the errors as lines of JSON

A path is a file or a folder, which stands for the programs in it and in the folders below it.
`-` in place of a file is standard input. `fmt -` writes the formatted program to standard
output.
```

| Exit code | Meaning |
| --- | --- |
| 0 | success |
| 1 | the program has an error (syntax, type, or at run time), a test fails, or `fmt --check` finds a file that is not formatted yet |
| 2 | the command is used incorrectly |
| 130 | the program was stopped with Ctrl-C. One that another signal ends has the code that the shell gives for it, such as 143 for `SIGTERM` |

Program output goes to standard output. Errors go to standard error, and so do notes, which say something
about a program that ran, such as how many values of a file
[could not be read](05-data-sources.md#values-that-cannot-be-read). A note does not change the exit code.

## biggo run

```sh
biggo run report.bgo
```

Runs a program. Before the program runs, biggo checks the syntax and types of the whole file (and
of the files it `import`s). If it finds errors, it reports all of them and runs nothing at all. So
a program with a type error can never run halfway and leave a half-written file behind.

Paths to data files in a program are relative to the folder of the `.bgo` file, not the folder you
run the command from.

Whatever follows the file name is passed to the program, which reads it with `args()`:

```sh
biggo run report.bgo 2026-01 north
```

```biggo
let given = args()
let month = if len(given) > 0 { given[0] } else { "2026-01" }
let region = if len(given) > 1 { given[1] } else { "all regions" }
print("report for", month, "in", region)
```

```text output
report for 2026-01 in all regions
```

- `args()` is a `list<string>`: here it is `["2026-01", "north"]`. Run without arguments, as the
  example above is, it is the empty list. Use `to_int`, `to_float` or `to_date` to turn an
  argument into another type.
- Nothing after the file name is taken as an option of `biggo` itself:
  `biggo run report.bgo --help` passes `--help` to the program.
- Asking for an argument that was not given is an error at run time
  (`index 0 is out of range for a list of 0 items`), so look at `len(args())` first.
- `biggo explain` and an executable made by `biggo build` take arguments the same way. In the REPL
  and under `biggo test`, `args()` is empty.

A short program can be given on the command line with `-e`, and a program can come from
standard input with `-` in place of the file. What follows is passed to the program in both
cases:

```sh
biggo run -e 'print(read_csv<{ region: string, qty: int }>("sales.csv") |> count_by(region))'
biggo run -e 'print(to_int(args()[0]) * 2)' 21
cat report.bgo | biggo run - 2026-01 north
```

Paths in such a program are relative to the folder you run the command from. `biggo explain`
and `biggo check` take `-` the same way, and `biggo explain` takes `-e`.

A program can also take its data from standard input and write a table to standard output, to stand
between other commands: see
[Standard input and standard output](05-data-sources.md#standard-input-and-standard-output).

Ctrl-C stops a program, and so does a signal such as `SIGTERM`. A file that it was writing is
removed: under the name that the program gave it, a file is either whole or as it was before.

On a terminal, a table is made to fit the width of the window. Long texts are cut, which `…` shows,
and if that is not enough, columns in the middle are left out and named below the table. In a file or
a pipe, a table is always printed whole.

The engine uses as many threads as the computer has cores. `--threads`, before the file, sets another
number, to leave some of them to others:

```sh
biggo run --threads 2 report.bgo
```

The result is the same, digit for digit, on any number of threads. `biggo explain` and `biggo test` take
the option too. For an executable made by `biggo build`, whose arguments all belong to the program, the
variable `RAYON_NUM_THREADS` does the same.

`today()` and `now()` read the clock of the machine. To run a program as of another moment, for a
report that should come out the same on a later day, set `BIGGO_NOW`:

```sh
BIGGO_NOW=2026-01-31T18:30:00 biggo run report.bgo
```

## biggo check

```sh
biggo check bad.bgo
biggo check reports lib/rates.bgo  # every program in `reports` and the folders below it, and one more
```

Checks syntax and types without running the program. It does not touch data files, so it is fast
and works even when the data is not ready yet. It reports every error it finds in a single pass:

```text
error: cannot apply `>` to int and string
 --> bad.bgo:3:22
  |
3 | print(sales |> where(qty > "5"))
  |                      ^^^^^^^^^

error: the table has no column `amount`; its columns are region, qty
 --> bad.bgo:4:23
  |
4 | print(sales |> select(amount))
  |                       ^^^^^^

2 errors in bad.bgo
```

It fits well in CI or in a pre-commit hook, together with `biggo fmt --check`. Both take any number
of files and folders. In a folder they look for the files named `*.bgo`, but not in the folders
named `target` or `node_modules` and those whose name begins with a dot.

For another program, such as an editor or a script of the CI, `--format json` prints the same errors to
standard output, each as an object on a line of its own:

```sh
biggo check --format json bad.bgo
```

```json
{"file":"bad.bgo","line":3,"column":22,"end_line":3,"end_column":31,"message":"cannot apply `>` to int and string","notes":[]}
{"file":"bad.bgo","line":4,"column":23,"end_line":4,"end_column":29,"message":"the table has no column `amount`; its columns are region, qty","notes":[]}
```

Lines and columns are counted from 1, and columns in characters. The end is the place just after the
error. `notes` are the lines that the other form shows below the source. Of a file that cannot be read
there is only the `file` and the `message`. The exit code is 1 if there is an error, as without the option.

## biggo explain

```sh
biggo explain report.bgo
```

Runs the program in a mode where **no table is printed or written**: at every point where the
program would do that, it prints the plan of the query instead, both the plan as written (`plan`)
and the optimized plan (`optimized plan`). Code that is not about tables runs as usual. A query
whose result the program goes on with, as with `count`, `scalar`, `to_rows` or `collect`, runs once its
plan is printed: what the program does next depends on it. Use it to see whether:

- a filter is pushed down into the step that reads the file (`Scan ... where ...`)
- only the columns that are needed are read (the list after `Scan`)
- `sort` + `take` are combined into a top-n (`Sort: qty desc (first 3)`)

Example output is in [Getting started](01-getting-started.md#see-what-the-engine-will-do).
Inside a program, you can call `explain(table)` to print the plan of a single table.

### Where the time goes

```sh
biggo explain --timings report.bgo
```

With `--timings` the program **really runs**, and the files that it writes are written. In place of each
table that it prints there is the plan that ran, with the number of rows that came out of each step and
the time that it took:

```text
let best = sales
  |> where(qty > 5)
  |> group(customer_id)
  |> agg(revenue = sum(qty * price), orders = count())
  |> sort(desc(revenue))
print(best |> take(10))
write_csv(best, "best.csv")
```

```text
ran in 173.8 ms on 8 threads:
       rows     time
              0.0 ms  Output
         10   0.0 ms    Limit: take 10
         10   1.2 ms      Sort: revenue desc (first 10)
    969,845  87.6 ms        Aggregate: by customer_id; revenue = sum(float(qty) * price), orders = count()
  3,499,140  84.9 ms          Scan csv "sales.csv": customer_id, qty, price where qty > 5

ran in 222.4 ms on 8 threads:
       rows     time
             40.9 ms  Output
    969,845  19.1 ms    Sort: revenue desc
    969,845  81.6 ms      Aggregate: by customer_id; revenue = sum(float(qty) * price), orders = count()
  3,499,140  80.8 ms        Scan csv "sales.csv": customer_id, qty, price where qty > 5
```

Here the two queries read the file and group it all over again. With `let best = collect(sales |> ...)` it
would be done once.

- `time` is the time of the step alone, without that of the steps below it, which it gets its rows from.
  All of them together are the time of the query.
- `rows` are the rows that the step gave to the one above it. For a `Scan` with a filter, they are those
  that passed it.
- `Output` is what became of the rows: a table that was printed, a file that was written, or values that
  the program goes on with.
- `not run` stands before a step that nobody asked for rows, like the last table of a `union` when a
  `take` has enough before it.
- Queries that give the program a value, like `count(t)` or `to_rows(t)`, are shown too, each before
  what the program prints next.

## biggo repl

```text
$ biggo repl
biggo 1.0.0 (:help for commands, Ctrl-D to exit)
>> type Sale = { region: string, qty: int }
>> let sales = read_csv<Sale>("docs/data/sales.csv")
>> sales |> group(region) |> agg(units = sum(qty))
+--------+-------+
| region | units |
+--------+-------+
| north  |    21 |
| south  |    17 |
| east   |     7 |
+--------+-------+
>> sales |> where(qty > "many")
error: cannot apply `>` to int and string
 --> <repl>:1:16
  |
1 | sales |> where(qty > "many")
  |                ^^^^^^^^^^^^
>> count(sales)
10
```

- Each entry is type-checked and then run immediately. The value of an expression is shown in
  literal form (strings have `"`).
- A `let`, `fn`, `type`, or `import` that you enter stays available until the session ends.
- An entry that is not finished (an unclosed bracket, a trailing operator) shows the `..` prompt
  and waits for the next line. Enter a blank line to submit it even though it is not finished. In a string of several lines, a
  blank one belongs to the text.
- An error does not end the session. What you declared earlier is still there.
- File paths are relative to the folder where you started the REPL.
- It accepts input from a pipe: `echo 'print(1 + 1)' | biggo repl` (no prompt).
- On a terminal the line can be edited with the arrow keys, Home and End, and Up and Down bring
  back earlier entries, those of earlier sessions too (they are kept in `~/.biggo_history`).
  Ctrl-C drops the entry being typed, and Ctrl-D leaves.
- Ctrl-C while an entry runs stops it, and the session goes on with everything declared before. If
  the work does not stop within a second, as when a server does not answer, Ctrl-C once more leaves
  the session.

A line that starts with `:` is a command to the REPL itself:

| Command | What it does |
| --- | --- |
| `:help` | Lists these commands |
| `:help <name>` | What a built-in function, a keyword or an operator does, as [`biggo help`](#biggo-help) prints it. For a function, a variable or a type of the session, also `shop.total`, how it is declared and the [comment](02-language.md#comment) above it |
| `:type <expr>` | The type of an expression, without running it; for a table, its columns |
| `:reset` | Forgets every variable, function and type, as in a new session |
| `:quit` | Leaves, as Ctrl-D does |

`exit`, `quit`, `help` and `?` do the same without the colon, unless the session has declared
something of that name.

```text
>> :type sales |> group(region) |> agg(units = sum(qty))
table<{region: string, units: int}>
>> :help starts_with
string:
  starts_with(s, part)
    Returns: bool
    `s` starts with `part`
```

## biggo fmt

```sh
biggo fmt report.bgo other.bgo     # format the files and overwrite them
biggo fmt --check .                # change no files, only print the names of files not yet formatted (exit 1 if any)
biggo fmt - < draft.bgo            # format standard input and print the result, which is what editors call
```

Formats code into one standard style. There are no options to set. Before and after:

```text
type Sale={region:string,qty:int}
let   big=read_csv<Sale>("sales.csv")|>where(qty>5)   // large orders
   |>group(region)|>agg(units=sum(qty),orders=count())
print( big )
```

```text
type Sale = { region: string, qty: int }
let big = read_csv<Sale>("sales.csv")
  |> where(qty > 5)  // large orders
  |> group(region)
  |> agg(units = sum(qty), orders = count())
print(big)
```

The style rules:

- Indentation is 2 spaces. Lines are at most 100 characters long.
- A pipeline that does not fit on one line, or in which the author put a newline, is laid out one
  step per line.
- Arguments that do not fit on one line are laid out one per line, with a trailing `,`.
- A multi-line lambda that is the last argument starts on the same line as the call:
  `each(xs, fn(x) {`
- Every comment is kept. A single blank line between statements is kept (several are collapsed
  into one).
- Unnecessary parentheses are removed, except those the author put around a compound expression
  for clarity.
- Literals are kept as written (`1_000`, `1.50d`), and so is what stands in the braces of a string.
- The lines of a string in `"""` stand one level further in than the line it begins in. Its closing
  quotes go with them, so that the text stays the same.

The formatter guarantees two things, which are tested against every example program in the
project: the meaning of the program does not change (the syntax tree and the comments stay the
same), and formatting again gives the same result.
A file with a syntax error is reported and left untouched.

## biggo test

```sh
biggo test                  # every *_test.bgo file under the current folder
biggo test tests/ lib/      # under the given folders
biggo test pricing_test.bgo # a single file
```

Tests are written in biggo itself:

- A **test file** is a file whose name ends with `_test.bgo`.
- A **test** is a top-level function whose name starts with `test_` and that has no parameters.
- A test passes when it runs to the end without an error. Use `assert` and `assert_eq` to check
  results.

Suppose you have a file `pricing.bgo`:

```biggo check
fn discount(amount: float, percent: float) -> float {
  amount * (1 - percent / 100)
}
```

The test file `pricing_test.bgo` next to it:

```biggo fragment
import "pricing.bgo"

fn test_no_discount() {
  assert_eq(discount(200, 0), 200.0)
}

fn test_half_price() {
  assert_eq(discount(200, 50), 100.0)
}

fn test_rounding() {
  print("discounted:", discount(19.99, 15))
  assert_eq(round(discount(19.99, 15), 2), 17.0)
}
```

```text
$ biggo test
ok    pricing_test.bgo::test_no_discount (0 ms)
ok    pricing_test.bgo::test_half_price (0 ms)
FAIL  pricing_test.bgo::test_rounding (0 ms)
      error: assertion failed: the values differ
        left:  16.99
        right: 17.0
        --> pricing_test.bgo:13:3
         |
      13 |   assert_eq(round(discount(19.99, 15), 2), 17.0)
         |   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
      output:
      discounted: 16.9915

2 passed, 1 failed in 2 ms
```

How it works:

1. Each test file is first run once as a whole (to declare its functions and variables). If this
   step fails, the whole file counts as one failed test.
2. Then the `test_...` functions are called one at a time, in the order they are declared. A test
   that fails does not stop the other tests.
3. What a test prints is captured, and shown only when that test fails.
4. A test file with no `test_...` function counts as one passing test if it runs to the end
   (use this to write script-style tests that have `assert` at the top level).
5. Folders whose names start with `.`, and the folders `target` and `node_modules`, are skipped.

The exit code is 1 if any test fails.

Two options are for a project with many tests:

```sh
biggo test --filter discount   # only the tests that have this text in their name or that of their file
biggo test --jobs 4            # four files at the same time
```

- With `--filter`, the last line says how many tests were left out. If none is left, the exit code is 1:
  a test that was renamed should not look like one that passes.
- With `--jobs`, the files are still reported in their order, each as if it had run alone. Only use it if
  the tests of different files do not write to the same file. The tests of one file always run one after
  the other.

### assert and assert_eq

```biggo
assert(1 + 1 == 2)
assert(len([1, 2]) == 2, "must have two")          // the message shown on failure
assert_eq([1.0, 2.0], [1, 2])                      // deep structural comparison, converts like ==
assert_eq({ name: "a", tags: ["x"] }, { name: "a", tags: ["x"] })
assert_eq(put({ "a": 1 }, "b", 2), { "b": 2, "a": 1 })   // maps ignore the order of keys

// tables: the same columns, and the same rows in order
let totals = from_rows([{ k: "a", v: 1 }, { k: "a", v: 2 }, { k: "b", v: 5 }])
  |> group(k)
  |> agg(total = sum(v))
assert_eq(totals, from_rows([{ k: "a", total: 3 }, { k: "b", total: 5 }]))
print("all passed")
```

```text output
all passed
```

When an assertion fails, the error shows both values or, for tables, the first row that differs:

```biggo error
let got = from_rows([{ id: 1, name: "a" }, { id: 2, name: "b" }])
assert_eq(got |> sort(desc(id)), got)
```

```text output
error: assertion failed: row 1 differs
  left:  {id: 2, name: "b"}
  right: {id: 1, name: "a"}
 --> example.bgo:2:1
  |
2 | assert_eq(got |> sort(desc(id)), got)
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

`assert_eq` compares `float` values exactly: you should `round` computed values before comparing
them. Comparing tables runs the queries on both sides and loads every row, so it suits test-sized
tables.

## biggo build

```sh
biggo build report.bgo             # produces an executable named report
biggo build report.bgo -o bin/app  # choose the name yourself
./report
./report 2026-01 north             # its arguments reach the program as args()
```

Builds an executable that runs the program on its own, with no need for `biggo` or the `.bgo` file
on the target machine.

- The executable is a copy of `biggo` with the source of the program **and of every file it
  `import`s** embedded inside. So its size is the same as `biggo` itself (about 28 MB), no matter
  how small the program is.
- Without `-o`, a file that has the name of the program is replaced only if `biggo build` made it.
- The program is type-checked first. If it has errors, nothing is built.
- At run time, the source is compiled to bytecode again every time, which takes milliseconds.
- Paths to data files in the executable are relative to **the folder you run it from** (there is
  no `.bgo` file to be relative to anymore).
- The whole command line of the executable goes to the program, as `args()`.
- The total size of the embedded source is limited to about 256 KiB.
- On macOS, the executable is ad-hoc signed with `codesign` (requires the Xcode Command Line Tools).
- The executable works on the same operating system and CPU as the `biggo` that built it (no
  cross-compilation).

## biggo infer

```text
$ biggo infer data/sales.csv
type Sales = {
  date: date,
  region: string,
  product: string,
  qty: int,
  price: float?,
}

let sales = read_csv<Sales>("data/sales.csv")
```

Reads a data file and prints the row type that fits it, with the call that reads the file, to
copy into a program. It saves typing the type of every column, and it is the quickest way to see
what is in a file.

| File | What is looked at |
| --- | --- |
| `.csv`, `.tsv`, `.txt`, also with `.gz` or `.zst` after it | The header and the first 10,000 rows. The delimiter is found among `,` `;` tab and `\|` |
| `.json`, `.jsonl`, `.ndjson`, also with `.gz` or `.zst` after it | The first 10,000 objects, of lines, of one array, or of the list in the one object that the file is. A list to look at can be named after the file, as in `biggo infer orders.jsonl items` |
| `.parquet` | The schema in the file, which is exact |
| `.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods` | The first sheet, or the one named after the file, as in `biggo infer book.xlsx Targets`; the other sheets are listed in a comment |
| `.db`, `.sqlite`, `.sqlite3` | The declared columns of the table named after the file, as in `biggo infer shop.db orders` |

How a column of a text file gets its type:

- `int`, `float`, `bool`, `date` or `datetime` if every value in the sample can be read as it;
  otherwise `string`. A column of whole numbers and fractions is `float`.
- Where times have an offset from UTC, as in `2026-01-05T09:30:00+07:00`, the call names a `zone`:
  the fixed offset if all of them have the same one, and `"UTC"` otherwise. Put in the place whose
  clocks count for you.
- A number that starts with a zero, such as a postal code `01000` or a telephone number, is a
  `string`: as a number it would lose the zero. So is one with a plus and seven digits or more.
- A column with an empty field in the sample is nullable (`int?`).
- Dates and numbers that the file writes in [another form](05-data-sources.md#numbers-and-dates-in-another-form),
  as `31/12/2026` or `1.234,50`, get their types too, and the call says which form it is. There is one
  form for all of a file. Where the day or the month may come first, or a comma may stand before a
  fraction or between thousands, a column that can only be read in one way decides for the others.
- Texts such as `N/A`, `-` and `NULL` among numbers, dates and other values that can be read are
  taken for missing values, and the call has them in `nulls`. That option goes for every column, so
  a comment names the columns of other texts that have them too. A country `NA` among other
  countries does not count as a missing value.
- The fields of an object inside another become columns, named by the way to them: ``
  `customer.name`: string ``. A list is a `string` that holds its text, and so is an object with
  more than 100 different fields, whose names are values more likely than not.
- A name that is not a plain word is written in backticks: `` `Order ID`: int ``.
- What is printed is always one type and one `let`, whatever the names in the file are.

Comments above the type say what there is to know besides: that a column has no name or the name of
another, that a JSON field holds a list and how to
[make rows of it](04-tables.md#explode-one-row--many-rows), which forms the call names, and for a
column that stays text although its values stand for something else, the function that reads them:

```text
$ biggo infer orders.csv
// `paid on` holds dates written like 25/12/2568: `date_format` says how they are read, that one as 2025-12-25
// `share` holds numbers written like 12.5%: `decimal` says how they are read, that one as 0.125
// `sent` holds dates that can be read in two ways, such as 02/01/2026: parse_date(sent, "%d/%m/%Y") reads that one as 2026-01-02, and parse_date(sent, "%m/%d/%Y") as 2026-02-01
// `open` holds truth values written like Yes: to_bool(open) reads them
// `boxes` is an int but for "TBD" in line 4: try_to_int(boxes) makes null of that
// "N/A" seems to stand for a missing value, and `nulls` names it
type Orders = {
  `Order ID`: int,
  zip: string,
  `paid on`: date?,
  share: float,
  sent: string,
  open: string,
  boxes: string,
}

let orders = read_csv<Orders>("orders.csv", delimiter = ";", nulls = ["N/A"], decimal = ".", date_format = "%d/%m/%Y", era = "buddhist")
```

A form, or a function, is named only if it reads every value in the sample. Where no column decides what
a value means, both ways are named, as for `sent`: which one is right is for you to say. For a column
like `boxes`, in which a few values do not fit, there is also
[`on_error = "null"`](05-data-sources.md#values-that-cannot-be-read).

A pattern in quotes describes the files that one call reads together:

```text
$ biggo infer "sales/*.csv"
// 12 files match, and the types are those that fit all of them
// `discount` is not in 3 files, such as sales/2026-01.csv, and is left out
type Sales = {
  date: date,
  region: string,
  qty: int,
}

let sales = read_csv<Sales>("sales/*.csv")
```

| Option | Meaning |
| --- | --- |
| `--delimiter <d>` | The delimiter of a CSV file, when it should not be found out; `tab` or `\t` for a tab |
| `--encoding <e>` | The encoding of a CSV file that is not UTF-8, such as `tis-620`. A UTF-16 file with a byte order mark is recognized without it |
| `--skip <n>` | The lines before the header, or the rows of a sheet |
| `--no-header` | The first line is a row. The columns are named `column_1`, `column_2`, and so on; rename them in the type |
| `--nulls <texts>` | The texts that stand for a missing value in this file, with commas between them, as in `--nulls "TBD,unknown"` |

The options that the file needs appear in the `read_csv` call that is printed.

The types are a starting point, to read and correct: a column that is whole numbers in its
first 10,000 rows and has a fraction later fails when the program reads that row, with a message
that names the line and the column. Money read as `float` may be better as `decimal`, and a
column that is null in a later row needs a `?`.

## biggo help

```text
$ biggo help substring
string:
  substring(s, start), substring(s, start, length)
    Returns: string
    The part of `s` that starts at position `start` and runs to the end, or for `length` characters

The full reference, with examples: https://github.com/biggo-analytics/biggo/blob/main/docs/06-builtins.md
```

Prints what the [built-in reference](06-builtins.md) says about a function: how it is called,
what it takes and returns, and what it does. A name with several meanings, such as `sum` (an
aggregate, and a function of lists), has an entry for each. A name that is not a function gets
the names close to it:

```text
$ biggo help substr
biggo help: there is no built-in function `substr`; close to it: substring
```

Keywords and operators have entries too, as in `biggo help match` and `biggo help '??'`.

`biggo help --list` prints the names of all built-in functions by group, and with a part of the
name of a group what each function of the group does:

```text
$ biggo help --list conversions
Conversions:
  to_int(x)
    ...
```

The entries are the tables of the reference, built into the executable, so they are the ones
for the version of biggo that you run.

## biggo parse

```sh
biggo parse report.bgo
```

Prints the syntax tree of a program as an S-expression. Use it to check how the parser reads code
(operator precedence, where a statement ends). For example,
`let total = [1, 2] |> map(fn(n) { n * 2 })` gives:

```text
(let total (|> (list 1 2) (call map (lambda (n) (block (* n 2))))))
```

## Language server and editors

`biggo lsp` is a language server that speaks the Language Server Protocol over standard
input/output. Any editor that supports LSP can use it. Features:

| Feature | Details |
| --- | --- |
| diagnostics | syntax and type errors as you type, from the same checker as `biggo check` |
| hover | what stands under the cursor, in a file with errors too: how a name is declared, with its type and the [comment](02-language.md#comment) above the declaration; what the [reference](06-builtins.md) says about a built-in function; the type of any other expression. The type of a table is the list of its columns at that point in the pipeline |
| types in a pipeline | at the end of each line where a step of a pipeline ends that gives other columns, [what they are](#the-columns-after-each-step) |
| completion | the names that can be written at the cursor: the columns of the table at that point in the pipeline, the fields of a record, the variables, functions and types in scope, the built-in functions, and the keywords. The comment above a declaration, or the entry of the reference, comes with the name |
| arguments | while a call is being written, what the function takes, and which of it stands at the cursor. For a built-in function that is the form that the reference gives |
| definition | goes from a name to where it is declared, in this file or an imported one, and from the path of an `import` to the file |
| references | every place where a variable, a function, a parameter, a type or a named file is used, in all files that can use it. With the cursor on a name, its other places in the file are marked |
| rename | gives what stands at the cursor [another name](#another-name) in all of these places |
| outline | the functions, types with their fields, variables and named imports of the file |
| formatting | formats the whole file with the same formatter as `biggo fmt` |

A file that you `import` is read first from the content that is open in the editor (even if it is
not saved yet). If it is not open, it is read from disk, and read again once it has changed there.
Errors in an imported file are shown on the `import` line of the file you are editing.

### The columns after each step

An editor that shows inlay hints says beside a pipeline what comes out of it. A step that keeps all
columns shows only those that are new, or have another type; one that changes nothing about them,
such as `where` or `sort`, shows nothing. What is too long for the line is shown when the pointer
rests on the hint. With the hints in `«»`, a program looks like this:

```text
sales
  |> where(units > 10)
  |> derive(amount = units * price)  «{..., amount: float}»
  |> group(region)
  |> agg(total = sum(amount), orders = count())  «{region: string, total: float, orders: int}»
  |> sort(desc(total))
```

### Another name

The server looks for the uses of a name in the open files, in all `.bgo` files of the folders that
the editor shows, except in hidden folders, `target` and `node_modules`, and in every file that one
of these imports, wherever it is. It then checks each of these programs with the new name, and
changes nothing when

- the new name is taken: a program would not pass any more, or some name would stand for something else
- a program has a mistake that hides whether a word in it is the name. Mend the mistake first
- the name is that of a column. It comes from the data, or from the call that adds the column; there
  is [`rename`](04-tables.md#selecting-and-creating-columns) for the columns of a table
- a function [for tables of any type](02-language.md#functions-for-values-of-any-type) uses the name
  where a table that it is given can have a column of the same name

In a pattern such as `{ qty }`, which names a value after its field, the field keeps its name:
`{ qty: units }`. A name that is no plain word is written in backquotes.

### Completion

What the server offers depends on where the cursor is. Take this program:

```biggo check
type Sale = { region: string, units: int, price: float }
let sales = read_csv<Sale>("sales.csv")
let big = sales |> where(units > 10) |> derive(amount = units * price)
print(big |> group(region) |> agg(total = sum(amount)) |> sort(desc(total)))
```

With the cursor inside `sum(`, the server offers `region`, `units`, `price` and `amount`, each
with its type: the columns of the table that flows into that stage, including the one that
`derive` added. Inside `desc(` it offers `region` and `total`, the columns that `agg` gives.

| Where the cursor is | What is offered |
| --- | --- |
| in an argument of a table operation, as in `sales \|> where(` | the columns of the table that flows into that stage, each with its type, and then everything that any expression can use |
| where an operation takes only the name of a column, as in `select(` and `join(other, on = ` | the columns and nothing else. For `on`, they are the columns that both tables have |
| after the `.` of a record, as in `row.` | the fields of the record, each with its type |
| in any other expression | the variables in scope and the parameters of the enclosing functions, the nearest first, the functions and types of the file and of the files it imports, the built-in functions, and the keywords |
| at the name of a function that is called, as after `\|>` | functions only |
| where a type is written, as in `let total: ` and `fn top(t: table<` | the declared types and the built-in ones |

The list holds every name that fits the place, and the editor narrows it to what you have typed
so far.

The text does not have to pass the checker, or even parse: a line that is still being typed is
the usual case. The server analyzes a copy of the file in which a name stands at the cursor and
whatever is still open there is closed: brackets, an `if` that has no block yet, a `let` that has
no value yet. A statement elsewhere in the file that does not parse is left out, so only the
names it would declare are missing.

In the braces of a string such as `f"{region}: {`, the server offers what it does outside of one. It
offers nothing where no name can be completed: in the text of a string or in a comment, at the name of
something that is being declared, and in a statement that still does not parse with the cursor filled
in.

### VS Code

The extension provides syntax highlighting, bracket matching, every language server feature above, and
the commands **biggo: Run File**, **biggo: Explain Query Plans of File**, **biggo: Run Tests**. It is
not in the Marketplace: take the file `biggo-vscode.vsix` from the
[latest release](https://github.com/biggo-analytics/biggo/releases/latest), and give it to VS Code:

```sh
code --install-extension biggo-vscode.vsix
```

The extension runs `biggo` from `PATH`, or from the path set in the `biggo.path` setting. Its source is
in the [`editors/vscode`](../editors/vscode) folder, whose README says how to build it.

### Other editors

Neovim 0.11 or later:

```lua
vim.filetype.add({ extension = { bgo = "biggo" } })
vim.lsp.config("biggo", {
  cmd = { "biggo", "lsp" },
  filetypes = { "biggo" },
  root_markers = { ".git" },
})
vim.lsp.enable("biggo")
vim.lsp.inlay_hint.enable() -- the columns after each step of a pipeline
```

Helix, in `~/.config/helix/languages.toml`:

```toml
[language-server.biggo]
command = "biggo"
args = ["lsp"]

[[language]]
name = "biggo"
scope = "source.biggo"
file-types = ["bgo"]
comment-token = "//"
indent = { tab-width = 2, unit = "  " }
language-servers = ["biggo"]
```

and, for the messages of errors beside the text and the columns after each step of a pipeline, in
`~/.config/helix/config.toml`:

```toml
[editor]
end-of-line-diagnostics = "hint"

[editor.inline-diagnostics]
cursor-line = "warning"

[editor.lsp]
display-inlay-hints = true
```

The extension is tried in VS Code, and the settings above in Neovim and Helix, on every change of
biggo: the CI opens a few programs in each editor and asks it for errors, definitions, hints and new
names.
