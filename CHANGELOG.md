# Changes

What is new in each version, and what a program that was written for the one before may need.

## 1.0.0

Biggo 1.0.0 brings together milestones 0.5 through 1.0 under the
[1.x compatibility policy](docs/13-compatibility.md). No new global functions or keywords
are reserved. The archives include [sample reports](docs/12-workflows.md), a
[Thai guide](docs/workflows/thai.md) and the Python and R adapters.

### Upgrading from 0.4.0

Run `biggo version` and `biggo doctor` after installation. Check inferred schemas for
multilingual inputs. Use explicit string fields for codes with leading zeros or local digits.
Use [the compute guide](docs/workflows/compute.md) to check GPU dispatch on your system.
Biggo can run entirely on the CPU. Disk spilling and database prefilters are opt-in.

### Changes

- **0.5** adds an opt-in per-operator memory budget, stable external sorting and partitioned
  execution. Selected numeric joins build their indexes in parallel. Parquet scans can keep
  string dictionaries during filtering.
- **0.6** uses row-count bounds to plan joins, shares identical completed file scans inside one
  query and supports opt-in PostgreSQL and SQLite filters. Keep input files fixed during a query.
- **0.7** adds `incremental`, `partition`, `combine`, `evolve`, `validate` and `cloud`. The cloud
  command uses separately configured rclone remotes.
- **0.8** adds `stats`, `resample`, `dashboard`, `profile`, `lineage`, `doctor` and CSV adapters
  for Python and R. Profiling runs the program, including writes.
- **0.9** adds `diagnose` and code lookup without changing the JSON format of `check`. It also
  adds differential and performance checks, tests handling of malformed input and validates
  complete embedded programs before replacing an existing build.
- **1.0** fixes the set of reserved names for the 1.x line. A CLI argument that cannot be decoded
  as Unicode now gives a usage error.
- The same source line adds parallel CSV conversion and validation, grouped aggregation
  and window optimizations, exact GPU integer predicates and reductions through wgpu,
  and native process counters on macOS and Windows.
- `text` and `transcode` add ICU4X operations and strict conversion of legacy text to UTF-8.
  Typed input now recognizes Unicode decimal digits, Thai month and weekday names and
  Thai booleans. Inference can classify these values differently. Declare numeric-looking
  identifiers as strings to preserve their original spelling.

## 0.4.0

31 December 2026.

Logic is written once and used on any table, files are read in the form in which other programs write
them, and an editor knows a program as well as the checker does. A program written for 0.3.0 runs as
before, except for what stands under "Changed".

### New: the language

- [Strings with values in them](docs/02-language.md#strings): `f"{region}: {qty} pieces"`, which works on
  columns too. A value that can be null is an error before the program runs.
- [Strings of several lines](docs/02-language.md#strings), between `"""`, such as the text of a query. The
  space that sets them in with the program does not belong to them.
- [Patterns](docs/02-language.md#match) of a `match` can be ranges (`1 to 9`), comparisons (`> 9`),
  names (`n => n * 2`) and records (`{ region: "north", qty }`), and an arm can have a condition
  (`n if n % 2 == 0 => ...`). They work on columns too. The checker knows which values are left: a
  `_` is only needed for those, and the message names one of them.
- [`import "lib/shop.bgo" as shop`](docs/02-language.md#a-name-for-the-file) keeps the names of a
  file apart from those of the program, which writes `shop.total(x)`, `shop.rate` and `shop.Sale`.
- [Functions for values of any type](docs/02-language.md#functions-for-values-of-any-type):
  `fn first_of<T>(xs: list<T>) -> T?` works for a list of anything, and
  `fn with_share<T>(t: table<T>)` for every table that has the columns it names, and keeps the
  others.
- [The comment above a declaration](docs/02-language.md#comment) says what it is for: an editor
  shows it with the declaration wherever the name is used, and `:help name` prints both at the
  prompt. For a built-in function an editor shows what the reference says.
- `is_null(x)` takes a list, a record and a map too.

### New: tables

- [`join(b, on = customer_id == id)`](docs/04-tables.md#join) for a key that has a name in each table.
  `left_on` and `right_on` work as before.
- [`join(..., expect = "one")`](docs/04-tables.md#a-join-that-must-not-repeat-rows) stops the program
  where a row has several partners, instead of counting it twice.
- [`join(..., asof = day >= since)`](docs/04-tables.md#the-nearest-row-asof) takes the nearest row: the price
  or the rate that was in force on a day.
- [`agg(..., totals = true)`](docs/04-tables.md#totals) adds a row for each group of groups, and one for the
  whole table.
- [`complete` and `date_range`](docs/04-tables.md#rows-for-what-did-not-happen) add the rows for days,
  months or products without any.
- [Windows by time](docs/04-tables.md#the-last-days-over): `moving_sum(x, over = days(7))` adds up the last 7
  days, however many rows those are. So do `moving_avg`, `moving_min` and `moving_max`, and the new
  `moving_stddev` and `moving_count`.
- [`recode` and `cut`](docs/04-tables.md#labels-for-codes-and-ranges): labels for codes, by a map, and the range
  that a number falls in, as in `cut(age, [0, 18, 65])`. `names[code]` works on a column too.
- `mode(x)`, the value that occurs most often in a group.
- [`assert_unique` and `assert_no_nulls`](docs/04-tables.md#checking-a-table) say in the program what it
  relies on, and [`scalar(t)`](docs/04-tables.md#tables-and-lists-of-records) gives the value of a table
  that has only one.
- `print(t, decimals = 2)` shows every number with a fraction with two digits after the point. `to_markdown`,
  `to_html`, `write_markdown` and `write_html` take `decimals` too.

### New: files

- [Numbers and dates in the form a file has them](docs/05-data-sources.md#numbers-and-dates-in-another-form):
  `read_csv<Invoice>("invoices.csv", decimal = ",", date_format = "%d/%m/%Y")` reads `1.234,50 €` and
  `31/12/2026` straight into `decimal` and `date` columns. `datetime_format` does the same for times,
  and `era = "buddhist"` for Thai years. `read_json` and `read_excel` take these options too.
  [`biggo infer`](docs/07-tools.md#biggo-infer) finds the form and writes it into the call, and the
  message for a value that cannot be read names the option that would read it.
- [`on_error = "null"`](docs/05-data-sources.md#values-that-cannot-be-read) makes null of a value that
  cannot be read, in a column that can hold one. A note at the end of the program says how many there
  are, and where the first is.
- [Packed files](docs/05-data-sources.md#packed-files): CSV, JSON and text packed with gzip or Zstandard is
  read like any other, and written packed if the name ends in `.gz` or `.zst`.
- [`append = true`](docs/05-data-sources.md#adding-to-a-file) in `write_csv`, `write_json` and
  `write_sql` adds the rows to what is there: all of them, or none.
- [Standard input and output](docs/05-data-sources.md#standard-input-and-standard-output):
  `read_csv<T>("-")` and `write_csv(t, "-")`, so that a program can stand between others.
- [Objects and lists inside a JSON file](docs/05-data-sources.md#objects-and-lists-inside-them): the
  name of a column can be the path to its value, as in `customer.name`, and
  `read_json<Item>(path, rows = "items")` makes a row of each object in a list. That is also how the
  answer of a web service is read, which is one object with the rows in one of its lists.
  [`biggo infer`](docs/07-tools.md#biggo-infer) writes the paths, and the list, into the type and
  the call.
- [`explode(tags, json = true)`](docs/04-tables.md#explode-one-row--many-rows) makes a row of each
  item of a JSON list that stands in a column.
- [`json_get(s, "user.name")`](docs/05-data-sources.md#json-inside-a-column) takes a value out of JSON that
  stands in a column of strings. `try_json_get` gives null for a text that is not JSON.
- [`write_excel(t, path, sheet = "Report")`](docs/05-data-sources.md#excel) puts a sheet into a
  workbook that is there already, or replaces the one of that name. The other sheets stay as they
  are, with their formulas, charts and colours.
- [`exists`, `list_files`, `read_text` and `write_text`](docs/05-data-sources.md#files-as-values) work with
  files as values.
- `parse_number` reads an amount whose currency stands outside of its parentheses: `(1,200.00) €`.

### New: tools

- [In an editor](docs/07-tools.md#language-server-and-editors): go to the declaration of a name, find
  its uses, and give it another name in all files at once, which is refused where the program would
  mean something else; the arguments of the function being written; the outline of a file; and beside
  a pipeline the columns that each step gives.
- [The extension for VS Code](docs/07-tools.md#vs-code) is a file of the release, tried in VS Code. The
  settings for [Neovim and Helix](docs/07-tools.md#other-editors) are tried in those, and show the
  columns after each step of a pipeline.
- [Homebrew](README.md#getting-started) installs biggo, on macOS and Linux:
  `brew install biggo-analytics/biggo/biggo`, once this repository is added as a tap.
- [A cookbook](docs/11-cookbook.md): recipes for "How do I ...?", and tables that put SQL and pandas
  beside the biggo for the same thing.
- [`biggo explain --timings`](docs/07-tools.md#where-the-time-goes) runs a program and shows, for each of
  its queries, the rows and the time of every step.
- [`biggo test`](docs/07-tools.md#biggo-test) says how long each test took. `--filter discount` runs only
  the tests with this text in their names, and `--jobs 4` runs four files at the same time.
- [`biggo check --format json`](docs/07-tools.md#biggo-check) prints the errors as lines of JSON, for an
  editor or a script.
- `biggo run --threads 2 report.bgo` sets the number of threads, as the variable `RAYON_NUM_THREADS` does.

### Changed

- The new functions take their names away from a program that declares a function called
  `assert_no_nulls`, `assert_unique`, `complete`, `cut`, `date_range`, `exists`, `json_get`, `list_files`,
  `mode`, `moving_count`, `moving_stddev`, `read_text`, `recode`, `scalar`, `try_json_get` or `write_text`.
- A pattern of a `match` for which the ones above it leave no value, such as the second `1` of
  `match n { 1 => "a", 1 => "b", _ => "c" }`, is an error. Until now it was passed over in silence.
- A `match` can have at most 10,000 patterns.
- An argument of a built-in function that is given twice, as in `join(b, on = id, how = "left", how = "inner")`,
  is an error before the program runs. The second one used to win. So is a column that `rename` gives two
  new names.
- A pattern that cannot read any date, such as `"dd/mm/yyyy"` or `"%d/%m"`, is an error in `parse_date` and
  its like before the program runs. It used to be one for each value, or null in `try_parse_date`.
- `%y` with `era = "buddhist"` reads two digits as a year from 2500 to 2599: `69` is 2569, which is 2026.
- `print(0.00005)` shows `0.00005`, as a table and `to_string` do. It used to show `5e-5`.
- `write_csv` and `write_json` work on all cores, and write a large table more than twice as fast.
- `read_json` finds the objects of a large file that is one array on all cores, and reads it faster.
- An object or a list in a JSON file is read as its text by a column that is a `string`. It used to
  stop the program.
- `biggo infer` names the few values of a column that do not fit its type, and their place.

### Repaired

- `biggo fmt` keeps a function that is the only argument of a call on the line of the call. It used to
  lay it out in one way, and the next time in the other.
- A mistake in a column that `derive` adds is reported once. It used to be reported again wherever a
  later column of the same `derive` uses that one.
- An editor hears of the errors in an imported file, and of their end, also when the file is not
  open and another program has changed it.
- In a file that begins with a byte order mark, as some programs on Windows write one, a message
  counts the columns of the first line without it.

## 0.3.0

31 December 2026.

Results that were wrong without a word are right now. Where biggo cannot know what a program means, it
stops with an error instead of choosing. So some programs that ran with 0.2.0 stop, each with a message
that says what to write. `biggo check` finds the first kind without running anything.

### Programs that may need a change

Found before the program runs:

| A program with | in 0.2.0 | now |
| --- | --- | --- |
| a value that nothing uses: a query without `print`, a line that begins with `-`, `total == 5` for `let total = 5` | dropped the value | an error |
| a column in quotes: `sort("price")`, `window(by = "region")` | took the text, which is the same for every row | an error: write `price` |
| an option of `window` with a slip in its name: `orderby = day` | added a column of that name | an error |
| a date without its `@`: `2026-01-31` | subtracted, 1994 | an error: write `@2026-01-31` |
| a backslash in a name in backticks: `` `a\b` `` | a character like any other | begins an escape such as `\n`, as in a string: write `` `a\\b` `` |
| more than 10,000 steps or operators in one chain | ran, or ended the process | an error |
| `import` of something that is no file, or of more than 16 MB | read it | an error |

Found when the program reads data:

| Data | in 0.2.0 | now |
| --- | --- | --- |
| a time with its offset from UTC, `2026-02-01T03:00:00+07:00` | moved to UTC: 31 January, 20:00 | an error, until [`zone = "Asia/Bangkok"`](docs/05-data-sources.md#times-with-an-offset-from-utc) says by whose clocks to read it |
| a decimal with more than 6 digits after the point | rounded | an error: declare the column `float`, or `string` |
| a number with a fraction in an `int` column of a JSON or Parquet file | cut off | an error: declare the column `float` or `decimal` |
| a number other than 0 and 1 in a `bool` column of a Parquet file or a database | true | an error |
| missing values in a `string` column | read as `""`, or as the word that stands for them | an error: declare the column `string?` |
| values that the list of a `pivot` does not name | left out | an error, until they are named or `others` says what to do with them |
| `NaN` or an infinite number in a `histogram` | bins without a meaning | an error |
| `"1,23,4"` in `parse_number` | 1234 | null, since the marks do not stand between thousands |
| `"31/12/25"` for `%d/%m/%Y` in `parse_date` | the year 25 | an error: `%y` reads two digits |
| the rows that `skip` passes over in `read_excel` | counted from the first row that holds something | counted from the first row of the sheet, as Excel numbers them |

Found elsewhere:

- `write_excel` refuses a name that does not end in `.xlsx`, and to replace a workbook that has other
  sheets, which would be lost.
- A database server on another machine has to prove with its certificate that it is the one that is
  meant. `sslmode=require` (`ssl-mode=REQUIRED` for MySQL) gives the encryption without the proof, as
  before. A server that does not answer is given up after 30 seconds.
- `biggo build` without `-o` does not replace a file that it did not make.
- `biggo explain` runs the queries whose results the program goes on with, instead of going on with
  an empty table.
- Tables print with numbers to the right. `to_markdown` writes `&` and `<` as `&amp;` and `&lt;`.
- The last digits of a sum or an average of `float` can differ from those of 0.2.0. They are still the
  same on any number of threads.

### Repaired

- `sort(b) |> sort(a)` keeps the order by `b` among rows with the same `a`.
- `where(n != 0) |> where(10 % n == 0)` does not divide by zero: a condition stays behind the one that
  guards it.
- A stray `"` in a CSV file of more than 2 MB does not make rows of its own.
- `moving_sum` and `moving_avg` do not carry the rounding of a large number into the rows after it.
- A Parquet file that another program replaces while it is read gives its old rows, and one that is
  written over an error, instead of a mixture of both. So do the other kinds of files.
- A file that another program cuts off does not end the process.
- The data that a file brings along cannot put code into the program that `biggo infer` prints.
- Known holes in the libraries for TLS, Excel, Parquet, SQLite and JSON are closed.

### New

- `zone` for reading, `to_zone` and `to_utc`; `parse_number(s, decimal = ",")`; `others` in `pivot`.
- A CSV column of type `bool` takes `yes` and `no`, `1` and `0`, and the like.
- `biggo infer` takes a pattern for many files, and says which texts stand for a missing value and how
  to read dates and numbers that are written another way.
- `biggo help --list`, and help for keywords and operators. `biggo check` and `biggo fmt` take folders.
- An error of a query comes with the expression that failed, the values of its row, and the function
  that gives null instead. `biggo check` reports several mistakes of one pipeline at once.
- Advice for what people write who come from SQL, Python or pandas.
- Types on hover in a file with errors.

### Faster

The queries of [the benchmark](docs/09-performance.md) take between 12% and 45% less time, and less
memory. Excel files, reports and `assert_eq` of large tables no longer need all of it in memory.

## 0.2.0

9 October 2026. The first version with prebuilt executables.
