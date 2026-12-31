# Built-in reference

A list of all of biggo's built-in functions, organized by category. The explanatory detail is on
the other pages. This page is for quick lookup.

Notation in the tables: *number* means `int`, `float` or `decimal`; *moment* means `date` or
`datetime`; *any* means any type that can be a column. Every scalar function propagates null: if an
argument is null, the result is null (except for `is_null`, and for `concat`, which leaves nulls out).

A built-in function can only be called. It cannot be used as a value (`map(xs, upper)` does not
work; write `map(xs, fn(s) { upper(s) })` instead), and you cannot give your own function the same
name as a built-in function.

## Scalar functions

These work both on ordinary values and in column expressions (which compute a whole column at once).

### null

| Function | Result |
| --- | --- |
| `is_null(x)` | `true` if `x`, which can also be a list, a record or a map, is null; always returns a non-null `bool` |
| `a ?? b` | (operator) `a` if it is not null, otherwise `b` |

### Numbers

| Function | Takes | Returns | Meaning |
| --- | --- | --- | --- |
| `abs(x)` | number | same type | Absolute value |
| `round(x)` | number | `float` (`decimal` if given a `decimal`) | Rounds to a whole number; halves round away from zero |
| `round(x, digits)` | number, `int` | same as above | Rounds to `digits` decimal places; a negative value rounds digits before the decimal point |
| `floor(x)` | number | `float` | Rounds down |
| `ceil(x)` | number | `float` | Rounds up |
| `sqrt(x)` | number | `float` | Square root (`NaN` if `x` is negative) |
| `trunc(x)`, `trunc(x, digits)` | number, `int` | like `round` | Cuts the digits off without rounding |
| `sign(x)` | number | same type | -1, 0 or 1 |
| `div(a, b)` | `int`, `int` | `int` | Whole-number division, dropping the remainder. `div(a, 0)` is an error |
| `pow(x, y)` | numbers | `float` | `x` to the power `y` |
| `exp(x)` | number | `float` | `e` to the power `x` |
| `ln(x)`, `log10(x)`, `log2(x)` | number | `float` | Logarithm to the base `e`, 10 and 2 |
| `log(x, base)` | numbers | `float` | Logarithm to any base |
| `greatest(a, b, ...)`, `least(a, b, ...)` | two or more values of one type | that type | The largest and the smallest of the values in one row. They also take strings, dates and durations |
| `clamp(x, low, high)` | values of one type | that type | `x` brought into the range: `least(greatest(x, low), high)` |
| `between(x, low, high)` | values of one type | `bool` | `x >= low and x <= high` |
| `is_nan(x)`, `is_finite(x)` | number | `bool` | Whether a float is "not a number", and whether it is neither that nor infinite |
| `pi()` | | `float` | 3.141592653589793 |
| `sin(x)` `cos(x)` `tan(x)` | number | `float` | Trigonometric functions of an angle in radians |
| `asin(x)` `acos(x)` `atan(x)` | number | `float` | Their inverses, which give radians |
| `atan2(y, x)` | numbers | `float` | The angle of the point (`x`, `y`), in radians |
| `degrees(x)`, `radians(x)` | number | `float` | Radians as degrees, and degrees as radians |

```biggo
print(abs(-3), abs(-2.5), abs(-1.5d))
print(round(2.5), round(-2.5), round(3.14159, 2), round(1234.5, -2), round(2.345d, 2))
print(floor(2.7), ceil(2.1), floor(-2.7), sqrt(2), sqrt(-1))
```

```text output
3 2.5 1.5
3.0 -3.0 3.14 1200.0 2.35
2.0 3.0 -3.0 1.4142135623730951 NaN
```

The `digits` argument of `round` and of `trunc` must be a program value, not a column.

```biggo
print(pow(2, 10), exp(0), ln(1), log10(1000), log(81, 3), sign(-5), sign(2.5))
print(div(7, 2), 7 % 2, div(-7, 2), -7 % 2, trunc(2.789), trunc(-2.789, 1), round(-2.789, 1))
print(greatest(1, 5, 3), least(1, 2.5), least("b", "a"), clamp(15, 0, 10), between(5, 1, 10))
print(is_nan(0.0 / 0.0), is_finite(1.0 / 0.0), round(pi(), 5), round(sin(pi() / 2), 3), round(degrees(pi()), 1))
```

```text output
1024.0 1.0 0.0 3.0 4.0 -1 1.0
3 1 -3 -1 2.0 -2.7 -2.8
5 1.0 a 10 true
true false 3.14159 1.0 180.0
```

- `div` and `%` belong together: `div(a, b) * b + a % b` is `a`. Both round toward zero, so
  `div(-7, 2)` is `-3` and `-7 % 2` is `-1`.
- The logarithm of zero is `-inf`, and of a negative number `NaN`, as `sqrt(-1)` is. No math
  function stops the program for a value outside its domain.
- `greatest` and `least` give null as soon as one value is null. Use `??` on a value that may be
  null: `greatest(a ?? 0, b ?? 0)`.
- `max` and `min` work down a column, in `agg`; `greatest` and `least` work across the values of
  one row.

### Codes and ranges

| Function | Takes | Returns | Meaning |
| --- | --- | --- | --- |
| `recode(x, mapping)` | key of the map, `map` | value of the map, nullable | What the map has for `x`; null for what it does not have |
| `recode(x, mapping, default)` | the same, and a value | value of the map | The same, with `default` for what the map does not have |
| `cut(x, edges)` | number, list of numbers | `string?` | The name of the range that `x` falls in, such as `"18 to 64"`. Each edge begins a range, and the last range has no end |
| `cut(x, edges, labels)` | the same, and a list of strings | `string?` | The same, with a name of your own for each range |

```biggo
let sexes = { "M": "male", "F": "female" }
print(recode("M", sexes), recode("X", sexes), recode("X", sexes, "other"))

let steps = [0, 18, 65]
print(cut(17, steps), cut(18, steps), cut(80, steps), cut(-1, steps), cut(17, steps, ["child", "adult", "senior"]))
print(cut(9.99, [0, 10, 50]), cut(10.0, [0, 10, 50]), cut(3, [1, 2, 3, 4]))
```

```text output
male null other
0 to 17 18 to 64 65 or more null child
0 to <10 10 to <50 3
```

- The map, the edges and the labels are values of the program and not columns. The default can be a
  column: `recode(country, names, country)` keeps what the map does not have. On a column,
  `names[country]` is the same as `recode(country, names)`.
- `recode` of null is null, with a default too: `recode(code, names, "other") ?? "missing"`.
- `cut` is null below the first edge, and for "not a number". The edges have to go up.
- A range of whole numbers is named by the first and the last number in it. In others the end does
  not belong to the range, which the sign `<` says: `10.0` is not in `"0 to <10"`.
- The ranges are strings, and sort as strings do. To show them in their order see
  [Labels for codes and ranges](04-tables.md#labels-for-codes-and-ranges).

### string

| Function | Returns | Meaning |
| --- | --- | --- |
| `length(s)` | `int` | Number of characters (Unicode code points) |
| `lower(s)` `upper(s)` | `string` | Lowercase / uppercase |
| `trim(s)`, `trim_left(s)`, `trim_right(s)` | `string` | Removes whitespace at both ends, at the start, or at the end |
| `trim(s, chars)`, `trim_left(s, chars)`, `trim_right(s, chars)` | `string` | Removes any of the characters of `chars` instead of whitespace |
| `left(s, n)`, `right(s, n)` | `string` | The first `n` characters, and the last |
| `repeat(s, n)` | `string` | `s` written `n` times over |
| `reverse(s)` | `string` | The characters in the opposite order |
| `title(s)` | `string` | Each word with its first letter in upper case and the rest in lower case |
| `concat(a, b, ...)` | `string` | Values of any type written one after the other, nulls left out |
| `like(s, pattern)` | `bool` | Whether `s` fits a SQL pattern: `%` is any run of characters, `_` any one |
| `format_number(x, decimals)`, `format_number(x, decimals, separator)` | `string` | A number with that many digits after the point and `,` between thousands, or another separator |
| `format_percent(x)`, `format_percent(x, decimals)` | `string` | A share as so many in a hundred: `0.125` as `"12.5%"` |
| `json_get(s, path)` | `string?` | What stands at `path` in the JSON text `s`, such as `"user.name"` or `"items[0].price"`; null if there is nothing |
| `try_json_get(s, path)` | `string?` | The same, and null where `s` is not JSON, which stops the program in `json_get` |
| `sha256(s)`, `md5(s)` | `string` | The digest of the text, as 64 and as 32 hexadecimal digits |
| `contains(s, part)` | `bool` | `s` has `part` inside it |
| `starts_with(s, part)` | `bool` | `s` starts with `part` |
| `ends_with(s, part)` | `bool` | `s` ends with `part` |
| `index_of(s, part)` | `int?` | Position of the first `part` in `s`, counted from 0; null if `s` does not have it |
| `substring(s, start)`, `substring(s, start, length)` | `string` | The part of `s` that starts at position `start` and runs to the end, or for `length` characters |
| `replace(s, from, to)` | `string` | `s` with every `from` replaced by `to` |
| `split_part(s, separator, n)` | `string?` | Piece number `n` of `s` when it is cut at every `separator`, counted from 0; null if there are not that many pieces |
| `pad_left(s, width)`, `pad_left(s, width, fill)` | `string` | `s` made `width` characters long by putting `fill` in front of it (a space, unless `fill` is given) |
| `pad_right(s, width)`, `pad_right(s, width, fill)` | `string` | The same, with `fill` put after it |
| `a + b` | `string` | (operator) Concatenates strings |

```biggo
print(length("biggo"), length("ภาษาไทย"), upper("Abc"), lower("Abc"), trim("  a b  ") + "|")
print(contains("biggo", "gg"), starts_with("biggo", "big"), ends_with("biggo", "x"))
```

```text output
5 7 ABC abc a b|
true true false
```

The second `length` call in the example takes Thai text, which has 7 characters. Search is literal
and case-sensitive.

```biggo
print(substring("2026-01-05", 0, 4), substring("2026-01-05", 5), substring("2026-01-05", -2))
print(replace("a-b-c", "-", "/"), split_part("a-b-c", "-", 1), split_part("a-b-c", "-", -1))
print(pad_left("7", 3, "0"), pad_right("ab", 5) + "|", index_of("hello", "l"), index_of("hello", "z"))
```

```text output
2026 01-05 05
a/b/c b c
007 ab   | 2 null
```

- Positions count characters from 0. A negative `start` or `n` counts from the end: `-1` is the
  last character, or the last piece.
- A position outside the string is not an error. `substring` gives what there is, so
  `substring("abc", 1, 99)` is `"bc"` and `substring("abc", 5)` is `""`; `split_part` gives null.
- An empty `from` or `separator` matches nothing: `replace` gives `s` back, and `s` is its own
  only piece.
- Padding never cuts: a string that is already `width` characters long comes back as it is. A
  `fill` of several characters is repeated and cut to fit, and `width` can be at most 1,000,000.
- `split(s, separator)` gives all the pieces at once, as a list. It is under
  [Lists and maps](#lists-and-maps), because a column cannot hold a list.

Numbers written for people, and the other functions:

```biggo
print(format_number(1234567.891, 2), format_number(1234567, 0), format_number(0.5d, 0), format_number(1234567.891, 2, " "))
print(format_percent(0.125), format_percent(0.125, 1), concat("order #", 42, " on ", @2026-01-05))
print(trim_left("0012300", "0"), left("hello", 2), right("hello", 3), repeat("=", 8), title("hello WORLD"))
print(like("widget", "wid%"), like("widget", "w_dget"), like("a widget", "wid%"), left(sha256("abc"), 12))
```

```text output
1,234,567.89 1,234,567 1 1 234 567.89
13% 12.5% order #42 on 2026-01-05
12300 he llo ======== Hello World
true true false ba7816bf8f01
```

- `format_number` rounds as `round` does, halves away from zero, and writes what rounds to zero
  without a sign. The mark before the decimals is always a point. It takes 0 to 15 decimals,
  and both they and the separator are values of the program, not columns.
- `concat` writes each value as `to_string` does and leaves nulls out, where `+` takes only
  strings and gives null as soon as one is null.
- `like` matches the whole string and tells upper case from lower. Write `\%` or `\_` for a
  percent sign or an underscore as such. For anything more, there is `regex_match`.
- `json_get` gives a string without its quotes, and any other value as it is written: `1.50`,
  `true`, `{"a": 1}`. A JSON `null` is null. Items are counted from 0, a name with a point in it is
  written in brackets and quotes (`["first.name"]`), and `$` is the whole value. The path is a value
  of the program, not a column. Details:
  [JSON inside a column](05-data-sources.md#json-inside-a-column).
- `reverse`, `left`, `right` and `title` go by characters. A letter made of several, such as a
  Thai consonant with a vowel above it, is taken apart by `reverse`.
- `sha256` and `md5` give the same digest as every other tool does for the same UTF-8 text.
  Use them for keys that have to be the same everywhere, and to hide an identifier before data
  is passed on. A digest of a short value, such as a phone number, can be undone by trying
  every value, so it hides little unless a secret text is joined on first.

### Regular expressions

| Function | Returns | Meaning |
| --- | --- | --- |
| `regex_match(s, pattern)` | `bool` | Whether `pattern` matches anywhere in `s` |
| `regex_extract(s, pattern)`, `regex_extract(s, pattern, group)` | `string?` | The first match of `pattern` in `s`, or the part of it that group number `group` matched; null if there is no match |
| `regex_replace(s, pattern, to)` | `string` | `s` with every match of `pattern` replaced by `to` |
| `regex_count(s, pattern)` | `int` | How many times `pattern` matches in `s` |

```biggo
print(regex_match("order-123", "[0-9]+"), regex_match("order-123", "^[0-9]+$"))
print(regex_extract("order-123", "[0-9]+"), regex_extract("order-123", "([a-z]+)-([0-9]+)", 1))
print(regex_replace("2026-01-05", "(\\d+)-(\\d+)-(\\d+)", "$3/$2/$1"))
```

```text output
true false
123 order
05/01/2026
```

- A pattern matches anywhere in the string. Put `^` and `$` around it to match the whole string.
- Patterns have the [syntax of the Rust `regex` library](https://docs.rs/regex/latest/regex/#syntax):
  character classes, repetition, groups, alternation, anchors and Unicode classes. There is no
  look-around and there are no backreferences, which is what lets every pattern run in time
  proportional to the length of the text.
- A backslash is written twice in a string: the pattern `\d+` is the string `"\\d+"`.
- Groups are numbered from 1 by their opening parenthesis, and group 0 is the whole match. A group
  that took no part in the match gives null.
- In `to`, `$1` stands for what group 1 matched (write `${1}` when a letter or digit follows),
  `$name` for a group written `(?P<name>...)`, and `$$` for a dollar sign.
- The pattern and the group cannot depend on a column: the pattern is compiled once for the whole
  query. They can be any other value of the program.
- A pattern that is written out as a string is checked before the program runs:

```biggo error
print(regex_extract("order-123", "([a-z]+-", 1))
```

```text output
error: `([a-z]+-` is not a regular expression: unclosed group
 --> example.bgo:1:34
  |
1 | print(regex_extract("order-123", "([a-z]+-", 1))
  |                                  ^^^^^^^^^^
```

### Dates and times

| Function | Takes | Returns | Meaning |
| --- | --- | --- | --- |
| `year(d)` `month(d)` `day(d)` | moment | `int` | Year, month (1–12), day of the month |
| `hour(t)` `minute(t)` `second(t)` | moment | `int` | Hour (0–23), minute, second; for a `date` these are 0 |
| `days(n)` `hours(n)` `minutes(n)` `seconds(n)` | `int` or `float` | `duration` | A span of time `n` units long |
| `total_seconds(d)`, `total_minutes(d)`, `total_hours(d)`, `total_days(d)` | `duration` | `float` | Length in that unit |
| `today()`, `now()` | | `date`, `datetime` | The day and the moment the program started |
| `weekday(d)` | moment | `int` | 1 for Monday to 7 for Sunday |
| `week(d)` | moment | `int` | The ISO week number: weeks start on Monday, and week 1 holds the year's first Thursday |
| `quarter(d)`, `day_of_year(d)` | moment | `int` | The quarter (1–4), and the day of the year (1–366) |
| `month_name(d)`, `day_name(d)` | moment | `string` | `"January"`, `"Monday"` |
| `is_weekend(d)` | moment | `bool` | Saturday or Sunday |
| `start_of_week(d)`, `start_of_month(d)`, `start_of_quarter(d)`, `start_of_year(d)` | moment | `date` | The first day of the period that `d` is in. A week starts on Monday |
| `end_of_month(d)` | moment | `date` | The last day of the month |
| `add_days(d, n)`, `add_months(d, n)`, `add_years(d, n)` | moment, `int` | type of `d` | `n` days, months or years later, or earlier when `n` is negative |
| `days_between(a, b)`, `months_between(a, b)`, `years_between(a, b)` | two moments | `int` | The whole days, months or years from `a` to `b` |
| `make_date(year, month, day)` | `int`s | `date` | A date from its parts |
| `make_datetime(year, month, day, hour, minute, second)` | `int`s | `datetime` | A datetime from its parts |
| `format_date(d, pattern)` | moment, `string` | `string` | A date or a datetime as text |
| `parse_date(s, pattern)`, `parse_datetime(s, pattern)` | `string`s | `date`, `datetime` | Text in a pattern as a date or a datetime |
| `try_parse_date(s, pattern)`, `try_parse_datetime(s, pattern)` | `string`s | `date?`, `datetime?` | The same, with null for text that does not fit |
| `time_bucket(t, size)` | moment, `duration` | `datetime` | The start of the interval of length `size` that `t` falls in |
| `to_zone(t, zone)` | moment, `string` | `datetime` | What the clocks of a time zone show when those of UTC show `t` |
| `to_utc(t, zone)` | moment, `string` | `datetime` | What the clocks of UTC show when those of a time zone show `t` |
| `to_unix(t)` | moment | `int` | Seconds since 1970-01-01T00:00:00 |
| `from_unix(n)` | `int` or `float` | `datetime` | The moment `n` seconds after 1970-01-01T00:00:00 |
| `fiscal_year(d, first_month)` | moment, `int` | `int` | The fiscal year that `d` belongs to |
| `buddhist_year(d)` | moment | `int` | The year of the Buddhist era, 543 more than `year(d)` |

A *moment* is a `date` or a `datetime`.

```biggo
let t = @2026-12-25T18:30:45
print(year(t), month(t), day(t), hour(t), minute(t), second(t), hour(@2026-12-25))
print(days(2), hours(1.5), minutes(90), seconds(0.25), total_seconds(days(1)))
print(t + days(7), t - @2026-01-01, total_seconds(t - @2026-12-25) / 3600)
```

```text output
2026 12 25 18 30 45 0
2d 00:00:00 01:30:00 01:30:00 00:00:00.25 86400.0
2027-01-01T18:30:45 358d 18:30:45 18.5125
```

Parts of the calendar, and periods:

```biggo
let day = @2026-10-09
print(weekday(day), day_name(day), week(day), quarter(day), day_of_year(day), is_weekend(day))
print(start_of_week(day), start_of_month(day), start_of_quarter(day), start_of_year(day), end_of_month(day))
print(add_days(day, 30), add_months(@2026-01-31, 1), add_years(@2024-02-29, 1), add_months(@2026-01-31T09:30, 1))
print(days_between(@2026-01-01, day), months_between(@2026-01-15, day), years_between(@1990-05-20, day))
print(make_date(2026, 2, 28), time_bucket(@2026-10-09T14:44:59, minutes(15)), fiscal_year(day, 10))
```

```text output
5 Friday 41 4 282 false
2026-10-05 2026-10-01 2026-10-01 2026-01-01 2026-10-31
2026-11-08 2026-02-28 2025-02-28 2026-02-28T09:30:00
281 8 36
2026-02-28 2026-10-09T14:30:00 2027
```

- `add_days`, `add_months` and `add_years` give a `date` for a `date`, and for a `datetime` a
  `datetime` at the same time of day. (`d + days(1)` gives a `datetime` even for a `date`.)
- A day that the new month does not have becomes that month's last day: one month after 31
  January is 28 or 29 February, and one year after 29 February is 28 February.
- The `_between` functions count whole units, so they round toward zero:
  `months_between(@2026-01-15, @2026-02-14)` is 0. They are negative when `b` is before `a`.
  `years_between(born, today())` is an age.
- `time_bucket` counts intervals from 1970-01-01T00:00:00. Use it to group readings by the hour
  or by the quarter of an hour: `group(slot = time_bucket(at, minutes(15)))`.
- `fiscal_year(d, first_month)` names a fiscal year for the calendar year it ends in. With years
  that start in October, `fiscal_year(@2026-10-09, 10)` is 2027.
- `make_date` and `make_datetime` stop the program for parts that are no date, such as day 30 of
  month 2. No date is earlier than the year 0 or later than the year 9999.
- A time zone is a place, as in `"Asia/Bangkok"`, `"UTC"`, or a distance from UTC, as in `"+07:00"`.
  From one place to another go through UTC: `to_zone(to_utc(t, "Asia/Bangkok"), "Asia/Tokyo")`.
  When summer time ends, clocks show an hour twice, and `to_utc` takes the first of the two; when it
  starts, they pass over an hour, and a time in it counts as that long after the change.
  Files with times in them are best read [with `zone`](05-data-sources.md#times-with-an-offset-from-utc).
- `to_unix` and `from_unix` take the datetime for one in UTC. The Unix time of a clock in Bangkok is
  `to_unix(to_utc(t, "Asia/Bangkok"))`.
- `today()` and `now()` read the clock of the machine, in its own time zone, the first time the
  program asks, and give that same moment for the rest of the run. Set the environment variable
  `BIGGO_NOW` to run a program as of another moment: `BIGGO_NOW=2026-01-31T18:30:00 biggo run report.bgo`.

Dates as text, in other forms than `2026-10-09`:

```biggo
let day = @2026-10-09
print(format_date(day, "%d/%m/%Y"), format_date(day, "%A %-d %B %Y"), format_date(@2026-10-09T14:05, "%H:%M on %d %b"))
print(parse_date("09/10/2026", "%d/%m/%Y"), parse_datetime("20261009 1405", "%Y%m%d %H%M"))
print(try_parse_date("31/02/2026", "%d/%m/%Y"), try_parse_date("9 Oct 2026", "%d %b %Y"))

// Thai dates count years in the Buddhist era.
print(format_date(day, "%d/%m/%Y", era = "buddhist"), parse_date("29/02/2567", "%d/%m/%Y", era = "buddhist"))
```

```text output
09/10/2026 Friday 9 October 2026 14:05 on 09 Oct
2026-10-09 2026-10-09T14:05:00
null 2026-10-09
09/10/2569 2024-02-29
```

A pattern is text in which each `%` code stands for a part of the date:

| Code | Part | Code | Part |
| --- | --- | --- | --- |
| `%Y` | year, 4 digits | `%H` | hour, 00–23 |
| `%y` | year, 2 digits | `%I` | hour, 01–12 |
| `%m` | month, 01–12 | `%p` | `AM` or `PM` |
| `%B`, `%b` | month name, full and short | `%M` | minute |
| `%d` | day, 01–31 | `%S` | second |
| `%e` | day, padded with a space | `%f` | fraction of a second, 9 digits |
| `%j` | day of the year | `%A`, `%a` | weekday name, full and short |
| `%F` | the same as `%Y-%m-%d` | `%T` | the same as `%H:%M:%S` |
| `%-d`, `%-m`, `%-H` | the part with no padding | `%%` | a percent sign |

- The codes are those of `strftime`. The full list is in the documentation of the
  [chrono library](https://docs.rs/chrono/latest/chrono/format/strftime/index.html), which biggo
  uses. Codes for a time zone are refused, because a `datetime` has none.
- Month and day names are printed in English by default. Use `%OB`, `%Ob`, `%OA` and
  `%Oa` to print Thai names. The corresponding patterns accept both languages as input.
  See the [Thai data guide](workflows/thai.md).
- Reading is lenient about padding: `%d/%m/%Y` reads both `09/10/2026` and `9/10/2026`. It is
  strict about the year: `%Y` needs all four digits, so `31/12/25` does not become the year 25.
  `%y` reads two, 70 to 99 as 1970 to 1999 and 00 to 69 as 2000 to 2069; in the Buddhist era, 00 to
  99 are 2500 to 2599.
- `parse_date` and `parse_datetime` stop the program for text that does not fit the pattern or
  that is no real date. The `try_` forms give null instead.
- `parse_datetime` with a pattern that has no time of day gives the start of the day.
- `era = "buddhist"` writes and reads years 543 ahead, as Thai dates have them: 2569 for 2026.
  Subtracting 543 after reading would not be enough, because 29 February 2567 is a real day but
  the year 2567 has no 29 February.
- The pattern and the era cannot depend on a column. A pattern that is written out as a string is
  checked before the program runs. One that is to read dates needs all of a date in it: `%d/%m` writes
  one, but cannot read any.
- For a whole column of a file, `read_csv(..., date_format = "%d/%m/%Y")` reads such texts
  [straight into dates](05-data-sources.md#numbers-and-dates-in-another-form).

### Conversions

| Function | Takes | Returns |
| --- | --- | --- |
| `to_int(x)` | `int` `float` `decimal` `string` `bool` | `int` (the fraction is dropped) |
| `to_float(x)` | `int` `float` `decimal` `string` | `float` |
| `to_decimal(x)` | `int` `float` `decimal` `string` | `decimal` |
| `to_string(x)` | any | `string` |
| `to_date(x)`, `to_date(s, zone)` | `string` `date` `datetime` | `date` |
| `to_datetime(x)`, `to_datetime(s, zone)` | `string` `date` `datetime` | `datetime` |
| `to_bool(x)` | `string` `int` `bool` | `bool` |
| `try_to_int(x)`, `try_to_float(x)`, `try_to_decimal(x)`, `try_to_date(x)`, `try_to_datetime(x)`, `try_to_bool(x)` | as the function without `try_` | the same type, nullable |
| `parse_number(s)`, `parse_number(s, decimal = ",")` | `string` | `float?` |
| `hash(x)`, `hash(x, seed)` | any, `int` | `int` |
| `null_if(x, value)` | two values of one type | that type, nullable |

A value that cannot be converted stops the program with an error. The `try_` form of each
conversion gives null for such a value instead, which is what data that people typed needs:

```biggo
let answers = from_rows([{ age: "42", joined: "yes" }, { age: "n/a", joined: "-" }, { age: "17 ", joined: "N" }])
answers
  |> derive(years = try_to_int(age), member = try_to_bool(joined), known = null_if(joined, "-"))
  |> print()
print(parse_number("1,234.50"), parse_number("45%"), parse_number("(120)"), parse_number("฿1,500"), parse_number("twelve"))
print(parse_number("1.234,50 €", decimal = ","), parse_number("12,90"), parse_number("12,90", decimal = ","))
```

```text output
+-----+--------+-------+--------+-------+
| age | joined | years | member | known |
+-----+--------+-------+--------+-------+
| 42  | yes    |    42 | true   | yes   |
| n/a | -      |  null | null   | null  |
| 17  | N      |    17 | false  | N     |
+-----+--------+-------+--------+-------+
1234.5 0.45 -120.0 1500.0 null
1234.5 null 12.9
```

- Texts are read by the rules that also hold [for files](05-data-sources.md#how-values-look-in-files).
  `to_bool` reads `true` / `false`, `t` / `f`, `yes` / `no`, `y` / `n`, `on` / `off` and `1` / `0`, in
  any letter case and with spaces around them, and the ints 1 and 0. It also reads
  `จริง` / `เท็จ` and `ใช่` / `ไม่ใช่`. Numeric conversions accept Unicode decimal digits.
- A text with an offset from UTC, such as `"2026-01-05T09:30:00+07:00"`, needs a time zone:
  `to_datetime(s, "Asia/Bangkok")` is what the clocks of Bangkok show at that moment, and
  `to_date(s, "Asia/Bangkok")` the day that it is there.
- `to_decimal` stops the program for a text with more than 6 digits after the point, and rounds a
  `float` to 6: `to_decimal(to_float(s))` is the way to round the text.
- `parse_number` reads numbers as people write them: with `,`, a space or `'` between thousands, with
  `%` (the result is divided by 100), with the sign or the code of a currency (`$5`, `1,500 THB`), and
  with a minus on either side or parentheses for a negative amount. `decimal = ","` is for numbers
  with a comma before the fraction, `1.234,50`. The marks between thousands have to stand where they
  belong, or the number could mean something else than it seems to: `"12,90"` is null without
  `decimal = ","`, and so is everything that is not a number. `read_csv(..., decimal = ",")` reads a
  file [like that](05-data-sources.md#numbers-and-dates-in-another-form).
- `hash(x)` is a number from 0 up that is the same for the same value on every machine and in
  every version, and spread evenly: `where(hash(customer) % 10 == 0)` keeps the same tenth of
  the customers in every table. A `seed` gives another spread.
- `null_if(x, value)` gives null when `x` equals `value` and `x` otherwise. It turns the markers
  that files use for "no value" into null: `null_if(amount, -999)`, `null_if(name, "")`.
- `to_int` and `try_to_int` take digits with an optional sign, and allow spaces around them:
  `"17 "` is 17, but `"1,200"` and `"12 kg"` are not ints. Use `parse_number` when the data has
  separators between thousands.

Details and more examples are in [The type system](03-types.md#conversion-functions).

## Aggregate

Used inside `agg(...)` and `pivot(...)`. Those that take one column, or a condition, also work
inside `window(...)`, where they are computed over each partition. They reduce the values of a
group to a single value, and skip nulls.

| Function | Takes | Returns |
| --- | --- | --- |
| `count()` | — | `int` number of rows |
| `count(x)` | any | `int` number of non-null values |
| `count_distinct(x)` | any | `int` number of distinct values |
| `sum(x)` | number, `duration` | same type |
| `mean(x)` | number | `float` |
| `median(x)` | number | `float` |
| `stddev(x)`, `variance(x)` | number | `float?` standard deviation and variance of a sample; null if there are fewer than 2 values |
| `stddev_pop(x)`, `variance_pop(x)` | number | `float?` the same of a whole population, which divide by the number of values instead of one less |
| `quantile(x, share)` | number, `float` | `float` the value a share of the way from the smallest to the largest: `quantile(x, 0.5)` is the median |
| `product(x)` | number | `float` all the values multiplied |
| `count_if(condition)` | `bool` | `int` number of rows where the condition is true |
| `any(condition)`, `all(condition)` | `bool` | `bool` whether the condition is true in some row, and in every row |
| `count_null(x)` | any | `int` number of nulls |
| `string_agg(x, separator)` | `string`, `string` | `string` the values joined, in the order of the rows, with the separator between them |
| `arg_max(x, by)`, `arg_min(x, by)` | any, any except `bool` | type of `x`: the value of `x` in the row where `by` is largest or smallest |
| `weighted_mean(x, weight)` | number, number | `float` the mean in which each value counts as much as its weight |
| `min(x)` `max(x)` | any except `bool` | same type |
| `mode(x)` | any | same type; the value that occurs most often, and of several such the smallest |
| `first(x)` `last(x)` | any | same type; the value of the first / last row of the group |
| `corr(y, x)` | number, number | `float?` Pearson correlation |
| `cov(y, x)` | number, number | `float?` sample covariance |
| `slope(y, x)` | number, number | `float?` slope of the least-squares line |
| `intercept(y, x)` | number, number | `float?` y-intercept of the same line |

```biggo
let t = from_rows([
  { g: "a", x: 1, y: 2.0 },
  { g: "a", x: 2, y: 4.5 },
  { g: "a", x: 4, y: 7.5 },
  { g: "b", x: 5, y: null },
])
t
  |> group(g)
  |> agg(
    n = count(),
    ys = count(y),
    total = sum(x),
    avg = mean(y),
    mid = median(x),
    spread = round(stddev(x), 3),
    low = min(y),
    start = first(x),
    r = round(corr(y, x), 3),
    line = round(slope(y, x), 3),
  )
  |> print()
```

```text output
+---+---+----+-------+-------------------+-----+--------+------+-------+-------+-------+
| g | n | ys | total |               avg | mid | spread |  low | start |     r |  line |
+---+---+----+-------+-------------------+-----+--------+------+-------+-------+-------+
| a | 3 |  3 |     7 | 4.666666666666667 | 2.0 |  1.528 |  2.0 |     1 | 0.991 | 1.786 |
| b | 1 |  0 |     5 |              null | 5.0 |   null | null |     5 |  null |  null |
+---+---+----+-------+-------------------+-----+--------+------+-------+-------+-------+
```

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
read_csv<Sale>("data/sales.csv")
  |> group(region)
  |> agg(
    big = count_if(qty > 3),
    every = all(qty > 0),
    p90 = quantile(qty, 0.9),
    products = string_agg(product, ", "),
    best = arg_max(product, qty),
    paid = round(weighted_mean(price, qty), 2),
  )
  |> sort(region)
  |> print()
```

```text output
+--------+-----+-------+--------------------+-------------------------------+--------+-------+
| region | big | every |                p90 | products                      | best   |  paid |
+--------+-----+-------+--------------------+-------------------------------+--------+-------+
| east   |   1 | true  |  3.6               | gizmo, widget, gadget         | widget | 31.4  |
| north  |   2 | true  |  9.100000000000001 | widget, gadget, widget, gizmo | widget |  8.21 |
| south  |   2 | false | 10.600000000000001 | widget, gadget, widget        | widget |  2.5  |
+--------+-----+-------+--------------------+-------------------------------+--------+-------+
```

- `quantile` places the share between the two nearest values, in proportion: of the values 1, 2,
  3 and 10, `quantile(x, 0.9)` is 7.9. The share is a value of the program from 0 to 1, not a
  column.
- `count_if`, `any` and `all` take any condition over the columns. A row where the condition is
  null is not counted, does not make `any` true, and does not make `all` false.
- `any` and `all` are null for a group with no row where the condition is known.
- `string_agg` skips nulls. Its separator is a value of the program, not a column.
- `arg_max` and `arg_min` take the first such row when several have the same largest or smallest
  value, and skip the rows where `by` is null: `arg_max(product, qty)` is the best-selling
  product, and `arg_min(name, date)` the name on the earliest date.
- `weighted_mean(x, weight)` is `sum(x * weight) / sum(weight)` over the rows where neither is
  null.

Details: [group and agg](04-tables.md#summarizing-by-group-group-and-agg), [statistics](04-tables.md#statistics)

## Window function

Used only inside `window(...)`. They give one value per row.

| Function | Returns | Meaning |
| --- | --- | --- |
| `row_number()` | `int` | Position of the row in its partition, starting at 1 |
| `rank()` | `int` | Rank by `order`; equal values get the same rank, and the rank after them skips ahead |
| `dense_rank()` | `int` | The same, with no rank skipped after equal values |
| `percent_rank()` | `float` | The rank as a share from 0 for the first row to 1 for the last |
| `ntile(n)` | `int` | Which of `n` groups of nearly equal size the row is in, from 1: `ntile(4)` gives quartiles |
| `lag(x)`, `lag(x, n)` | type of `x` (nullable) | The value `n` rows earlier |
| `lead(x)`, `lead(x, n)` | type of `x` (nullable) | The value `n` rows later |
| `diff(x)`, `diff(x, n)` | type of `x` (nullable), `duration?` for a moment | `x` less its value `n` rows earlier |
| `pct_change(x)`, `pct_change(x, n)` | `float?` | That change as a share of the earlier value: 0.25 is 25% up |
| `fill_forward(x)`, `fill_backward(x)` | type of `x` | `x`, or where it is null the last value before it, or the next one after it |
| `cumsum(x)` | type of `x` | The sum so far, of numbers or of durations |
| `cum_count()`, `cum_count(x)` | `int` | The number of rows so far, or of non-null values of `x` |
| `cum_min(x)`, `cum_max(x)` | type of `x` | The smallest and the largest value so far |
| `cum_mean(x)` | `float` | The mean of the values so far |
| `moving_avg(x, n)` | `float` | Average of the latest `n` rows |
| `moving_sum(x, n)` | type of `x` | Their sum |
| `moving_min(x, n)`, `moving_max(x, n)` | type of `x` | The smallest and the largest of them |
| `moving_stddev(x, n)` | `float?` | Their standard deviation, as `stddev` gives it |
| `moving_count(x, n)` | `int` | The number of non-null values of `x` in them |
| `moving_avg(x, over = t)`, `moving_sum(x, over = t)`, `moving_min(x, over = t)`, `moving_max(x, over = t)`, `moving_stddev(x, over = t)`, `moving_count(x, over = t)` | the same | The same of the rows of a length of time up to this one, such as `over = days(7)` |
| `moving_count(over = t)` | `int` | The number of rows in that time |
| any aggregate | same as the aggregate | Its value over the whole partition |

```biggo
type Visit = { day: date, site: string, visits: int? }
read_csv<Visit>("data/visits.csv")
  |> window(
    by = site,
    order = day,
    filled = fill_forward(visits),
    change = diff(visits),
    growth = round(pct_change(visits), 2),
    best = cum_max(visits),
    last2 = moving_sum(visits, 2),
    half = ntile(2),
  )
  |> print()
```

```text output
+------------+------+--------+--------+--------+--------+------+-------+------+
| day        | site | visits | filled | change | growth | best | last2 | half |
+------------+------+--------+--------+--------+--------+------+-------+------+
| 2026-01-01 | a    |     10 |     10 |   null |   null |   10 |    10 |    1 |
| 2026-01-02 | a    |     15 |     15 |      5 |   0.5  |   15 |    25 |    1 |
| 2026-01-03 | a    |   null |     15 |   null |   null |   15 |    15 |    2 |
| 2026-01-04 | a    |     20 |     20 |   null |   null |   20 |    20 |    2 |
| 2026-01-01 | b    |      7 |      7 |   null |   null |    7 |     7 |    1 |
| 2026-01-02 | b    |      7 |      7 |      0 |   0.0  |    7 |    14 |    1 |
| 2026-01-03 | b    |      3 |      3 |     -4 |  -0.57 |    7 |    10 |    2 |
+------------+------+--------+--------+--------+--------+------+-------+------+
```

- "So far" and "the latest `n` rows" follow the `order` of the window, and stop at the edges of
  the partition. Without an `order`, rows are taken in the order of the table.
- `over` goes by the first column of `order`, a `date` or a `datetime` that is never null. Details:
  [The last days](04-tables.md#the-last-days-over).
- Nulls are passed over: `cum_mean`, `moving_sum` and the others work on the values that are
  there, and give null only where there is none yet. `diff` and `pct_change` are null when either
  of the two values is null, and in the first rows of a partition.
- `pct_change` from zero is infinite, or "not a number" from zero to zero.
- The `n` of a function is written as a whole number, not computed.
- `fill_forward` leaves the first rows of a partition null when they have no value before them,
  and `fill_backward` the last rows. To fill both ends, use one on the result of the other.
- `ntile` puts the extra rows in the first groups: 5 rows in 2 groups are 3 and 2. Rows with
  equal values can land in different groups.

Details: [window](04-tables.md#window)

## Table operations

Each one takes a table as its first argument, so it works with `|>`, and returns a table (unless
noted).

| Operation | Result |
| --- | --- |
| `where(t, cond)` | Rows where `cond` is true |
| `select(t, a, b = expr, ...)` | Only the columns named or computed |
| `drop(t, a, ...)` | Every column except the ones named |
| `rename(t, new = old, ...)` | Renames columns |
| `derive(t, c = expr, ...)` | Adds or replaces columns |
| `sort(t, key, desc(key), asc(key), ...)` | Sorts rows; nulls go last, or first with `nulls = "first"` |
| `desc(key)`, `asc(key)` | Inside `sort`, and in the `order` of `window`: the key from largest to smallest, or from smallest to largest, which is what a key alone means |
| `take(t, n)` | The first `n` rows |
| `skip(t, n)` | Skips the first `n` rows |
| `tail(t, n)` | The last `n` rows |
| `sample(t, n)`, `sample(t, fraction = 0.1)` | `n` rows, or about a share of the rows, picked at random; `seed = 7` picks others |
| `distinct(t)`, `distinct(t, a, ...)` | Unique rows or values |
| `count_by(t, a, ...)` | The number of rows for each value of the columns, in a column `count`, the most frequent first |
| `drop_nulls(t)`, `drop_nulls(t, a, ...)` | Without the rows that have a null in any column, or in those named |
| `fill_nulls(t, a = value, ...)` | Nulls of the named columns replaced by a value |
| `group(t, a, k = expr, ...)` | A grouped table, to pass on to `agg` or `pivot` |
| `agg(t, name = aggregate, ...)`, `agg(t, name = aggregate, ..., totals = true)` | One row per group, and with `totals` one for each group of groups and one for all, whose group columns are null |
| `join(a, b, on = k, how = "inner")`, `join(a, b, on = [k, x == y])` | Matches rows of two tables, on a column of both, or on `x` of `a` and `y` of `b`; `how`: `inner` `left` `right` `full` `semi` `anti` |
| `join(a, b, on = k, expect = "one")` | Stops the program unless each row of `a` gives exactly one row |
| `join(a, b, on = k, asof = x >= y)` | The nearest row of `b`: for `>=` and `>` the last one whose `y` is not after `x`, for `<=` and `<` the first that is not before it |
| `join(a, b, how = "cross")` | Every row of `a` with every row of `b` |
| `window(t, by = k, order = k, name = fn, ...)` | Adds columns computed from neighboring rows |
| `union(a, b, ...)` | Appends the rows of several tables; columns go by name |
| `intersect(a, b)` | The distinct rows of `a` that are also rows of `b` |
| `except(a, b)` | The distinct rows of `a` that are not rows of `b` |
| `complete(t, a, b, ...)`, `complete(t, a = values, ...)` | The rows of `t`, and one for each combination of the values of the columns that it has no row for |
| `date_range(first, last)`, `date_range(first, last, every = "month")` | A table with a column `date`: the days from the first to the last. `every` is a unit or a duration; between two datetimes it gives moments |
| `pivot(t, column, [values], aggregate, others = "other")` | The values of `column` become columns. `others` names a column for the rows with any other value, or is `null` to leave them out; without it such a row stops the program |
| `unpivot(t, a, b, names = "name", values = "value")` | Columns become rows |
| `explode(t, column)`, `explode(t, column, sep)`, `explode(t, column, json = true)` | Splits a string that holds several values, or a JSON list, into several rows |
| `collect(t)` | Runs the query and keeps the result in memory |
| `count(t)` | Number of rows (`int`) |
| `scalar(t)` | The value of a table that has one column and one row, of the type of the column |
| `columns(t)` | The names of the columns (`list<string>`), known without running the query |

```biggo
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("data/sales.csv")
print(sales |> count_by(product))
print(sales |> drop_nulls(price) |> count(), sales |> fill_nulls(price = 0) |> agg(least = min(price)))
print(sales |> sort(price, nulls = "first") |> select(product, price) |> take(2))
print(sales |> sample(3) |> select(date, product), sales |> tail(1) |> select(date, product))
print(columns(sales), scalar(sales |> agg(total = sum(qty))))
print(date_range(@2026-01-01, @2026-02-14, every = "month"))
print(from_rows([{ shop: "a", size: 1 }, { shop: "b", size: 2 }]) |> complete(shop, size))
```

```text output
+---------+-------+
| product | count |
+---------+-------+
| widget  |     5 |
| gadget  |     3 |
| gizmo   |     2 |
+---------+-------+
9
+-------+
| least |
+-------+
|   0.0 |
+-------+
+---------+-------+
| product | price |
+---------+-------+
| gadget  |  null |
| widget  |   2.5 |
+---------+-------+
+------------+---------+
| date       | product |
+------------+---------+
| 2026-02-02 | gadget  |
| 2025-12-30 | widget  |
| 2026-03-15 | gizmo   |
+------------+---------+
+------------+---------+
| date       | product |
+------------+---------+
| 2026-03-15 | gizmo   |
+------------+---------+
["date", "region", "product", "qty", "price"] 45
+------------+
| date       |
+------------+
| 2026-01-01 |
| 2026-02-01 |
+------------+
+------+------+
| shop | size |
+------+------+
| a    |    1 |
| a    |    2 |
| b    |    1 |
| b    |    2 |
+------+------+
```

- `sample` picks the same rows every time, so a query gives one result. Each row gets a number
  from its position and the seed, scattered evenly by `hash`, and the rows with the smallest
  numbers are the sample. Give another `seed` for another sample. The rows come out in the order
  of the table. `sample(t, fraction = 0.1)` keeps each row with that chance, so the number of
  rows is only about a tenth.
- After `drop_nulls`, the columns it looked at are no longer nullable: `price * 2` needs no `??`. The
  same goes for `assert_no_nulls`, [below](#output-and-checks).
- `intersect` and `except` compare whole rows and take two nulls as equal, where `join` matches
  no null key. Their result has no repeated rows.
- `count_by(t, a)` is `t |> group(a) |> agg(count = count()) |> sort(desc(count))`. Values that
  are as frequent keep the order they first appeared in.
- A cross join of a table of 1,000 rows with another of 1,000 has a million rows: it is for
  small tables, such as every size with every color.

`desc` and `asc` are not functions. They are markers on the keys of `sort` and on the `order` of
`window`.

Details: [Working with tables](04-tables.md)

## Reading and writing data

| Function | Meaning |
| --- | --- |
| `read_csv<T>(path)`, `read_csv<T>(path, delimiter = d, encoding = e, header = false, skip = n, nulls = [...])` | A table from a CSV file, which can have another delimiter than `,`, another encoding than UTF-8, lines before its header or no header, and texts that mean null |
| `read_csv<T>(path, decimal = ",", date_format = "%d/%m/%Y", datetime_format = p, era = "buddhist")`, and so `read_json` and `read_excel` | Numbers and dates in the form in which the file has them |
| `read_csv<T>(path, on_error = "null")`, and so `read_json` and `read_excel` | A value that cannot be read becomes null, where its column can hold one, and a note at the end of the program says how many there are |
| `read_csv<T>(path, zone = "Asia/Bangkok")`, and so every other function that reads | Times with an offset from UTC, `2026-01-05T09:30:00+07:00`, are read as what the clocks of the zone show. Without `zone` they are an error |
| `read_parquet<T>(path)` | A table from a Parquet file |
| `read_json<T>(path)`, `read_json<T>(path, rows = "data")` | A table from a file of JSON objects: one per line, one array of them, or those in a list inside the objects of the file. The name of a column can be a path, as in `customer.name` |
| `read_csv<T>("-")`, `read_json<T>("-")`; `write_csv(t, "-")`, and so the other functions that write text | A table from standard input, and one to standard output |
| `read_csv<T>(pattern, file_name = "column")`, and so `read_json` and `read_parquet` | A table from every file that a pattern such as `"logs/*.csv"` matches; the column named takes the path of the file of each row |
| `read_excel<T>(path)`, `read_excel<T>(path, sheet = s, range = "B3:F200", skip = n, header = false, nulls = [...])` | A table from one sheet of an Excel workbook: the first sheet, or the one named, and all of it, or a block of its cells |
| `read_sql<T>(path, query)` | The result of a query on a SQLite database, or on a PostgreSQL or MySQL server when `path` is an address such as `"postgres://user:password@host/database"` or `"mysql://..."` |
| `write_csv(t, path)`, `write_csv(t, path, delimiter = d, encoding = e)` | Writes a table as CSV, packed if `path` ends in `.gz` or `.zst` |
| `write_parquet(t, path)` | Writes a table as Parquet |
| `write_json(t, path)` | Writes a table as JSON Lines, packed if `path` ends in `.gz` or `.zst` |
| `write_excel(t, path)`, `write_excel(t, path, sheet = s)` | Writes a table as an Excel workbook with one sheet, or as the sheet `s` of a workbook, whose other sheets stay |
| `write_sql(t, path, name)` | Writes a table to a SQLite database, or to a PostgreSQL or MySQL server, as the table named `name` |
| `write_csv(t, path, append = true)`, and so `write_json` and `write_sql` | Adds the rows to a file, or to a table of a database, all of them or none |
| `exists(path)` | Whether there is a file or a folder: a `bool` |
| `list_files(pattern)` | The paths of the files that a pattern such as `"logs/*.csv"` matches, in the order of their names: a `list<string>` |
| `read_text(path)`, `read_text(path, encoding = e)` | All of a file as one `string` |
| `write_text(s, path)`, `write_text(s, path, encoding = e, append = true)` | Writes a text as a file, or adds it to the end of one |

`T` is the row type, such as `{ id: int, name: string? }`. Details: [Data sources](05-data-sources.md)

## Lists and maps

| Function | Returns | Meaning |
| --- | --- | --- |
| `len(x)` | `int` | Number of elements in a list, or number of keys in a map |
| `range(n)` | `list<int>` | `0` to `n − 1` |
| `range(a, b)` | `list<int>` | `a` to `b − 1` |
| `map(xs, f)` | `list<U>` | `f(x)` for each element |
| `filter(xs, f)` | `list<T>` | The elements for which `f(x)` is `true` |
| `fold(xs, start, f)` | type of `start` | Accumulates a value with `f(acc, x)` |
| `each(xs, f)` | — | Calls `f(x)` on each element in turn; returns no value |
| `any(xs, f)`, `all(xs, f)` | `bool` | Whether `f(x)` is true for some element, and for every element |
| `find(xs, f)` | `T?` | The first element for which `f(x)` is true, or null |
| `count(xs, f)` | `int` | How many elements `f(x)` is true for; `len(xs)` counts them all |
| `sort(xs)`, `sort(xs, desc = true)` | `list<T>` | A sorted copy, smallest first, or largest first; nulls go last |
| `sort_by(xs, f)` | `list<T>` | A copy sorted by what `f(x)` gives for each element |
| `reverse(xs)` | `list<T>` | The elements in the opposite order |
| `distinct(xs)` | `list<T>` | Without repeats; the first of each is kept, in its place |
| `sum(xs)`, `mean(xs)` | type of the elements, `float?` | The sum, and the mean, of the numbers; nulls are left out |
| `min(xs)`, `max(xs)` | `T?` | The smallest and the largest element, or null for a list with none |
| `contains(xs, x)` | `bool` | Whether an element equals `x` |
| `index_of(xs, x)` | `int?` | The position of the first element equal to `x`, or null |
| `first(xs)`, `last(xs)` | `T?` | The first and the last element, or null for an empty list |
| `take(xs, n)`, `skip(xs, n)` | `list<T>` | The first `n` elements, and the rest |
| `slice(xs, start, length)` | `list<T>` | `length` elements from position `start`; a negative `start` counts from the end |
| `flatten(xss)` | `list<T>` | A list of lists as one list |
| `join(xs, separator)` | `string` | A list of strings as one string, with the separator between them |
| `split(s, separator)` | `list<string>` | The pieces of the string `s` between its separators; an empty separator splits nothing |
| `keys(m)` | `list<K>` | The keys, in the order they were inserted |
| `values(m)` | `list<V>` | The values, in the same order |
| `put(m, k, v)` | `map<K, V>` | A new map in which `k` has the value `v` |
| `has_key(m, k)` | `bool` | The map has the key `k` |
| `remove(m, k)` | `map<K, V>` | A new map without the key `k` |
| `merge(a, b)` | `map<K, V>` | The entries of both maps; where both have a key, the value is that of `b` |
| `entries(m)` | `list<{key: K, value: V}>` | The entries as records, in the order they were inserted |
| `xs[i]`, `m[k]`, `xs + ys` | | (operators) Indexing and list concatenation. The key of a map can be a column |
| `to_rows(t)` | `list<{...}>` | The rows of a table as a list of records |
| `from_rows(xs)`, `from_rows<T>(xs)` | table | A table from a list of records |

```biggo
let m = { "a": 1, "b": 2 }
print(len([1, 2, 3]), len(m), range(3), range(2, 5))
print(map([1, 2], fn(x) { x * 10 }), filter([1, 2, 3], fn(x) { x != 2 }))
print(fold(["a", "b"], "", fn(s, x) { s + x }), keys(m), values(m))
print(put(m, "c", 3), has_key(m, "c"), m["a"], m["zz"])
print(to_rows(from_rows([{ id: 1 }, { id: 2 }])))
```

```text output
3 2 [0, 1, 2] [2, 3, 4]
[10, 20] [1, 3]
ab ["a", "b"] [1, 2]
{"a": 1, "b": 2, "c": 3} false 1 null
[{id: 1}, {id: 2}]
```

```biggo
let scores = [72, 95, 58, 95, 81]
print(sort(scores), sort(scores, desc = true), distinct(scores), reverse(scores))
print(sum(scores), mean(scores), min(scores), max(scores), first(scores), slice(scores, 1, 3))
print(contains(scores, 58), index_of(scores, 95), any(scores, fn(s) { s < 60 }), find(scores, fn(s) { s > 80 }))
print(sort_by(["pear", "fig", "apple"], fn(word) { length(word) }), join(["a", "b", "c"], "-"))

let prices = { "tea": 1.5, "milk": 2.0 }
print(remove(prices, "tea"), merge(prices, { "milk": 2.5, "rice": 9.0 }), entries(prices))
print(split("b,c,a,b", ",") |> distinct() |> sort() |> join("|"))
```

```text output
[58, 72, 81, 95, 95] [95, 95, 81, 72, 58] [72, 95, 58, 81] [81, 95, 58, 95, 72]
401 80.2 58 95 72 [95, 58, 95]
true 1 true 95
["fig", "pear", "apple"] a-b-c
{"milk": 2.0} {"tea": 1.5, "milk": 2.5, "rice": 9.0} [{key: "tea", value: 1.5}, {key: "milk", value: 2.0}]
a|b|c
```

- `sort`, `distinct`, `take`, `skip`, `join`, `sum`, `min`, `max`, `mean`, `count`, `first`, `last`,
  `any`, `all`, `contains`, `index_of` and `reverse` are also names of table operations, aggregates and
  string functions. Which one a call means shows in its first argument: on a list it is the
  function of this table.
- Lists are not changed: every function gives a new list.
- Sorting, `min`, `max`, `distinct`, `contains` and `index_of` work on numbers, strings, truth
  values, dates and times, compared as [`==` and `<` compare them](03-types.md#comparison-and-equality).
  For a list of records, give `sort_by` a function that picks what to sort by. A sort keeps the
  order of elements that compare equal.
- `sum` of an empty list is 0, and it stops the program if a sum of ints does not fit. `mean`,
  `min` and `max` of an empty list are null.
- Positions count from 0. `take`, `skip` and `slice` give what there is when the list is shorter,
  where `xs[i]` stops the program for a position that is not there.

Details: [list](02-language.md#list), [map](02-language.md#map),
[tables and lists of records](04-tables.md#tables-and-lists-of-records)

## Program arguments

| Function | Returns | Meaning |
| --- | --- | --- |
| `args()` | `list<string>` | The arguments that follow the program on the command line: `biggo run report.bgo 2026-01 north` gives `["2026-01", "north"]`. The list is empty when there are none |
| `env(name)` | `string?` | The value of an environment variable, or null if it is not set |

```biggo
let folder = env("REPORT_FOLDER") ?? "data"
print(folder, is_null(env("REPORT_FOLDER")))
```

```text output
data true
```

- `env` is for what belongs to the machine and not to the program: a folder that differs
  between a laptop and a server, or a password, which should not be written in a file that is
  shared. `??` gives the value to use when the variable is not set.
- A variable that is set to nothing is the empty string, not null.

Details: [biggo run](07-tools.md#biggo-run)

## Summaries and statistics

| Function | Returns | Meaning |
| --- | --- | --- |
| `describe(t)` | table | Summary statistics for every column |
| `histogram(t, column)`, `histogram(t, column, bins = n)` | table | Number of values in each interval |
| `linreg(t, y, x)` | `{ slope, intercept, r2 }` | Linear regression line of `y` on `x` |

Details: [statistics](04-tables.md#statistics)

## Output and checks

| Function | Meaning |
| --- | --- |
| `print(a, b, ...)`, `print(t, rows = n)` | Prints the values separated by spaces, then a newline; a table is run and its first 50 rows are printed, or its first `n`. On a terminal, a wide table is made to fit |
| `print(..., decimals = n)` | Prints with `n` digits after the point in every `float` and `decimal`, from 0 to 15 |
| `to_markdown(t)`, `to_html(t)` | The whole table as the text of a Markdown table, or of an HTML `<table>`. They take `decimals = n` too |
| `write_markdown(t, path)`, `write_html(t, path)` | Writes the whole table as a Markdown file, or as a page that a browser opens. They take `decimals = n` too |
| `explain(t)` | Prints the query's plan, both before and after it is optimized, without running it |
| `fail(message)` | Stops the program with the message as its error. It can be written where a value of any type is wanted |
| `assert(cond)`, `assert(cond, message)` | Stops the program with an error if `cond` is not `true` |
| `assert_eq(a, b)` | Stops the program if the two values are not equal; it can compare lists, records, maps and tables |
| `assert_unique(t)`, `assert_unique(t, a, ...)` | The table as it is. Stops the program if two rows are the same, or have the same values in the columns named |
| `assert_no_nulls(t)`, `assert_no_nulls(t, a, ...)` | The table as it is, with these columns no longer nullable. Stops the program if one of them has a null |

```biggo
print("total:", 42, [1, 2], { ok: true })
assert(1 + 1 == 2, "arithmetic is broken")
assert_eq(map([1, 2], fn(n) { n * 2 }), [2, 4])
assert_eq(from_rows([{ id: 1 }]) |> derive(twice = id * 2), from_rows([{ id: 1, twice: 2 }]))
from_rows([{ id: 1, name: "Ann" }, { id: 2, name: "Bob" }]) |> assert_unique(id) |> assert_no_nulls()
explain(from_rows([{ id: 1 }, { id: 2 }]) |> where(id > 1) |> select(id))
```

```text output
total: 42 [1, 2] {ok: true}
plan:
  Project: id
    Filter: id > 1
      Table: 2 rows
optimized plan:
  Filter: id > 1
    Table: 2 rows
```

In a table, a character that cannot be seen shows as it is written in a program: a line break as
`\n`. Outside of tables, `print` shows strings and dates bare when they are top-level values, and as literals
(with `"` or `@`) when they are inside a list, record or map. Details of `assert`:
[biggo test](07-tools.md#biggo-test)

`fail` is for a function that is given something it cannot work with. Since it never gives a
value, it fits in a branch of an `if` or a `match`, or after `??` (as in
`env("TOKEN") ?? fail("TOKEN is not set")`), whatever type the other branch has:

```biggo error
fn rate(code: string) -> float {
  match code {
    "std" => 0.07
    "zero" => 0.0
    _ => fail("there is no tax rate `" + code + "`")
  }
}

let folder = env("REPORT_FOLDER") ?? "data"
print(rate("std"), folder)
print(rate("reduced"))
```

```text output
0.07 data
error: there is no tax rate `reduced`
 --> example.bgo:5:10
  |
5 |     _ => fail("there is no tax rate `" + code + "`")
  |          ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

`fail` cannot be used in an expression over columns, where it would stop the program before any
row is read. To stop on bad data in a table, use `assert_unique` or `assert_no_nulls`
([Checking a table](04-tables.md#checking-a-table)), or count the bad rows and `assert` on the count:
`assert(count(orders |> where(qty < 0)) == 0, "an order has a negative quantity")`.

A result that goes into a document, a chat message or a page:

```biggo
let totals = from_rows([
  { branch: "north", units: 21, share: 0.467 },
  { branch: "south", units: 17, share: 0.378 },
  { branch: "east", units: 7, share: 0.155 },
])
print(totals, rows = 2)
print(totals |> derive(per_day = units / 31), decimals = 2)
print(to_markdown(totals |> derive(share = format_percent(share, 1))))
write_html(totals, "out/totals.html")
```

```text output
+--------+-------+-------+
| branch | units | share |
+--------+-------+-------+
| north  |    21 | 0.467 |
| south  |    17 | 0.378 |
+--------+-------+-------+
... 2 of 3 rows are shown
+--------+-------+-------+---------+
| branch | units | share | per_day |
+--------+-------+-------+---------+
| north  |    21 |  0.47 |    0.68 |
| south  |    17 |  0.38 |    0.55 |
| east   |     7 |  0.16 |    0.23 |
+--------+-------+-------+---------+
| branch | units | share |
| --- | ---: | --- |
| north | 21 | 46.7% |
| south | 17 | 37.8% |
| east | 7 | 15.5% |
```

- `print` stops at 50 rows so that a large table does not flood a terminal; `rows` sets another
  number. `to_markdown`, `to_html` and the two that write files take every row: cut the table
  with `take` first if it is long.
- In Markdown and HTML a null is an empty cell, columns of numbers are set to the right, and the
  characters that would break the table (`|`, a line break, `<`, `&`) are escaped.
- `to_html` gives the `<table>` alone, to put inside a page of your own; cells of numbers have
  the class `n`. `write_html` writes a whole page with a plain style, titled with the name of
  the file.
- `decimals` changes how numbers are shown and not what they are: they are rounded as `round` does
  it, halves away from zero, when they are printed. Whole numbers stay as they are, and so do
  numbers inside of strings.
- For a separator between thousands, or a percent sign, format the numbers of a column into text
  first, with `format_number` or `format_percent`.

## Keywords and operators

These are not functions, but the words and signs of the language itself. They are listed here so
that `biggo help match` and `biggo help '??'` find them.

| Form | Meaning |
| --- | --- |
| `let name = value`, `let name: int = value` | Gives a value a [name](02-language.md#variables) |
| `fn name(x: int) -> int { ... }` | Declares a [function](02-language.md#functions) |
| `fn name<T>(xs: list<T>) -> T { ... }` | Declares one [for values of any type](02-language.md#functions-for-values-of-any-type). `name<int>(xs)` says which, where the arguments do not |
| `fn(x) { ... }` | A function without a name, to pass to [another one](02-language.md#lambda-and-functions-as-values) |
| `type Name = { column: type, ... }` | Names a [record type](03-types.md), such as that of the rows of a file |
| `{ ...record, field: value }` | A [record](02-language.md#record) made from another one, with the fields that are written out new or replaced |
| `import "file.bgo"` | Brings in the functions, variables and types of [another file](02-language.md#import) |
| `import "file.bgo" as name` | Brings them in under a [name for the file](02-language.md#a-name-for-the-file), as in `name.total(x)` and `name.Sale` |
| `if condition { a } else { b }` | `a` or `b`, by a [condition](02-language.md#if). It works on columns too |
| `match value { 1 \| 2 => a, 3 to 9 => b, > 99 => c, n if n % 2 == 0 => d, _ => e }` | The arm of the first [pattern](02-language.md#match) that the value fits: a value, a range, a comparison, a name with or without a condition, or the fields of a [record](02-language.md#records-in-patterns). It works on columns too |
| `true`, `false`, `null` | The truth values, and a [value that is missing](02-language.md#null) |
| `f"{x} of {y}"` | A [string with values](02-language.md#strings) in it. A brace of the text is written twice: `{{` |
| `r"\d+"` | A [raw string](02-language.md#strings): a backslash is only a backslash |
| `"""`, `f"""`, `r"""` | Open and close a [string of several lines](02-language.md#strings). With the `f` it has values in it, and with the `r` a backslash is only a backslash |
| `a and b`, `a or b`, `not a` | Whether both, one or none of the conditions hold |
| `x in list`, `x not in list` | Whether a list has the value |
| `a == b`, `a != b`, `a < b`, `a <= b`, `a > b`, `a >= b` | Comparisons. Compared with null, a value gives null: use `is_null(x)` |
| `a ?? b` | `a` if it is not null, otherwise `b` |
| `a + b`, `a - b`, `a * b`, `a / b`, `a % b` | Arithmetic. `/` gives a fraction and `%` the remainder; `+` also joins strings and lists |
| `x \|> f(y)` | `f(x, y)`: passes a value on to the next [step](02-language.md#pipeline) |

The order in which operators bind is in [Operators](02-language.md#operators).
