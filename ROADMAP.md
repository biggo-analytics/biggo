# biggo roadmap

This roadmap describes Biggo **1.0.0**, the work leading up to it and proposals for
future versions. See the [changelog](CHANGELOG.md), [workflow guide](docs/12-workflows.md)
and [1.x compatibility policy](docs/13-compatibility.md).

- The milestones describe implementation order. See the
  [release list](https://github.com/biggo-analytics/biggo/releases) for published tags.
- Unchecked items include extensions to features that already work for a narrower set of inputs.
- The names and signatures in the [catalog](#catalog) are proposals. They can change when the
  feature is built, and the documentation of the built feature is what counts.

## Contents

- [Where things stand](#where-things-stand)
- [Principles](#principles)
- [Releases at a glance](#releases-at-a-glance)
- [Order of work](#order-of-work)
- [Catalog](#catalog)
  - [1. Expressions, math and safe conversion](#1-expressions-math-and-safe-conversion)
  - [2. Dates and times](#2-dates-and-times)
  - [3. Strings and formatting](#3-strings-and-formatting)
  - [4. Aggregates](#4-aggregates)
  - [5. Window functions](#5-window-functions)
  - [6. Table operations](#6-table-operations)
  - [7. Lists, maps and records](#7-lists-maps-and-records)
  - [8. Getting data in and out](#8-getting-data-in-and-out)
  - [9. Output and reports](#9-output-and-reports)
  - [10. Language](#10-language)
  - [11. Tooling](#11-tooling)
  - [12. Engine](#12-engine)
  - [13. Stability](#13-stability)
- [Not planned for now](#not-planned-for-now)
- [Feedback](#feedback)

## Where things stand

The core language and the CLI have separate feature sets. A CSV workflow available as a command
may still be listed below as a proposal for the language.

| Area | Implemented in the 1.0.0 source |
| --- | --- |
| Language | Static typing throughout, functions, lambdas, `match`, lists, records, maps, `import`, functions of the program on columns, functions over any table that has the columns they name, functions for values of any type |
| Types | `int` `float` `bool` `string` `date` `datetime` `duration` `decimal`, and a nullable form of each |
| Library | About 260 built-in functions: math, safe conversion, dates and calendars, strings and regular expressions, aggregates, window functions, lists and maps |
| Tables | `where` `select` `derive` `group` + `agg` `join` (7 kinds) `sort` `window` `pivot` `unpivot` `explode` `union` `intersect` `except` `distinct` `sample`, and statistics (`corr` `linreg` `describe` `histogram`) |
| Data sources | CSV (configurable delimiter and encoding, titles, no header, texts for null, numbers and dates in another form), Excel, Parquet, JSON (lines or one array), SQLite, PostgreSQL, MySQL, many files by a pattern, files packed with gzip or Zstandard, standard input; `biggo infer` writes the row type of a file |
| Output | `print`, Markdown and HTML, and a `write_` function for CSV, Excel, Parquet, JSON Lines, SQLite, PostgreSQL and MySQL; rows added to a file or a table; standard output |
| Engine | Arrow batches, rule-based optimization, parallel CPU execution and [GPU acceleration](docs/workflows/compute.md) for selected integer operations |
| Data workflows | Incremental processing by file, CSV validation, additive schema evolution, partitioning and cloud transfers through rclone |
| Analytics | Time buckets, descriptive statistics, approximate cardinality and quantiles, local HTML dashboards, Python and R adapters |
| Languages | [Thai dates and numbers](docs/workflows/thai.md), Unicode decimal digits, transcoding, [word segmentation, normalization and locale-sensitive sorting](docs/workflows/languages.md) |
| Tools | Runner, checker, REPL, formatter, test runner, standalone builds, language server, inference, profiling, diagnostics, lineage and environment checks |
| Testing | Reference examples, golden files, 22 TPC-H queries, seeded mutations, damaged input, generated queries, CPU and shader comparisons and optional integration tests |

### Current limits

- Spilling is opt-in. A single large key can dominate a partition, and some operations
  still need all their rows in RAM.
- SQL pushdown covers selected PostgreSQL and SQLite filters. SQL Server remains unsupported.
- GPU use depends on eligible batches, an available adapter and its driver. The CPU handles
  the other operations. Measure on your target machine with the
  [performance guide](docs/09-performance.md).
- CI targets Linux, macOS and Windows. Native tests, cross-target checks and physical GPU
  measurements provide different evidence. Check job results for the relevant revision.
- The VS Code extension can be installed from a VSIX file.

## Principles

No new work may break any of these. When two of them conflict, the one listed first wins.

1. **Errors are caught before the program runs.** The name and type of every column must be
   checkable at compile time. A feature that makes the type of a table known only at run time
   does not go into the core language.
2. **Results are reproducible.** The same query on the same data gives the same result, bit for
   bit, for any number of threads.
3. **Engine speed comes before convenience in writing the engine**, when the two pull apart.
4. **Examples are checked.** Add documentation and tests for new features. Keep the
   executable reference examples in sync with their output.
5. **One executable contains the core tools.** The runner, formatter, test runner and
   language server share one binary. Optional integrations can require other software.

## Releases at a glance

| Release | Goal | What it contains | State |
| --- | --- | --- | --- |
| 0.2 | **The standard library.** What an analyst expects a data tool to have built in | Catalog sections 1 to 7, plus CI and prebuilt binaries from section 11 | released |
| 0.3 | **Data in and out.** Read data where it lives, and hand results on | Sections 8 and 9 | released |
| 0.4 | **A language with more reuse.** Write logic once, use it on any table | Section 10 | released |
| 0.5 | Memory and execution | IPC spill paths, parallel index build and Parquet filtering | implemented with limits |
| 0.6 | Query planning | Adaptive join sampling, reuse of file scans, SQL filters | implemented with limits |
| 0.7 | Data workflows | Cloud transfers, incremental files, validation, CSV evolution and partitions | implemented |
| 0.8 | Analytics and diagnostics | Statistics, resampling, dashboard, profile, doctor, lineage, Python and R | implemented |
| 0.9 | Reliability | Error categories, mutation and differential tests, benchmark CI | implemented |
| 1.0 | Compatibility and execution | 1.x name baseline, parallel CPU and GPU paths, multilingual workflows | implemented in source |

The [release criteria](docs/13-compatibility.md#before-tagging) cover compatibility,
platform tests, integration checks, performance, security and packaging.

## Order of work

The table records the order of implementation. For a language feature, check type rules,
scalar and column behavior, null handling and diagnostics. Include an executable example
in the [built-in reference](docs/06-builtins.md) and review the performance comparison.

| # | Package | Catalog | Why here | Status |
| --- | --- | --- | --- | --- |
| 1 | Expressions, math, safe conversion, raw strings | [1](#1-expressions-math-and-safe-conversion) | The smallest pieces, used by everything after. `try_to_int` and its family end the "one bad value stops the query" problem | done |
| 2 | Dates and times | [2](#2-dates-and-times) | Almost every real data set is grouped by period, or holds dates that are not written the ISO way | done |
| 3 | Aggregates | [4](#4-aggregates) | Quantiles, conditional counts and joined strings are in every report | done |
| 4 | Window functions | [5](#5-window-functions) | Growth, running totals and gap filling for time series | done |
| 5 | Table operations | [6](#6-table-operations) | `count_by`, sampling, set operations, checks on data quality | done |
| 6 | Strings and formatting | [3](#3-strings-and-formatting) | Numbers formatted for people, and the string functions that SQL and spreadsheets have | done |
| 7 | Lists, maps and records | [7](#7-lists-maps-and-records) | Ordinary code catches up with what tables can do | done |
| 8 | CI, prebuilt binaries, the extension tried in VS Code | [11](#11-tooling) | Completes 0.2. It can be done at any point, since nothing else depends on it | done, except that the extension is not in the Marketplace |
| 9 | `biggo infer`, the remaining CSV and JSON layouts, many files, `env` | [8](#8-getting-data-in-and-out) | Removes the first obstacle of a new user: writing every column type by hand | done |
| 10 | Excel | [8](#8-getting-data-in-and-out) | Where most analysts' data is | done |
| 11 | Output: more rows, Markdown, HTML | [9](#9-output-and-reports) | Results that go into a document or a message | done |
| 12 | PostgreSQL and MySQL | [8](#8-getting-data-in-and-out) | Completes 0.3 | done |
| 13 | User-defined functions on columns, tables with extra columns | [10](#10-language) | Enables reuse across tables with different schemas | done |
| 14 | The rest of the language | [10](#10-language) | Completes 0.4 | done |
| 15 | Engine speed and spilling to disk | [12](#12-engine) | Completes 0.5 | per-operator budget and spill paths implemented, whole-process accounting open |
| 16 | Query planning | [12](#12-engine) | 0.6 | reuse and SQL filters for supported query shapes |
| 17 | Data workflows | [8](#8-getting-data-in-and-out) | 0.7 | file workflows and cloud transfers |
| 18 | Analytics and diagnostics | [11](#11-tooling) | 0.8 | CLI workflows and language adapters |
| 19 | Reliability | [13](#13-stability) | 0.9 | diagnostic categories, generated queries and benchmark CI |
| 20 | Compatibility, parallel execution and languages | [12](#12-engine), [13](#13-stability) | 1.0 | see the compatibility policy and current limits |

## Catalog

Everything biggo should have, by area. Each table lists what is missing. The line above it lists
what exists, for context.

Priority: **Must** is something every data tool has, and whose absence people hit in their first
week. **Should** is commonly expected. **Later** is useful but not part of the baseline.

Every scalar function works on a single value and on a column, and gives null for a null argument
unless its row says otherwise.

### 1. Expressions, math and safe conversion

Exists: `+ - * / %`, comparisons, `in` and `not in`, `and` `or` `not`, `??`, `if`, `match`,
`is_null`, `abs` `round` `trunc` `floor` `ceil` `sqrt` `sign` `div` `pow` `exp` `ln` `log10` `log2`
`log`, `greatest` `least` `clamp` `between`, `recode` `cut`, `is_nan` `is_finite`, `pi` and the
trigonometric functions, `to_int` `to_float` `to_decimal` `to_string` `to_date` `to_datetime` `to_bool` and the
`try_` form of each, `parse_number`, `null_if`, raw strings, strings with values in them.

- [x] `in` and `not in`, `greatest` and `least`, `null_if`, the `try_` conversions and `to_bool`
- [x] `pow`, `exp`, `ln`, `log10`, `log2`, `log`, `sign` (which keeps the type of its argument),
      `div`, `trunc`, `clamp`, `between`, `is_nan`, `is_finite`, `pi` and trigonometry
- [x] `parse_number`, and raw strings such as `r"\d+"`
- [x] Strings with values in them, `f"total: {x}"`, and strings of several lines, between `"""`
- [x] `hash`, a stable number for a value
- [x] `recode`, which replaces codes by labels with a map, and `cut`, the range that a number falls in

### 2. Dates and times

Exists: date and datetime literals, `year` `month` `day` `hour` `minute` `second`, `to_date`
`to_datetime`, `days` `hours` `minutes` `seconds`, `total_seconds` `total_minutes` `total_hours`
`total_days`, adding and subtracting dates and durations, `today` `now`, `weekday` `week` `quarter`
`day_of_year` `month_name` `day_name` `is_weekend`, `start_of_week` `start_of_month`
`start_of_quarter` `start_of_year` `end_of_month`, `add_days` `add_months` `add_years`,
`days_between` `months_between` `years_between`, `make_date` `make_datetime`, `format_date`
`parse_date` `parse_datetime` and their `try_` forms (with Buddhist-era years), `time_bucket`,
`to_unix` `from_unix`, `fiscal_year`, `buddhist_year`, `to_zone` `to_utc`.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| `add_business_days(d, n)`, `business_days_between(a, b)`, with a table of holidays | | Working-day arithmetic | Later |

- [x] `today` and `now`, the parts of a date (`weekday`, `week`, `quarter`, `day_of_year`, names),
      the first and last days of periods, and `time_bucket`
- [x] Thai month and weekday names, Unicode decimal digits and Buddhist calendar
      conversions. See [ข้อมูลภาษาไทย](docs/workflows/thai.md).
- [x] Calendar arithmetic: `add_days`, `add_months`, `add_years`, and the `_between` functions
- [x] `make_date`, `make_datetime`, `format_date`, `parse_date`, `parse_datetime` and the `try_`
      forms, with `era = "buddhist"` for Thai dates; `fiscal_year`, `to_unix`, `from_unix`
- [x] Time zones: `zone` when reading, without which a time with an offset from UTC is an error,
      and `to_zone` and `to_utc`

### 3. Strings and formatting

Exists: `length` `lower` `upper` `title` `trim` `trim_left` `trim_right` `contains` `starts_with`
`ends_with` `index_of` `like` `substring` `left` `right` `replace` `split` `split_part` `pad_left`
`pad_right` `repeat` `reverse` `concat` `format_number` `format_percent` `sha256` `md5`
`regex_match` `regex_extract` `regex_replace` `regex_count`, `json_get`, and `+`. Tables print with their
columns lined up by display width, for Thai and other scripts too.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| `levenshtein(a, b)`, `similarity(a, b)` | `int`, `float` | How alike two strings are, for matching names that are spelled differently | Later |
| `normalize(s)`, `remove_accents(s)` | `string` | One Unicode form for text that looks the same | Later |

- [x] `substring`, `replace`, `split`, `split_part`, `pad_left`, `pad_right`, `index_of`
- [x] Regular expressions: `regex_match`, `regex_extract`, `regex_replace`, `regex_count`
- [x] `format_number`, `format_percent`, `concat`, `like`
- [x] `trim_left`, `trim_right`, trimming other characters, `left`, `right`, `repeat`, `reverse`,
      `title`
- [x] `sha256`, `md5`
- [x] `json_get` and `try_json_get`, a value out of JSON text that sits in a string column

### 4. Aggregates

Exists: `sum` `mean` `min` `max` `count` `count_distinct` `first` `last` `median` `quantile`
`stddev` `variance` `stddev_pop` `variance_pop` `product` `count_if` `any` `all` `count_null`
`string_agg` `arg_max` `arg_min` `weighted_mean` `mode` `corr` `cov` `slope` `intercept`.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| `skewness(x)`, `kurtosis(x)` | `float?` | The shape of a distribution | Later |
| `approx_count_distinct(x)` | `int` | A fast estimate for very many distinct values | Later |

- [x] `quantile`, `variance`, `stddev_pop`, `variance_pop`, `product`
- [x] `count_if`, `any`, `all`, `count_null`, `string_agg`
- [x] `arg_max`, `arg_min`, `weighted_mean`
- [x] `mode`, the most frequent value

### 5. Window functions

Exists: `row_number` `rank` `dense_rank` `percent_rank` `ntile`, `lag` `lead` `diff` `pct_change`,
`fill_forward` `fill_backward`, `cumsum` `cum_count` `cum_min` `cum_max` `cum_mean`, `moving_avg`
`moving_sum` `moving_min` `moving_max` `moving_stddev` `moving_count`, by a number of rows or by a length
of time, and every aggregate of one column over a whole partition.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| `cume_dist()` | `float` | The share of rows at or below this one | Later |
| `ewm_mean(x, alpha)` | `float?` | An exponentially weighted mean | Later |

- [x] `diff`, `pct_change`, `fill_forward`, `fill_backward`
- [x] `cum_count`, `cum_min`, `cum_max`, `cum_mean`, `moving_sum`, `moving_min`, `moving_max`
- [x] `dense_rank`, `percent_rank`, `ntile`
- [x] `moving_stddev`, `moving_count`, and windows by time: `moving_avg(x, over = days(7))` is that of
      the last 7 days, however many rows those are

### 6. Table operations

Exists: `where` `select` `drop` `rename` `derive` `sort` (with nulls first or last) `take` `skip`
`tail` `sample` `distinct` `count_by` `drop_nulls` `fill_nulls` `group` + `agg` `join` (inner, left,
right, full, semi, anti, cross) `window` `union` `intersect` `except` `pivot` `unpivot` `explode`
`collect` `count` `scalar` `columns` `describe` `histogram` `linreg` `to_rows` `from_rows`. A column
that numbers the rows is `window(n = row_number())`.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| joins on a range | table | The events that fall into each interval, where intervals overlap | Later |
| `select` by pattern or by type | table | `select(matching("^q[0-9]"))`, worked out at compile time | Later |
| `transpose(t)` | table | Rows as columns | Later |

- [x] `count_by`, `sample` (the same rows for the same seed), `tail`
- [x] `agg(..., totals = true)`: a row for each group of groups, and one for the whole table
- [x] `date_range` and `complete`, so that gaps in data show as rows
- [x] `assert_unique` and `assert_no_nulls`, for what a query relies on, and `scalar` for a table of
      one value
- [x] Joins by a key with two names, `on = a == b`, that stop where a row has more than one partner,
      `expect = "one"`, and that find the nearest row, `asof = day >= since`
- [x] Cross joins, `intersect` and `except`, and `union` by column name
- [x] `drop_nulls`, `fill_nulls`, `sort(..., nulls = "first")`, `columns`

### 7. Lists, maps and records

Exists: `len` `range` `map` `filter` `fold` `each` `split`, `xs[i]`, `xs + ys`, `keys` `values`
`put` `has_key`, `m[k]`, `r.field`.

- [x] `sort(xs)`, `sort(xs, desc = true)`, `sort_by(xs, f)`
- [x] `sum(xs)`, `min(xs)`, `max(xs)`, `mean(xs)`
- [x] `contains(xs, x)`, `index_of(xs, x)`, `join(xs, separator)`
- [x] `reverse(xs)`, `distinct(xs)`, `take(xs, n)`, `skip(xs, n)`, `slice(xs, start, length)`
- [x] `first(xs)`, `last(xs)`, `find(xs, f)`, `any(xs, f)`, `all(xs, f)`, `count(xs, f)`
- [x] `flatten(xss)`
- [x] `remove(m, k)`, `merge(a, b)`, `entries(m)`
- [x] A record made from another: `{ ...r, a: 1 }`

These take the names that tables and strings already use, and which one a call means shows in
its first argument.

| Feature | Result | What it does | Priority |
| --- | --- | --- | --- |
| `zip(xs, ys)`, `group_by(xs, f)` | | Pairs of two lists, and a list split into a map | Later |

### 8. Getting data in and out

Exists: `read_csv` and `write_csv` (with `delimiter`, `encoding`, `header`, `skip`, `nulls`),
`read_excel` `write_excel`, `read_parquet` `write_parquet`, `read_json` (with `rows` for a list
inside the objects) `write_json`, `read_sql` `write_sql` (SQLite, PostgreSQL and MySQL), patterns
that match many files, packed files, `"-"` for standard input and output, `append`, `decimal`,
`date_format` and `era` for numbers and dates in another form, `zone` for times with an offset from
UTC, `on_error`, `exists`, `list_files`, `read_text` `write_text`, `args()`, `env()`, `biggo infer`.

| Feature | What it does | Priority |
| --- | --- | --- |
| More pushdown of `where` | Extend the opt-in PostgreSQL and SQLite filters to more expressions and MySQL | Should |
| SQL Server | Through `read_sql` | Later |
| partitioned Parquet | Reading and writing a directory split by the values of a column | Later |
| `https://` and S3 | Reading only the byte ranges of a Parquet file that the query uses | Later |
| Arrow IPC (Feather) | Handing data to Python and R without converting it | Later |
| nested columns | `list<T>` and records as columns. Today a column can only have a basic type | Later |

- [x] File checkpoints and CSV partitioning, schema evolution and rule-based validation.
      See [Data workflows](docs/12-workflows.md).
- [x] Single-object transfers via [rclone](docs/workflows/cloud.md) for S3, GCS and Azure Blob.
- [x] `biggo infer data.csv` prints the row type of a CSV, JSON, Parquet, Excel or SQLite source, or
      of all the files that a pattern matches, with the call that reads it, the texts that stand for a
      missing value, and the function that reads a column of dates or numbers written another way
- [x] `read_csv` with `header = false`, `skip = n` and `nulls = [...]`
- [x] JSON files that are one array, in addition to JSON Lines
- [x] What stands inside the objects of a JSON file: `customer.name` as the name of a column, the
  objects of a list as rows (`rows = "items"`), and `explode(tags, json = true)` for a column that
  holds lists. `biggo infer` writes the paths
- [x] Many files in one call, by a pattern such as `"logs/2026-*.csv"`, with the path of each
      row's file in a column (`file_name = "..."`)
- [x] Numbers and dates in the form a file has them, read straight into their types: `decimal = ","`,
      `date_format = "%d/%m/%Y"`, `datetime_format`, `era = "buddhist"`. `biggo infer` finds the form
- [x] `on_error = "null"`: a value that cannot be read becomes null, and a note says how many did
- [x] Files packed with gzip or Zstandard, read and written part by part
- [x] Standard input and output as `"-"`, to use biggo between other commands
- [x] `append = true` for CSV, JSON Lines, text and the tables of a database: all rows, or none
- [x] Files as values: `exists(path)`, `list_files(pattern)`, `read_text(path)`, `write_text(s, path)`
- [x] `env(name)` for paths and passwords that do not belong in a program
- [x] PostgreSQL and MySQL (and MariaDB) through `read_sql` and `write_sql` with an address,
      encrypted connections, and a `take` that stops the server early
- [x] `read_excel` with `sheet`, `range`, `skip`, `header` and `nulls`, for `.xlsx`, `.xls` and
      `.ods`, and `write_excel`, which leaves the other sheets of a workbook as they are
- [x] Programs can read their command-line arguments with `args()`
- [x] CSV files with another delimiter (tab, `;`, `|`) and in encodings other than UTF-8 (such as
      TIS-620 / Windows-874), for both reading and writing

### 9. Output and reports

Exists: `print` (the first 50 rows of a table, or as many as `rows` says), `explain`, Markdown
and HTML, and the `write_` functions of the file formats.

| Feature | What it does | Priority |
| --- | --- | --- |
| charts | Functions that write a chart from a table as an SVG or HTML file | Later |
| a Jupyter kernel | biggo in notebooks | Later |

- [x] `print(t, rows = n)` for more or fewer rows than 50, and `print(t, decimals = n)` for the digits
      after the point, which the Markdown and HTML functions take too
- [x] Tables that fit the width of the terminal, with numbers to the right and the number of rows
- [x] `to_markdown(t)`, `to_html(t)`, `write_markdown(t, path)`, `write_html(t, path)`

### 10. Language

Exists: functions, lambdas, `if`, `match`, lists, records, maps, `import`, named arguments, type
inference for lambdas, functions for values of any type.

| Feature | What it does | Priority |
| --- | --- | --- |
| a `decimal` with a chosen number of decimal places | Today it is fixed at 6 | Later |
| user-defined aggregates | An aggregate written in biggo | Later |
| a `pivot` that finds its column values at run time | For the REPL, where the result is printed at once and not passed on. In a program the values still have to be listed, by principle 1 | Later |

- [x] Functions of the program on columns: `derive(m = margin(price, cost))`. The body of the
      function is written into the query before it runs, so it is as fast as writing the
      expression out
- [x] A function that takes `table<{region: string, qty: int}>` accepts a table with more
      columns than those
- [x] Functions for values of any type, `fn first_of<T>(xs: list<T>) -> T?`, and over any table,
      whose other columns they keep: `fn with_share<T>(t: table<T>)`
- [x] A `match` with ranges, comparisons, names, records and conditions, in which the checker finds
      the value that no pattern takes
- [x] `import "lib/geo.bgo" as geo`, then `geo.area(...)`: a file whose names stay apart
- [x] The comment above a declaration, which an editor shows wherever the name is used
- [x] Default values for parameters: `fn top(t: table<Sale>, n: int = 10)`
- [x] `fail(message)` stops the program with a message of its own, where a value is wanted
- [x] Values that nobody uses, columns written as strings and options that there are not are errors, and
      all files of a program are checked before any of them runs
- [x] A mistake that comes from SQL, Python or pandas gets the biggo for it, and one in spelling the
      name that was meant

### 11. Tooling

The [CLI reference](docs/07-tools.md) lists the available commands. The VS Code extension
includes a grammar and uses the language server shipped with Biggo.

| Feature | What it does | Priority |
| --- | --- | --- |
| the VS Code extension in the Marketplace and in Open VSX | Installed and kept up to date from within an editor. Both ask for an account of whoever publishes it | Must |
| a web playground | The language compiled to WebAssembly, to try it without installing | Later |

- [x] CI configuration for Linux, macOS and Windows, formatting, Clippy, database
      integrations, dependency advisories and editor integration tests.
- [x] Release workflow for Linux, macOS and Windows executables, checksums and a Homebrew formula.
- [x] VS Code extension and [Neovim and Helix settings](docs/07-tools.md#other-editors).
- [x] `profile`, `doctor`, `lineage` and `diagnose` for inspecting execution and debugging.
- [x] `text`, `transcode`, `stats`, `resample`, `dashboard` and Python and R adapters.
- [x] A [cookbook](docs/11-cookbook.md): "How do I ..." recipes, and tables that put SQL and pandas
      beside the biggo for the same thing
- [x] A [contributing guide](CONTRIBUTING.md), and forms for issues
- [x] REPL: line editing, history that lasts between sessions, `:type`, `:help` and `:reset`, and
      Ctrl-C, which stops an entry and not the session
- [x] `biggo help <name>`, for the words and signs of the language too, and `biggo help --list`
- [x] `biggo run -e '...'`, `-` for standard input in `run`, `explain`, `check` and `fmt`, and folders
      for `check` and `fmt`
- [x] `biggo explain --timings`, which runs the queries and shows the rows and the time of each step, and
      `--threads n`
- [x] `biggo test`: tests chosen by name, several files at the same time, and the time each took
- [x] `biggo check --format json`, for other programs
- [x] Language server: autocomplete of the columns available at that point in a pipeline, the
      fields of a record, the names in scope, the built-in functions and the keywords, also on
      a line that is still being typed; on hover the declaration of a name, the entry of a built-in
      function or a type, in a file with errors too
- [x] Language server: go to definition, references, rename in all files that use the name, the
      arguments of the function being typed, the outline of a file, and the columns after each step
      of a pipeline
- [x] An error in a query points at the expression that failed, with the values of the row and the
      function that gives null instead
- [x] [CHANGELOG.md](CHANGELOG.md): what is new in each version, and what older programs may need

### 12. Engine

[Architecture](docs/08-architecture.md#execution-engine) describes how Biggo currently
executes queries. The [engine design](docs/design/engine.md) records proposals for a
different scheduler, a shared memory pool and a common connector interface.

The comparison column below uses [historical measurements](docs/09-performance.md)
from the 0.3.0 engine. Targets are goals for future measurements on comparable data.

| Work | Historical comparison (5 million rows, M1 Pro) | Target |
| --- | --- | --- |
| Parquet: keep the dictionary of a text column, and filter and group by its numbers instead of by the text of every row | 2.7 times slower than DuckDB, 2.9 times slower than Polars | Within 1.5 times |
| `group` with many groups: split the rows by the hash of their key first, so that a key is looked up once, instead of merging the partial results of all runs at the end | 1.9 times slower than Polars | Within 1.5 times |
| `join` of large tables: build the hash table on all cores, and leave out rows without a partner while the other side is read | 2 to 3 times slower than DuckDB in TPC-H | Within 1.5 times |
| JSON: find the structure of a block with SIMD, and check a value once: the library does it twice | 2 times slower than DuckDB | Within 1.5 times |
| VM: make function and lambda calls cheaper | 1.0 to 1.4 times slower than CPython | Not slower than CPython on any of the three benchmark programs |

- [x] `sort` followed by `take` keeps only the best rows of each batch, and so does a `where` that
      keeps the first rows of each partition of a `window`
- [x] `group` and `join` by a single number, date or text hold it as it is, and not as bytes that are
      made for every row
- [x] Readers of its own for CSV and JSON. A stray quote in an unquoted field no longer keeps a file
      from being read on all cores
- [x] Parquet: row groups that the filter rules out are not read, and of the others the columns of the
      filter are decoded first
- [x] Results of a sort, a window or a join are made a batch at a time, from rows that are held once
- [x] A `join` with few rows on the left holds only the rows of the right that have a partner
- [x] Parallel index builds for eligible large numeric joins, parallel merge workers
      for grouped aggregates and CPU workers shared across complete window partitions.
- [x] Optional GPU paths for eligible integer predicates and single-group reductions,
      with automatic CPU fallback.
- [x] Dictionary-based filtering for selected Parquet string comparisons.
- [ ] `join`: choose the smaller of two large sides
- [ ] An optimizer that uses statistics: row counts and min/max from file metadata, to choose the
      order of joins
- [x] Stable external sort, partitioned keyed aggregation, eligible joins and partitioned windows
      under a per-operator budget. See [supported shapes](docs/12-workflows.md).
- [x] Identical completed file scans can be replayed in one query within a bounded cache.
- [ ] Global reservations across concurrent operators and recursive splitting of oversized partitions.
- [ ] Reuse across different projections and filters.
- [ ] Files in another encoding than UTF-8 converted in pieces on all cores, instead of whole on
      one
- [ ] SQLite: read in parallel by splitting the rowid range
- [ ] Tables of more than 4 billion rows, and keys of a sort that have more than 2 GiB of text
      (today both are errors)
- [x] The 22 queries of TPC-H in [`bench/tpch`](bench/tpch): their answers are those of DuckDB, and
      a test compares them on every change
- [x] Linux performance CI compares base and head on five workloads.
- [ ] Extend it with workloads larger than available RAM and measurements of peak memory.

Everything here has to keep principle 2. Each fast path gets a test that confirms it gives the
same result as the plain path for every value, as the parallel sort and the VM's scalar functions
already have.

### 13. Stability

- [x] Define the [1.x compatibility and deprecation policy](docs/13-compatibility.md).
- [x] Guard the global built-in and keyword sets against accidental additions and removals.
- [x] Exercise the lexer, parser and checker with seeded mutations and compare generated queries
      with DuckDB in CI.
- [x] Add static diagnostic categories and recovery hints in `biggo diagnose`.
- [ ] Extend diagnostic codes to individual compiler and runtime errors.
- [ ] Complete independent platform and security review of release artifacts and connectors.

## Not planned for now

None of these is rejected for good, but none will be done until there is a real use that cannot
be met with what exists.

- **Running across several machines.** biggo aims to use one machine fully.
- **`for` / `while` loops and variables that can be reassigned.** The language uses `map`,
  `filter`, `fold`, `each` and recursion, and every value is immutable, which keeps type checking
  and parallel execution simple.
- **A JIT for the VM.** Heavy work belongs in tables, which the engine already runs fast. The VM
  is there to put pipelines together.
- **Random numbers without a seed.** They would break principle 2. `sample` takes a seed.
- **Being a general-purpose language**, for writing web servers or programs with a user
  interface, for example.

## Feedback

Found a bug, or want a feature? Open an issue at <https://github.com/biggo-analytics/biggo/issues>.

- **Bugs:** attach the shortest `.bgo` program that shows the problem, a few rows of sample data,
  what you got, and what you expected.
- **Features:** describe the work you are doing and where you got stuck, rather than proposing a
  syntax, and say which part of this roadmap it belongs to, if any.

If you want to change the code yourself, [docs/08-architecture.md](docs/08-architecture.md)
explains how the compiler and the engine are built, and the steps for adding a built-in function
or a table operation.
