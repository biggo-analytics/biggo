# Data sources: CSV, Parquet, JSON, Excel, SQLite, PostgreSQL, MySQL

biggo reads and writes files in 5 formats, and tables of a PostgreSQL or a MySQL server. All of
them follow the same principles:

- **Read**: `read_xxx<row type>(path)` returns a table. The program says which columns it wants and
  what their types are, and the engine checks them against the file at run time.
- **Write**: `write_xxx(table, path)` runs the query and writes the whole result. It replaces the
  file if it already exists, and creates the folder if it does not exist yet. The result is
  written under a temporary name beside the file and takes the file's name only when all of it
  is there: a query that fails leaves the old file as it was, and a query can replace the file
  that it reads. [`append = true`](#adding-to-a-file) adds the rows to what is there instead.
- **path** is relative to the folder of the program file, not to where you run the command. So you
  can move a program, together with its data, and run it from anywhere. Write it with `/` between
  its parts on every system, Windows included: that is also how biggo shows a path, in its
  messages and in its results.
- Reading is lazy: `read_xxx` does not open the file yet. The file is read when the query runs, and
  only the columns the query uses are read.
- If another program changes a file while a query reads it, the query stops with
  `another program changed ... while it was being read`, rather than give a result that mixes the old
  rows with the new. Two ways to change a file do not disturb the query, which reads what was there when
  it opened the file: to add whole lines at the end of a text file, as to a log, and to put a new file in
  its place, as biggo itself does when it writes.

| Format | Read | Write | Reads in parallel on multiple cores | Skips unused columns |
| --- | --- | --- | --- | --- |
| CSV | `read_csv` | `write_csv` | ✓ | ✓ (values are not converted) |
| Parquet | `read_parquet` | `write_parquet` | ✓ | ✓ (not read from disk at all) |
| JSON (one object per line, or one array) | `read_json` | `write_json` | ✓ | ✓ |
| Excel | `read_excel` | `write_excel` | | ✓ (cells are not converted) |
| SQLite | `read_sql` | `write_sql` | | (you write it in the query yourself) |
| PostgreSQL | `read_sql` | `write_sql` | | ✓ (the server sends only those columns) |
| MySQL, MariaDB | `read_sql` | `write_sql` | | (you write it in the query yourself) |

## The row type

The type argument in `<...>` says which columns the program wants. You do not have to type it
out: [`biggo infer`](07-tools.md#biggo-infer) reads a file and prints its row type, with the
call that reads it.

```text
$ biggo infer sales.csv
type Sales = {
  date: date,
  region: string,
  product: string,
  qty: int,
  price: float?,
}

let sales = read_csv<Sales>("sales.csv")
```

A row type looks like this:

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }

// declare only what you use; the order need not match the file; columns are matched by name
let slim = read_csv<{ qty: int, product: string }>("data/sales.csv")
print(slim |> take(2))
print(read_csv<Sale>("data/sales.csv") |> count())
```

```text output
+-----+---------+
| qty | product |
+-----+---------+
|  10 | widget  |
|   3 | gadget  |
+-----+---------+
10
```

- The file can have more columns than you declare. The extra ones are skipped.
- A column that you declare but the file does not have is an error at run time, with the list of
  columns the file has.
- A missing value in a column that is not declared nullable (`qty: int`) is an error that tells you
  to declare it as `int?`.
- A value that cannot be converted to the declared type is an error that gives the line and the
  column. No value is rounded, cut off or moved to make it fit.

```biggo error
print(read_csv<{ product: string, qty: float, price: float }>("data/sales.csv"))
```

```text output
error: data/sales.csv, line 5: column `price` has no value, but is declared `float`; declare it `float?`
 --> example.bgo:1:1
  |
1 | print(read_csv<{ product: string, qty: float, price: float }>("data/sales.csv"))
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

```biggo error
print(read_csv<{ product: int }>("data/sales.csv"))
```

```text output
error: data/sales.csv, line 2: cannot read 'widget' as an int for column `product`
 --> example.bgo:1:1
  |
1 | print(read_csv<{ product: int }>("data/sales.csv"))
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

These errors happen at run time, because the compiler does not open data files: the same program
therefore passes the check even when the file does not exist yet, and works with files that change
every day.

## How values look in files

A value of each type looks the same in every file format. So a file that biggo writes can always be
read back, and the same table written as CSV, JSON, Parquet or SQLite reads back with every value
unchanged. There is one exception: CSV cannot tell an empty text from a missing value, so `""` comes
back from it as null.

| type | CSV | JSON | SQLite | Parquet |
| --- | --- | --- | --- | --- |
| `int` | `42` | `42` | `INTEGER` | `INT64` |
| `float` | `2.5` | `2.5` | `REAL` | `DOUBLE` |
| `bool` | `true` / `false` | `true` / `false` | `INTEGER` 1 / 0 | `BOOLEAN` |
| `string` | text | `"text"` | `TEXT` | `STRING` |
| `date` | `2026-01-31` | `"2026-01-31"` | `TEXT` | `DATE` |
| `datetime` | `2026-01-31T18:30:00` | `"2026-01-31T18:30:00"` | `TEXT` | `TIMESTAMP` (microseconds) |
| `decimal` | `19.99` | `"19.99"` | `TEXT` | `DECIMAL(38, 6)` |
| `duration` | number of seconds `5400.0` | number of seconds `5400.0` | `REAL` (seconds) | Arrow duration |
| null | empty field | field absent or `null` | `NULL` | null |

Files that other programs wrote are read by the same rules in every format: a text is the same
value in a CSV file, in quotes in a JSON file, in a cell of a sheet and in a text column of a
database. Spaces around it do not matter, except in a `string`.

| type | What can be read | What is an error |
| --- | --- | --- |
| `int` | `42`, `-7`, `+5`, `007` | `2.5`, `1,200`, a number outside the range of an `int` |
| `float` | also `2.5`, `.5`, `1e3`, `inf`, `nan` | `1,200.50`, a number too large for a `float` |
| `decimal` | the same numbers as `float`, but not `inf` or `nan` | more than 6 digits after the point: `0.1234567` |
| `bool` | `true` `t` `yes` `y` `on` `1`, and `false` `f` `no` `n` `off` `0`, in any letter case and Thai `จริง` / `เท็จ` or `ใช่` / `ไม่ใช่` | any other word or number |
| `date` | `2026-01-31`, `2026-1-31`, `20260131`, and a `datetime`, of which it is the day | `31/01/2026` |
| `datetime` | `2026-01-31T18:30:00.25`, with a space for the `T`, without the fraction, or without the seconds; a date alone is 00:00 on that day | a time with an offset such as `+07:00`, unless [`zone`](#times-with-an-offset-from-utc) says how to read it |
| `duration` | a number of seconds: `5400`, `0.25` | `01:30:00` |

- Numbers, dates and times accept Unicode decimal digits. Read identifiers such as
  `๐๐๑๒` as strings to preserve both the digits and the leading zeros.
  See [Thai dates and numerals](workflows/thai.md).
- Zeros after the sixth digit of a `decimal` may be there: `19.9900000` is 19.99. For numbers with
  more digits than a `decimal` holds, declare the column `float`, or `string` to keep the text.
- Of a fraction of a second the first 6 digits are read.
- Where a file holds numbers and not texts, as JSON, Excel, Parquet and SQLite do, a whole number is
  an `int` even if it is written `2.0`, and a `float` becomes the `decimal` of its first 15 digits,
  which are all that a `float` is sure of.
- What is written in another way, such as `31/01/2026`, `1.200,50` or `45%`, is read when the call says
  [how the file writes it](#numbers-and-dates-in-another-form).

### Numbers and dates in another form

Four named arguments of `read_csv`, `read_excel` and `read_json` say how a file writes its numbers and
its dates, so that the columns can be declared as what they are:

| Argument | Meaning |
| --- | --- |
| `decimal` | The mark before the fraction of a number: `"."` or `","`. Numbers are read as people write them then: with marks between the thousands, `%`, the sign of a currency, or parentheses around a negative amount |
| `date_format` | The form of the values of `date` columns, as a [pattern](06-builtins.md#dates-and-times): `"%d/%m/%Y"` |
| `datetime_format` | The form of the values of `datetime` columns: `"%d/%m/%Y %H:%M"` |
| `era` | `"buddhist"` if the years in these patterns are those of the Buddhist era, as in Thai dates: 2569 for 2026 |

The file [`data/invoices.csv`](data/invoices.csv) comes from a program that is set to German:

```text
no;issued;due;amount;discount
1;05/01/2026;04/02/2026 17:00;1.234,50 €;12,5%
2;17/01/2026;;0,99 €;
3;28/02/2026;30/03/2026 12:00;(1.000,00) €;3%
```

```biggo
type Invoice = { no: int, issued: date, due: datetime?, amount: decimal, discount: float? }
let invoices = read_csv<Invoice>(
  "data/invoices.csv",
  delimiter = ";",
  decimal = ",",
  date_format = "%d/%m/%Y",
  datetime_format = "%d/%m/%Y %H:%M",
)
print(invoices)
```

```text output
+----+------------+---------------------+----------+----------+
| no | issued     | due                 |   amount | discount |
+----+------------+---------------------+----------+----------+
|  1 | 2026-01-05 | 2026-02-04T17:00:00 |  1234.5  |    0.125 |
|  2 | 2026-01-17 | null                |     0.99 |     null |
|  3 | 2026-02-28 | 2026-03-30T12:00:00 | -1000    |    0.03  |
+----+------------+---------------------+----------+----------+
```

- [`biggo infer`](07-tools.md#biggo-infer) finds these forms and writes them into the call. Where the
  day or the month may come first, as in `05/01/2026`, it names both patterns: which one is right is
  for you to say.
- A call names one form for all columns of a type. Declare a column that is written in another one as
  `string`, and convert it in the program: `parse_date(sent, "%m/%d/%Y")`.
- A value that does not have the form is an error, even if it could be read without the option: with
  `date_format = "%d/%m/%Y"`, the text `2026-01-05` is not a date.
- No digit is lost on the way: a `decimal` is read exactly.
- In a workbook and in JSON, the forms are those of values that are text. A cell that holds a number
  or a date, and a number without quotes, are what they are.
- An option that no column of the row type is about, such as `decimal` for a type without numbers, is
  an error.

### Values that cannot be read

A value that cannot be read stops the program, with the place where it is. Where a few such values do
not matter, `on_error = "null"` makes null of them, in the columns whose type allows null. The file
[`data/readings.csv`](data/readings.csv) has a day that no month has, and a word among numbers:

```text
id,day,level
1,2026-01-05,10
2,2026-02-30,12
3,2026-01-07,high
4,2026-01-08,9
```

```biggo
type Reading = { id: int, day: date?, level: int? }
let readings = read_csv<Reading>("data/readings.csv", on_error = "null")
print(readings)
```

```text output
+----+------------+-------+
| id | day        | level |
+----+------------+-------+
|  1 | 2026-01-05 |    10 |
|  2 | null       |    12 |
|  3 | 2026-01-07 |  null |
|  4 | 2026-01-08 |     9 |
+----+------------+-------+
```

The nulls are not made without a word. At the end of the program, biggo says on standard error how many
there are, and where the first is:

```text
note: null stands for 2 values that could not be read; the first: data/readings.csv, line 3: cannot read '2026-02-30' as a date for column `day`
```

- `read_csv`, `read_excel` and `read_json` take `on_error`. Without it, or with `on_error = "stop"`, the
  first such value is an error.
- A column that is not declared nullable has no place for a null, so in it such a value is an error
  either way. So is what is wrong with the file itself: a row with too few fields, a quote that is never
  closed, text in another encoding.
- Only the columns that a query uses are read, and counted. A query that stops early, as before a
  `take`, does not know how many there are, and the note does not say.
- To look at the values instead, declare the column `string` and ask for the rows in which
  `level != "" and is_null(try_to_int(level))`.

### Times with an offset from UTC

A `datetime` is what a clock on the wall shows, and has no time zone. Many systems write moments with
their offset from UTC, `2026-02-28T23:10:00+07:00`, or in UTC itself, `2026-02-28T16:10:00Z`. The
clocks of two places show such a moment as different hours, and often as different days and months,
so the program says with `zone` whose clocks it wants. The file
[`data/payments.csv`](data/payments.csv) has payments of the night in which March began:

```text
id,at,amount
1,2026-02-28T23:10:00+07:00,100
2,2026-03-01T02:15:00+07:00,250
3,2026-03-01T06:40:00+07:00,300
4,2026-03-01T09:00:00+07:00,50
```

```biggo
type Payment = { id: int, at: datetime, amount: decimal }
read_csv<Payment>("data/payments.csv", zone = "Asia/Bangkok")
  |> group(month = month_name(at))
  |> agg(orders = count(), paid = sum(amount))
  |> print()
```

```text output
+----------+--------+------+
| month    | orders | paid |
+----------+--------+------+
| February |      1 |  100 |
| March    |      3 |  600 |
+----------+--------+------+
```

Without `zone`, such a time is an error. If it were read by the clocks of UTC, three of the four
payments would count for February.

```biggo error
print(read_csv<{ id: int, at: datetime }>("data/payments.csv"))
```

```text output
error: data/payments.csv, line 2: cannot read '2026-02-28T23:10:00+07:00' as a datetime for column `at`; it has an offset from UTC, so say by whose clocks to read it, as in `zone = "Asia/Bangkok"`
 --> example.bgo:1:1
  |
1 | print(read_csv<{ id: int, at: datetime }>("data/payments.csv"))
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

- `zone` is a named argument of `read_csv`, `read_json`, `read_parquet`, `read_excel` and `read_sql`.
- It is a place, as in `"Asia/Bangkok"` or `"Europe/London"`, whose clocks change with its summer
  time; `"UTC"`; or a fixed distance from UTC, as in `"+07:00"`. The names are those of the
  [tz database](https://en.wikipedia.org/wiki/List_of_tz_database_time_zones), which is part of
  `biggo`.
- A time without an offset is read as it is written, with `zone` or without it.
- The rule holds for every moment that has a time zone, in whichever form: a `timestamptz` column of
  PostgreSQL, a `TIMESTAMP` of a Parquet file that is marked as UTC. A `date` read from one is the
  day in `zone`.
- [`to_zone` and `to_utc`](06-builtins.md#dates-and-times) move a `datetime` from one zone to
  another, and `to_datetime(text, "Asia/Bangkok")` reads a text that has an offset.

## CSV

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("data/sales.csv")

let summary = sales
  |> group(region)
  |> agg(units = sum(qty), best = max(price), latest = max(date))
  |> sort(region)
write_csv(summary, "out/summary.csv")

print(read_csv<{ region: string, units: int, best: float?, latest: date }>("out/summary.csv"))
```

```text output
+--------+-------+-------+------------+
| region | units |  best | latest     |
+--------+-------+-------+------------+
| east   |     7 |  99.9 | 2026-03-09 |
| north  |    21 | 100.0 | 2026-03-15 |
| south  |    17 |   2.5 | 2026-03-01 |
+--------+-------+-------+------------+
```

The resulting file:

```text
region,units,best,latest
east,7,99.9,2026-03-09
north,21,100.0,2026-03-15
south,17,2.5,2026-03-01
```

Requirements for a CSV file that can be read:

- The first line is the column names (the header), unless you say otherwise with `header` or
  `skip` (see [below](#titles-no-header-and-other-words-for-null)).
- The separator is `,`, unless you name another with `delimiter` (see below).
- A value that contains `,` or a line break, or that begins with `"`, must be inside `"..."`, and a
  `"` inside it is doubled as `""`. In a value with no quotes around it, as in `2" pipe`, a `"` is a
  character like any other.
- The encoding is UTF-8, unless you name another with `encoding` (see below). A BOM at the start
  of the file is skipped.
- An empty field is null, with quotes around it or without, in a column of any type. So a column of
  texts in which some are missing is a `string?`, and `note ?? ""` gives the empty text for them.
  In columns of other types a field of spaces is null too. `nulls` names other texts that mean null.
- Every line must have the same number of fields as the header.

**Speed:** the file is mapped into memory and cut into chunks of about 2 MiB at the ends of rows (a
line break inside `"..."` does not end one). Each chunk is parsed on its own core. Columns the query
does not use are not converted to values, and the `where` filter is applied already inside each
chunk.

### Other delimiters and encodings

`read_csv` and `write_csv` take two named arguments after the path:

| Argument | Default | Meaning |
| --- | --- | --- |
| `delimiter` | `","` | The character between the fields of a row: one ASCII character other than `"` or a line break, such as `"\t"`, `";"` or `"|"` |
| `encoding` | `"utf-8"` | The encoding of the file's text, by its usual name: `"tis-620"`, `"windows-874"`, `"windows-1252"`, `"iso-8859-1"`, `"shift_jis"`, `"gbk"`, `"utf-16le"` and so on |

```biggo
type Product = { code: string, name: string, price: float }
let products = read_csv<Product>("data/products.tsv", delimiter = "\t")
print(products)

// A file written by an older Thai system, in TIS-620.
type Customer = { id: int, name: string, city: string }
let customers = read_csv<Customer>("data/customers_tis620.csv", encoding = "tis-620")
print(customers |> where(id > 1))

// Written for a program that wants semicolons and TIS-620, then read back.
write_csv(customers, "out/customers.txt", delimiter = ";", encoding = "tis-620")
print(count(read_csv<Customer>("out/customers.txt", delimiter = ";", encoding = "tis-620")))
```

```text output
+------+---------------+-------+
| code | name          | price |
+------+---------------+-------+
| W-01 | widget        |   2.5 |
| G-07 | gadget, large |  10.0 |
| Z-99 | gizmo         |  99.9 |
+------+---------------+-------+
+----+-------+---------+
| id | name  | city    |
+----+-------+---------+
|  2 | สมหญิง | เชียงใหม่ |
|  3 | Anna  | ภูเก็ต    |
+----+-------+---------+
3
```

- Encodings go by the names of the [Encoding Standard](https://encoding.spec.whatwg.org/#names-and-labels),
  the ones web browsers know, in upper or lower case. `"tis-620"` is read as `"windows-874"`, the
  same encoding with a few more characters, and that is the name `biggo explain` shows.
- A file in another encoding is converted to UTF-8 in memory before it is read. The copy is as
  large as the file for ASCII text and up to three times as large for Thai text, and the
  conversion runs on one core. A UTF-8 file is read in place, with no copy.
- A byte order mark at the start of a file overrules the encoding you name, so a UTF-16 file with
  one is read correctly whether you say `"utf-16le"` or `"utf-16be"`.
- Nothing is replaced silently. Bytes that are not valid in the encoding stop the program
  (`x.csv is not windows-874 text`), and so does writing a character that the encoding does not
  have (`'ร' cannot be written as windows-1252`).
- A file can be read as UTF-16, but not written as it.
- An option that is written out as a string is checked before the program runs. One that the
  program computes is checked when the file is read or written.
- Whatever the delimiter, a line break ends a row and `"` quotes a value.

### Titles, no header, and other words for null

Files that come out of other systems are often not a plain table. Three more named arguments of
`read_csv` say how such a file is laid out:

| Argument | Default | Meaning |
| --- | --- | --- |
| `skip` | `0` | The number of lines to pass over before the header: a title, the date of printing, a blank line |
| `header` | `true` | Whether the first line (after those skipped) names the columns. With `header = false` it is a row, and the columns of the file are the columns of the row type, in the order they are declared |
| `nulls` | `[]` | Texts that mean null, besides an empty field, such as `["NA", "-", "n/a"]` |

Others say how [numbers and dates](#numbers-and-dates-in-another-form) are written, how to read
[times with an offset](#times-with-an-offset-from-utc) from UTC, and what to do with
[values that cannot be read](#values-that-cannot-be-read).

The file [`data/report.csv`](data/report.csv) starts with three lines that are not part of the
table, and marks missing values in two ways:

```text
Branch report
printed 2026-02-01

branch,units,price,note
north,10,2.5,ok
south,NA,-,NA
east,5,NA,
```

```biggo
type Line = { branch: string, units: int?, price: float?, note: string? }
let report = read_csv<Line>("data/report.csv", skip = 3, nulls = ["NA", "-"])
print(report)
print(report |> agg(units = sum(units), priced = count(price)))

// A file with no header: the first column is `id`, the second `branch`, the third `units`.
type Plain = { id: int, branch: string, units: int }
print(read_csv<Plain>("data/plain.csv", header = false) |> where(units > 5))
```

```text output
+--------+-------+-------+------+
| branch | units | price | note |
+--------+-------+-------+------+
| north  |    10 |   2.5 | ok   |
| south  |  null |  null | null |
| east   |     5 |  null | null |
+--------+-------+-------+------+
+-------+--------+
| units | priced |
+-------+--------+
|    15 |      1 |
+-------+--------+
+----+--------+-------+
| id | branch | units |
+----+--------+-------+
|  1 | north  |    10 |
|  2 | south  |     7 |
+----+--------+-------+
```

- `nulls` applies to every column. In one that is not declared nullable, such a text is an error,
  as an empty field is.
- The texts are compared exactly: `"NA"` does not match `na`. Spaces around a field matter only in a
  `string` column.
- Without a header, a file may have more columns than the row type; those after the declared
  ones are not read. It may not have fewer.
- The lines that `skip` passes over are not looked at, so they may hold anything.

## Many files at once

A path with `*`, `?` or `[...]` in it is a pattern, and `read_csv`, `read_json` and
`read_parquet` read every file that matches it as one table. The files are read in the order of
their names, so the result is the same each time.

| Pattern | Matches |
| --- | --- |
| `*` | Any run of characters in a name: `logs/2026-*.csv` |
| `?` | Any one character: `logs/2026-0?.csv` |
| `[abc]`, `[0-9]` | One of the characters, or one in the range |
| `**` | Any number of folders: `logs/**/*.csv` |

The named argument `file_name` picks a `string` column of the row type that is not read from
the files: it is filled with the path of the file each row came from.

```biggo
type Hits = { day: date, hits: int, source: string }
let logs = read_csv<Hits>("data/logs/*.csv", file_name = "source")
print(logs)
print(logs |> group(source) |> agg(hits = sum(hits)) |> sort(source))
```

```text output
+------------+------+-----------------------+
| day        | hits | source                |
+------------+------+-----------------------+
| 2026-01-01 |   10 | data/logs/2026-01.csv |
| 2026-01-02 |   12 | data/logs/2026-01.csv |
| 2026-02-01 |    7 | data/logs/2026-02.csv |
+------------+------+-----------------------+
+-----------------------+------+
| source                | hits |
+-----------------------+------+
| data/logs/2026-01.csv |   22 |
| data/logs/2026-02.csv |    7 |
+-----------------------+------+
```

- Every file must have the declared columns. Each file is read with its own header, so the
  columns may be in another order from one file to the next.
- A pattern that matches no file is an error (`no file matches data/logs/*.csv`), since a table
  of no files is more likely a wrong path than what was meant.
- If a file exists whose name is exactly the path, that file is read, whatever characters its
  name has.
- The path in the `file_name` column is written the way the pattern is: relative to the program,
  and with `/` between its parts on every system.
  `regex_extract(source, r"(\d{4}-\d{2})")` or `split_part` takes a part of it, such as a month.
- `file_name` also works with a path that is one file.
- `list_files("data/logs/*.csv")` gives the paths alone: see [Files as values](#files-as-values).

## Packed files

A CSV or JSON file that is packed with gzip or Zstandard is read like any other. biggo knows it by its
first bytes, whatever its name is. A file is written packed if its name ends in `.gz` or `.zst`:

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
write_csv(read_csv<Sale>("data/sales.csv"), "out/sales.csv.gz")
print(read_csv<Sale>("out/sales.csv.gz") |> where(qty > 5) |> count())
```

```text output
3
```

- The result is the same as that of the unpacked file, to the last digit.
- A packed file can only be unpacked from its start to its end, which one core does while the others
  read what is ready. So it takes longer than the unpacked file, though no more memory: 187 MB of CSV
  take 0.11 seconds unpacked, 0.36 from Zstandard and 0.49 from gzip.
- Two kinds are held in memory whole: a JSON file that is one array, and a CSV file in another
  encoding than UTF-8.
- Packed files that were put one after another, as with `cat a.csv.gz b.csv.gz`, are read as one.
- A file that was cut short, or damaged, is an error.
- `write_text`, `write_markdown` and `write_html` write packed files too, and `read_text` reads them.
- Parquet files and workbooks are compressed inside, and SQLite has to find its way around in a
  database: unpack such a file before it is read.

## Adding to a file

With `append = true`, the rows are added to what is there:

```biggo
type Day = { day: date, units: int }
let first: list<Day> = [{ day: @2026-03-01, units: 12 }]
let second: list<Day> = [{ day: @2026-03-02, units: 9 }]

write_csv(from_rows(first), "out/daily.csv")
write_csv(from_rows(second), "out/daily.csv", append = true)
print(read_text("out/daily.csv"))

write_sql(from_rows(first), "out/daily.db", "daily")
write_sql(from_rows(second), "out/daily.db", "daily", append = true)
print(read_sql<{ units: int }>("out/daily.db", "select sum(units) as units from daily"))
```

```text output
day,units
2026-03-01,12
2026-03-02,9
+-------+
| units |
+-------+
|    21 |
+-------+
```

| Function | Where the rows go |
| --- | --- |
| `write_csv`, `write_json`, `write_text` | To the end of the file. One that is not there, or has nothing in it, is written from its start; a CSV file then gets its header |
| `write_sql` | Into the table. One that is not there is made |

- All of the rows are added or none: a query that fails partway leaves the file or the table as it was.
- The columns of the table have to be those of the CSV file, in the same order. If the order differs, the
  error says so, and `select` puts them right.
- Columns are matched to those of a database table by their names. A column that the rows do not have is
  null in them, or gets what the table has for that case.
- Nothing can be added to a packed file, or to a JSON file that is one array. Parquet files and workbooks
  can only be written whole: write a file for each day, and read them together with a
  [pattern](#many-files-at-once).
- Two programs should not add to one file at the same moment. A database puts them in order; a file
  does not.

## Standard input and standard output

The path `"-"` stands for standard input where a file is read, and for standard output where one is
written. So a program can stand between others:

```sh
curl -s https://example.com/sales.csv.gz | biggo run totals.bgo > totals.csv
```

```biggo check
let sales = read_csv<{ region: string, qty: int }>("-")
write_csv(sales |> group(region) |> agg(units = sum(qty)) |> sort(region), "-")
```

- `read_csv`, `read_json` and `read_text` read from there, packed or not. `write_csv`, `write_json`,
  `write_markdown`, `write_html` and `write_text` write there. Parquet files, workbooks and databases need
  a file.
- What comes in is kept in memory until the program ends, so that a table can be used more than once.
- With `append = true`, `write_csv` leaves out the header: the rows come after those that are there.
- What `print` prints goes to standard output too, in the order in which the program runs. Errors and
  notes go to standard error, and so do not get into the table.
- A program that itself comes in through standard input, as with `biggo run -`, cannot read data there.
  Give the program as a file, or as text with `biggo run -e '...'`.
- A program whose output nobody reads any more, as in `biggo run totals.bgo | head`, ends without a
  message.

## Files as values

| Function | Result |
| --- | --- |
| `exists(path)` | Whether there is a file or a folder |
| `list_files(pattern)` | The paths of the files that a pattern matches, in the order of their names |
| `read_text(path)` | All of a file as one `string` |
| `write_text(text, path)` | Writes a text as a file |

```biggo
print(list_files("data/logs/*.csv"), exists("data/logs/2026-03.csv"))

let page = "# Sales by product\n\n" + to_markdown(
  read_csv<{ product: string, qty: int }>("data/sales.csv") |> group(product) |> agg(units = sum(qty)),
)
write_text(page, "out/sales.md")
print(read_text("out/sales.md"))
```

```text output
["data/logs/2026-01.csv", "data/logs/2026-02.csv"] false
# Sales by product

| product | units |
| --- | ---: |
| widget | 33 |
| gadget | 9 |
| gizmo | 3 |
```

- The paths of `list_files` are written the way the pattern is, as in the column that
  [`file_name`](#many-files-at-once) names. A pattern that matches nothing gives an empty list, where the
  functions that read tables stop with an error.
- `read_text` and `write_text` take `encoding`, as `read_csv` does, and `write_text` takes
  [`append`](#adding-to-a-file). Nothing is put between two texts that are added: a line ends with the
  `"\n"` that is written.
- A text is held in memory whole. For a table there are the functions that read one.

## Parquet

Parquet is a columnar format that is compressed and carries its own types. It is much faster than
CSV (in the [benchmark](09-performance.md), the same query takes less than half the time), because
there is no text to convert into values, and unused columns are skipped without being read from disk.

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
write_parquet(read_csv<Sale>("data/sales.csv"), "out/sales.parquet")

read_parquet<{ region: string, qty: int }>("out/sales.parquet")
  |> where(qty > 5)
  |> print()
```

```text output
+--------+-----+
| region | qty |
+--------+-----+
| north  |  10 |
| north  |   7 |
| south  |  12 |
+--------+-----+
```

- Columns are matched by name. The type in the file can differ from the declared type if the value
  stays the same: an `INT32` is read as `int`, `float` or `decimal`, and a `DOUBLE` as `int` as long
  as every number in the column is whole.
- A `TIMESTAMP` that is marked as UTC (`isAdjustedToUTC`), which pandas, Polars and Spark write for
  times with a time zone, needs [`zone`](#times-with-an-offset-from-utc).
- Files are written with Snappy compression, in row groups of 131,072 rows. Row groups are read in
  parallel, and so are the parts of a large one, as other programs write them.
- Where the least and the greatest values that a file gives for a row group show that no row can pass
  the `where`, the row group is not read. So a file that is sorted by the column you filter by, such as
  a date, is read fastest.
- Files written by other tools (pandas, Polars, DuckDB, Spark) can be read, and vice versa.

A job that reads the same CSV file many times should convert it to Parquet once and then read from
the Parquet file.

## JSON

`read_json` reads files of JSON objects in either of two layouts: *JSON Lines* (NDJSON), with one
object per line, and one array of objects, `[{...}, {...}]`. It tells them apart by the first
character of the file. Rows that stand [inside a list](#objects-and-lists-inside-them) of an object
are read too. The example file [`data/events.json`](data/events.json):

```text
{"id": 1, "kind": "click", "at": "2026-01-05T09:00:00", "cost": "0.25", "ok": true}
{"id": 2, "kind": "view", "at": "2026-01-05T09:01:30", "cost": null, "ok": true}
{"id": 3, "kind": "click", "at": "2026-01-06T17:45:00", "cost": 1.5, "ok": false, "extra": "ignored"}

{"id": 4, "kind": "click", "at": "2026-01-07T08:00:00", "ok": true}
```

```biggo
type Event = { id: int, kind: string, at: datetime, cost: decimal?, ok: bool }
let events = read_json<Event>("data/events.json")
print(events)

write_json(events |> where(ok) |> select(id, day = to_date(at), cost), "out/ok.json")
print(read_json<{ id: int, day: date, cost: decimal? }>("out/ok.json"))
```

```text output
+----+-------+---------------------+------+-------+
| id | kind  | at                  | cost | ok    |
+----+-------+---------------------+------+-------+
|  1 | click | 2026-01-05T09:00:00 | 0.25 | true  |
|  2 | view  | 2026-01-05T09:01:30 | null | true  |
|  3 | click | 2026-01-06T17:45:00 | 1.5  | false |
|  4 | click | 2026-01-07T08:00:00 | null | true  |
+----+-------+---------------------+------+-------+
+----+------------+------+
| id | day        | cost |
+----+------------+------+
|  1 | 2026-01-05 | 0.25 |
|  2 | 2026-01-05 | null |
|  4 | 2026-01-07 | null |
+----+------------+------+
```

- A field that the object does not have, or whose value is `null`, is read as null. A field that is
  not declared nullable and that no object of the file has is an error, and so is a nullable one
  when the file has a field of nearly the same name, or none of those that are declared.
- An empty text `""` is a value of a `string`, and null in a column of another type.
- Fields that are not declared are skipped. Blank lines are skipped.
- `write_json` writes one object per line, each with the names of the columns as its fields. Fields
  that are null are omitted.

A file that is one array, [`data/people.json`](data/people.json):

```text
[
  {"id": 1, "name": "Ann", "score": 9.5},
  {"id": 2, "name": "Bo", "score": null},
  {"id": 3, "name": "Cy", "score": 7, "joined": "2026-01-05"}
]
```

```biggo
type Person = { id: int, name: string, score: float?, joined: date? }
print(read_json<Person>("data/people.json") |> where(score > 5.0))
```

```text output
+----+------+-------+------------+
| id | name | score | joined     |
+----+------+-------+------------+
|  1 | Ann  |   9.5 | null       |
|  3 | Cy   |   7.0 | 2026-01-05 |
+----+------+-------+------------+
```

An array is cut into pieces between its objects and read on every core, like a file of lines. To
find the places to cut, its text is gone through once more, which a file of lines does not need, so
a large array takes longer to read than the same objects with one on each line.

### Objects and lists inside them

The objects of a file often hold other objects, and lists. The example file
[`data/orders.jsonl`](data/orders.jsonl):

```text
{"id": 1, "customer": {"name": "Ann", "city": "Phuket"}, "items": [{"sku": "tea", "qty": 2}, {"sku": "cup", "qty": 1}]}
{"id": 2, "customer": {"name": "Bo"}, "tags": ["gift", "new"], "items": [{"sku": "tea", "qty": 5}]}
{"id": 3, "customer": {"name": "Cy", "city": "Krabi"}, "tags": [], "items": []}
```

The name of a column can be the path to its value, written between backquotes as every name that is
no plain word. With `rows`, the rows are the objects in a list, and a path that begins with `$`
starts at the object that the list is in:

```biggo
type Order = { id: int, `customer.name`: string, `customer.city`: string?, tags: string? }
print(read_json<Order>("data/orders.jsonl"))

type Item = { `$.id`: int, sku: string, qty: int }
let items = read_json<Item>("data/orders.jsonl", rows = "items") |> rename(order = `$.id`)
print(items)
```

```text output
+----+---------------+---------------+-----------------+
| id | customer.name | customer.city | tags            |
+----+---------------+---------------+-----------------+
|  1 | Ann           | Phuket        | null            |
|  2 | Bo            | null          | ["gift", "new"] |
|  3 | Cy            | Krabi         | []              |
+----+---------------+---------------+-----------------+
+-------+-----+-----+
| order | sku | qty |
+-------+-----+-----+
|     1 | tea |   2 |
|     1 | cup |   1 |
|     2 | tea |   5 |
+-------+-----+-----+
```

A web service often answers with one object that has the rows in a list, as in
[`data/answer.json`](data/answer.json), which is `{"page": 1, "data": [{...}, {...}]}`. It is read
in the same way:

```biggo
print(read_json<{ id: int, city: string, `$.page`: int }>("data/answer.json", rows = "data"))
```

```text output
+----+--------+--------+
| id | city   | $.page |
+----+--------+--------+
|  1 | Phuket |      1 |
|  3 | Krabi  |      1 |
+----+--------+--------+
```

- `biggo infer data/orders.jsonl` writes the row type with these paths, and
  `biggo infer data/orders.jsonl items` that of the objects in the list `items`.
- A path is made of names with points between them, and of places in a list, counted from 0:
  `items[0].sku`. A name that has a point or a bracket in it is written `["first.name"]`. A field
  that has the whole name of the column, points included, comes before the value at the path.
- An object or a list is read as its JSON text where the column is a `string`.
  [`explode(tags, json = true)`](04-tables.md#explode-one-row--many-rows) makes a row of each item
  of such a list, and [`json_get`](#json-inside-a-column) takes a value out of a text.
- `rows` can name a list that is deeper inside, as in `rows = "result.rows"`. The rows come in the
  order of the file. An object that does not have the list, or has an empty one, gives no row; an
  item that is no object is an error.
- What is said above of fields that are missing or null holds for paths too.
- `write_json` does not put objects inside others: a column named `customer.name` becomes a field of
  that name, which `read_json` finds again.

### JSON inside a column

A table often has JSON in a column of strings: what a web service was sent, or a column of the type
`json` in a database. `json_get` takes a value out of it by its path:

```biggo
type Order = { id: int, body: string? }
let orders = read_csv<Order>("data/orders_json.csv")

orders
  |> derive(
    customer = json_get(body, "customer.name"),
    first_item = json_get(body, "items[0].sku"),
    total = to_decimal(json_get(body, "total")),
    items = json_get(body, "items"),
  )
  |> drop(body)
  |> print()
```

```text output
+----+----------+------------+-------+--------------------------------------------------+
| id | customer | first_item | total | items                                            |
+----+----------+------------+-------+--------------------------------------------------+
|  1 | Ann      | tea        | 12.5  | [{"sku": "tea", "n": 2}, {"sku": "cup", "n": 1}] |
|  2 | Bo       | null       |  0    | []                                               |
|  3 | null     | null       |  null | null                                             |
|  4 | null     | milk       |  3.25 | [{"sku": "milk", "n": 1}]                        |
+----+----------+------------+-------+--------------------------------------------------+
```

- `json_get` gives text: a string without its quotes, and any other value as it is written. A
  conversion such as `to_decimal` or `to_date` makes a value of another type of it.
- Where nothing stands at the path, or `null`, the result is null.
- A text that is not JSON stops the program and is shown. `try_json_get` gives null for it.
- A path is made of names with points between them, and of places in a list, counted from 0:
  `items[0].price`. A name that has a point or a bracket in it is written `["first.name"]`, and the
  path may begin with `$`, as other programs write it.
- Each call reads the text once more. To take many values out of large texts, take the object that
  they are in first:
  `derive(customer = json_get(body, "customer")) |> derive(name = json_get(customer, "name"))`.

## Excel

`read_excel` reads one sheet of a workbook: `.xlsx`, `.xlsm`, `.xlsb`, the older `.xls`, and
`.ods` from LibreOffice. The first row is the names of the columns, as in a CSV file.

The example workbook [`data/branches.xlsx`](data/branches.xlsx) has two sheets. `Sales` has a
title above its table:

```text
     A                 B       C       D            E
1    Sales by branch
2
3    branch            units   price   sold on      paid
4    north             10      2.5     2026-01-05   TRUE
5    south                     7.25    2026-01-06   FALSE
6    east              5       n/a     2026-02-28   TRUE
```

```biggo
type Sale = { branch: string, units: int?, price: float?, `sold on`: date, paid: bool }
let sales = read_excel<Sale>("data/branches.xlsx", skip = 2, nulls = ["n/a"])
print(sales)

// Another sheet, joined to the first.
type Target = { branch: string, target: int }
let targets = read_excel<Target>("data/branches.xlsx", sheet = "Targets")
let report = sales
  |> join(targets, on = branch)
  |> select(branch, units, target, reached = (units ?? 0) >= target)
print(report)

write_excel(report, "out/report.xlsx", sheet = "Report")
write_excel(targets, "out/report.xlsx", sheet = "Targets")   // beside the first
print(count(read_excel<Target>("out/report.xlsx", sheet = "Targets")))
```

```text output
+--------+-------+-------+------------+-------+
| branch | units | price | sold on    | paid  |
+--------+-------+-------+------------+-------+
| north  |    10 |  2.5  | 2026-01-05 | true  |
| south  |  null |  7.25 | 2026-01-06 | false |
| east   |     5 |  null | 2026-02-28 | true  |
+--------+-------+-------+------------+-------+
+--------+-------+--------+---------+
| branch | units | target | reached |
+--------+-------+--------+---------+
| north  |    10 |      8 | true    |
| south  |  null |      6 | false   |
| east   |     5 |      9 | false   |
+--------+-------+--------+---------+
3
```

The named arguments of `read_excel`:

| Argument | Default | Meaning |
| --- | --- | --- |
| `sheet` | the first sheet | The name of the sheet |
| `range` | all of the sheet | The block of cells that holds the table, by its first and last cell: `"B3:F200"`. `"B3:F"` goes on to the last row, and `"B:F"` is all of the columns |
| `skip` | `0` | The number of rows of the sheet to pass over before the header, empty ones included: the header is in row `skip` + 1. With `range`, they are the rows of the block |
| `header` | `true` | Whether the first row names the columns; with `header = false` they are the columns of the row type, in order |
| `nulls` | `[]` | Texts that mean null, besides an empty cell |
| `zone` | | How to read texts of times [with an offset from UTC](#times-with-an-offset-from-utc) |
| `decimal`, `date_format`, `datetime_format`, `era` | | How [numbers and dates](#numbers-and-dates-in-another-form) are written that are typed as text |
| `on_error` | `"stop"` | `"null"` makes null of [values that cannot be read](#values-that-cannot-be-read) |
| `file_name` | | The column that takes the path of the file, as for [many files at once](#many-files-at-once) |

How cells become values:

- A cell holds a number, text, a truth value or a date, whatever the column is declared as. It
  is read the way the same value written in a CSV file would be: the number 12 fits `int`,
  `float`, `decimal` and `string`; the number 12.5 does not fit `int`
  (`cannot read '12.5' as an int`).
- A number typed as text, such as `'007` or a `5` with a space after it, is read as a number in
  a column of numbers, and stays text in a `string` column, where the zeros are kept.
- A date cell is read as a `date`, and as a `datetime` when it has a time of day. A date written
  as text, `2026-03-01`, is read too.
- A `duration` is a number of seconds, as in the other formats, or a cell that Excel formats as
  a length of time (`[h]:mm:ss`).
- An empty cell is null, and so is a cell that shows an error such as `#N/A` or `#DIV/0!`.
- A formula is read as its result, the one that Excel saved in the file.
- The spaces around the name of a column in the header, which cannot be seen in a sheet, are not
  part of the name. A line break inside a name is: ``type T = { `Price\n(THB)`: float }``.
- Rows that are wholly empty are passed over, wherever they are.

`write_excel(t, path, sheet = "Report")` writes a sheet of a workbook: the header in bold, which
stays in sight when you scroll down, numbers as numbers, dates and times as dates that Excel can
sort and filter, and nulls as empty cells. Each column is as wide as its values need, up to 60
letters. The name of the file has to end in `.xlsx`.

- If the workbook is there already, its other sheets stay as they are, with their formulas, charts
  and colours. A sheet of the same name is replaced, with all that is on it: its own formulas,
  colours, charts and notes go. Formulas of other sheets that read from it are computed again when
  somebody opens the workbook.
- Without `sheet`, the sheet is named `Sheet1`, and the workbook has no other: one that has others
  is not replaced, and the program stops.
- A sheet that has a table (*Format as Table*), a pivot table or a query of Excel on it is not
  replaced, since other sheets can depend on it. Let the program write a sheet that has nothing but
  rows, and put the pivot table on another sheet. Its rows are read again when somebody opens the
  workbook.
- A workbook that cannot be read, such as one with a password, is left as it is, and the program
  stops.
- Two programs cannot write sheets of the same workbook at the same time: the one that ends last
  says so and leaves the workbook as the other wrote it.
- A sheet holds 1,048,575 rows under its header. A larger table is an error; write it as CSV or
  Parquet.
- Excel keeps every number as a float with 15 digits. A `decimal` is written as such a number,
  and an `int` beyond 9,007,199,254,740,992 as text, so that no digit of it changes.
- A sheet is read on one core. For a table of millions of rows, a CSV or a Parquet file is read many
  times faster.
- While a sheet is written, its rows wait in a temporary file, in the folder that the system has for
  such files, so that a long table does not have to fit in memory. The texts of a workbook, which
  its sheets share, do.

## SQLite

`read_sql<T>(path, query)` runs a query on a SQLite database file and returns the result as a table.
`write_sql(table, path, name)` writes a table to the database under the name `name`.

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("data/sales.csv")

// write two tables to one database (the file is created if it does not exist yet)
write_sql(sales, "out/shop.db", "sales")
write_sql(sales |> group(product) |> agg(units = sum(qty)), "out/shop.db", "product_units")

// the query is full SQLite SQL; the result's column names must match the declared ones
type Row = { region: string, day: date, revenue: float }
read_sql<Row>("out/shop.db", """
  select region, date as day, qty * price as revenue
    from sales
   where price is not null
   order by revenue desc
   limit 3
  """)
  |> print()

// the query result can be used in a pipeline like any other table
read_sql<{ product: string, units: int }>("out/shop.db", "select * from product_units")
  |> where(units > 5)
  |> sort(desc(units))
  |> print()
```

```text output
+--------+------------+---------+
| region | day        | revenue |
+--------+------------+---------+
| east   | 2026-02-20 |   199.8 |
| north  | 2026-03-15 |   100.0 |
| north  | 2026-01-17 |    30.0 |
+--------+------------+---------+
+---------+-------+
| product | units |
+---------+-------+
| widget  |    33 |
| gadget  |     9 |
+---------+-------+
```

- SQLite itself is embedded in `biggo`, so there is nothing extra to install.
- The database is opened read-only during `read_sql`.
- Result columns are matched by name. Use `as` in the SQL to give them names that match the declared
  type.
- A column of SQLite can hold values of several kinds, so each is read by what it is: a text by the
  [rules for texts](#how-values-look-in-files), and a number if the declared type holds it. The `REAL`
  2.0 is an `int`, 2.5 is not, and 0 and 1 are a `bool`.
- `write_sql` **replaces** the whole table of that name (other tables in the database are not
  touched), or adds to it with [`append = true`](#adding-to-a-file). The write happens in a single
  transaction: if it fails partway, the old table is still there.
- A `where` that follows `read_sql` runs in biggo and is not pushed into the SQL: if the table is
  large, filter in the query. `take(n)` right after `read_sql` stops the reading after `n` rows.
- Reading from SQLite runs on a single thread.
- Do not put a value that comes from outside of the program into the text of a query, as in
  `f"select * from users where name = '{name}'"`. With a quote in the name, the query is another one.
  Compare it in biggo: `read_sql<User>(db, "select * from users") |> where(name == wanted)`.

## PostgreSQL

When the first argument of `read_sql` or `write_sql` is an address that starts with
`postgres://` (or `postgresql://`), it names a database on a PostgreSQL server in place of a
file:

```text
postgres://user:password@host:port/database
```

```biggo check
// The password is not written in the program: it comes from the environment.
let password = env("SHOP_PASSWORD") ?? ""
let shop = "postgres://report:" + password + "@db.example.com:5432/shop"

type Order = { id: int, customer: string, total: decimal, placed: datetime, paid: bool }
let orders = read_sql<Order>(shop, "select id, customer, total, placed, paid from orders")

let daily = orders
  |> where(paid)
  |> group(day = to_date(placed))
  |> agg(orders = count(), revenue = sum(total))
print(daily |> sort(desc(day)) |> take(7))

// The result as a table of the database, in the schema `reports`.
write_sql(daily, shop, "reports.daily_revenue")
```

- The query is PostgreSQL's SQL, and its result columns are matched to the row type by name.
  PostgreSQL writes names in lower case unless they are quoted, so `select OrderId` gives a
  column named `orderid`.
- Values are read as the declared type: `integer` and `bigint` as `int`, `numeric` as `decimal`
  or `float`, `text` and `varchar` as `string`, `boolean` as `bool`, `date` and `timestamp` as
  `date` and `datetime`. Any column can be read as `string`.
- A `timestamptz` needs [`zone`](#times-with-an-offset-from-utc), as in
  `read_sql<Order>(shop, query, zone = "Asia/Bangkok")`. The query runs in that zone too, so
  `date_trunc('day', placed)` is a day of its clocks.
- Only the columns the program uses are sent by the server, and `take(n)` right after `read_sql`
  stops it after `n` rows; the rows keep the order that the query asks for. A `where` in biggo is
  checked after the rows arrive: to filter a large table, filter in the query.
- `write_sql` **replaces** the table of that name, or adds to it with
  [`append = true`](#adding-to-a-file), in one transaction: the table changes when every row is in it,
  or not at all. `"schema.table"` names a table in a schema. Columns are
  made as `bigint`, `double precision`, `boolean`, `text`, `date`, `timestamp` and
  `numeric(38, 6)`; a `duration` is stored as its seconds.
- Rows cross the connection with PostgreSQL's `COPY`, which is the fastest way in and out of
  the server. The result of a query is held in memory while it is read, on one thread.
- A password can hold any character, such as `@` or `/`, except that a `%` which two digits or
  letters from A to F follow is written `%25`. Percent signs work as in every address: `p%40ss`
  is `p@ss`.
- In messages and in `explain`, an address is shown without its password:
  `postgres://report:***@db.example.com:5432/shop`.
- A server that does not answer is given up after 30 seconds. `connect_timeout=5` after a `?` at
  the end of the address makes that 5 seconds. It is the time for connecting and logging in; a
  query may take as long as it needs.

A connection to another machine is encrypted, and the server has to prove with its certificate that
it is the one you mean. Otherwise anybody on the way could read the password and the rows. A
connection to this machine (`localhost`) is encrypted if the server can do that. The setting
`sslmode`, in the words of PostgreSQL's own tools and after a `?` at the end of the address, asks for
something else:

| `sslmode` | Meaning |
| --- | --- |
| `verify-full`, `verify-ca` | Encrypted, and the certificate of the server must be one this machine trusts, made out for the host in the address. This is what another machine gets without the setting |
| `require` | Encrypted, without a look at who answers |
| `prefer` | Encrypted if the server can, and plain if it cannot. This is what `localhost` gets |
| `disable` | Not encrypted |

A company or a cloud provider may sign the certificates of its servers itself. Name the file that
holds the certificate of that authority (in the form of PEM) with `sslrootcert`:
`postgres://report:...@db.example.com/shop?sslrootcert=/etc/ssl/shop-ca.pem`.

## MySQL and MariaDB

An address that starts with `mysql://` (or `mariadb://`) names a database on a MySQL or MariaDB
server, and works with `read_sql` and `write_sql` the way a PostgreSQL address does:

```biggo check
let password = env("SHOP_PASSWORD") ?? ""
let shop = "mysql://report:" + password + "@db.example.com:3306/shop"

type Order = { id: int, customer: string, total: decimal, placed: datetime, paid: bool }
let orders = read_sql<Order>(shop, "select id, customer, total, placed, paid from orders")
print(orders |> where(paid) |> group(customer) |> agg(spent = sum(total)) |> sort(desc(spent)) |> take(10))

write_sql(orders |> where(not paid), shop, "unpaid_orders")
```

- The query is MySQL's SQL. Values are read as the declared type, as for PostgreSQL: a
  `TINYINT(1)` or `BOOLEAN` column holds 1 and 0, which a `bool` reads.
- The server converts a `TIMESTAMP` to the time zone of the connection, and does not say so. Name
  that zone with `zone`, as in `read_sql<Order>(shop, query, zone = "Asia/Bangkok")`; without it, the
  server uses the one that it is set to. A server that has not loaded the names of the zones knows
  only distances from UTC, as in `"+07:00"`. A `DATETIME` has no zone, and is read as it is stored.
- The query runs as it is written, and its rows come in the order it asks for. Every column it
  selects is sent, so select the ones you need; `take(n)` right after `read_sql` stops the
  server after `n` rows.
- `write_sql` **replaces** the table of that name. MySQL cannot undo the making of a table, so
  the rows are written to a new table that takes the name, in one step, when every row is in it;
  a query that fails leaves the old table as it was. Columns are made as `BIGINT`, `DOUBLE`,
  `BOOLEAN`, `LONGTEXT`, `DATE`, `DATETIME(6)` and `DECIMAL(38, 6)`. With
  [`append = true`](#adding-to-a-file) the rows are added to the table, all of them or none if its
  engine knows transactions, as InnoDB does.
- A MySQL table cannot hold a `float` that is not a number (`NaN`) or is infinite: writing one
  is an error that names the column.
- The password, its characters and `connect_timeout` are as for PostgreSQL.

As with PostgreSQL, a server on another machine has to prove with its certificate who it is. The
setting `ssl-mode`, in MySQL's own words (in upper or lower case) and after a `?` at the end of the
address, asks for something else:

| `ssl-mode` | Meaning |
| --- | --- |
| `VERIFY_IDENTITY` | Encrypted, and the certificate of the server must be signed by a public authority and made out for the host in the address. This is what another machine gets without the setting |
| `VERIFY_CA` | The same, whatever host the certificate is made out for |
| `REQUIRED` | Encrypted, without a look at who answers |
| `PREFERRED` | Encrypted if the server can, and plain if it cannot. This is what `localhost` gets |
| `DISABLED` | Not encrypted |

A MySQL server that was set up without a certificate makes one for itself, which nobody vouches for.
Connect to it with `ssl-mode=REQUIRED`, or name the file with the certificate of its authority
(`ca.pem` in the folder of its data) with `ssl-ca`, together with `ssl-mode=VERIFY_CA`.

## Common errors

| Message | Cause |
| --- | --- |
| `cannot open x.csv: there is no such file in ..., the folder of the program` | Wrong path: paths are relative to the folder of the program file |
| `x.csv has no column `c`; its columns are a, b` | The column name does not match the header (upper and lower case are treated as different) |
| `x.csv, line 12: column `c` has no value, but is declared `int`; declare it `int?`` | A value is missing in a column that is not declared nullable. In a CSV file an empty text is one too |
| `x.csv, line 12: cannot read 'abc' as an int for column `c`` | The value on that line is not of the declared type |
| `x.csv, line 12: cannot read '31/01/2026' as a date for column `day`; if the file writes them like this, say so with `date_format = "%d/%m/%Y"`` | See [Numbers and dates in another form](#numbers-and-dates-in-another-form) |
| `x.csv, line 12: cannot read '2026-01-05' as a date for column `day`; it is not written as `date_format` says` | The file writes its dates in more than one way. Declare the column `string`, and read it with `try_parse_date(day, "%d/%m/%Y") ?? try_to_date(day)` |
| `x.csv, line 12: cannot read '2026-01-05T09:30:00+07:00' as a datetime for column `at`; it has an offset from UTC, so say by whose clocks to read it, as in `zone = "Asia/Bangkok"`` | See [Times with an offset from UTC](#times-with-an-offset-from-utc) |
| `x.csv, line 12: cannot read '0.1234567' as a decimal for column `rate`; a decimal has 6 digits after the point, so read it as `float`, or as `string`` | The number has more digits than a `decimal` holds, and biggo does not round it on its own |
| `x.csv is not UTF-8 text; if it is in another encoding, name it, as in `encoding = "tis-620"`` | The file is in another encoding, such as TIS-620 or Windows-1252 |
| `x.csv has no column `id`; its columns are id;name; if the file separates its columns with another character, name it, as in `delimiter = ";"`` | The file uses another delimiter than `,`, so the whole header was read as one column |
| `x.csv, line 12: the row has 3 fields, but the header has 5` | The number of fields differs from the header. This usually comes from a `,` or `"` in a value that is not wrapped in `"..."` |
| `x.csv, line 12: the quote that opens a field here is never closed` | A field begins with `"`, and everything after it, line breaks included, belongs to it. A `"` at the start of a value has to be written `"""` |
| `x.json, line 12: cannot read "abc" as an int for field `c`` | The field's value is not of the declared type. In an array the message counts items: `x.json, item 12` |
| `x.json, line 12: every line must be one JSON object, but this one is 5` | A line (or, in an array, an item) is a number, a string or a list instead of an object |
| `no object of x.json has a field `totl`; did you mean `total`?` | The name in the row type is not the one in the file |
| `no object of x.json has a field `id`; its field `data` holds a list of 2 objects: to read those, add `rows = "data"`` | The rows are [in a list](#objects-and-lists-inside-them) of the object that the file is |
| `no item of `items` in x.json has a field `id`; the object around them has one: name the column `$.id`` | With `rows`, a name without `$` is that of a field of the items |
| `x.json starts a JSON array with `[`, but does not end with `]`` | The file is cut short, or has something after the array |
| `x.csv.gz is not whole: it ends in the middle of what is packed in it` | The packed file is cut short, as after a download that broke off |
| `cannot add to x.csv: its columns are a, b, and those of the table are a, c` | Rows can only be [added](#adding-to-a-file) to a file with the same columns |
| `no file matches logs/*.csv in ..., the folder of the program` | A pattern that matches nothing: check the folder, which is relative to the program |
| `x.csv has 3 columns, but its row type has 5` | With `header = false`, the file has fewer columns than the row type declares |
| `x.csv has nothing after the 9 lines that `skip` passes over` | `skip` is larger than the file |
| `x.xlsx has no sheet "2026"; its sheets are Sales, Targets` | The name of the sheet is not exact: upper and lower case, and spaces, matter |
| `x.xlsx, sheet "Sales", cell B5: cannot read 'north' as an int for column `units`` | A cell of the column holds something else than the declared type, often because the table starts lower in the sheet: see `skip` and `range` |
| `cannot write x.xlsx: the workbook that is there has other sheets: Notes; to write beside them, name the sheet, as in sheet = "Sheet1"` | Without `sheet`, `write_excel` makes a workbook that has no other sheet |
| `cannot write x.xlsx: the workbook that is there cannot be changed: its sheet "Data" has a table, a pivot table or a query of Excel, ...` | Write the rows to a sheet that has nothing else on it: see [Excel](#excel) |
| `x.db: no such table: t` | A message straight from SQLite |
| `cannot connect to postgres://app:***@db/shop: password authentication failed for user "app"` | What the PostgreSQL server said. `Connection refused` means no server answers at that host and port |
| `cannot connect to postgres://app:***@db/shop: ... invalid peer certificate ...` | The certificate of the server is not from an authority that this machine trusts, or is made out for another host: see [PostgreSQL](#postgresql) |
| `postgres://app:***@db/shop: relation "orders" does not exist` | A message straight from PostgreSQL, here for a table that is not there or is in another schema |

Errors from data point to the program line that *runs* the query (such as `print`), not the line
where `read_csv` is written, because the file is read when the query runs.
