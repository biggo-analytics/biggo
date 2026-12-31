# Working with tables

The table is the main data type in biggo. This page covers every table operation, and
[Built-in functions](06-builtins.md) lists them with all of their arguments.
All examples on this page use this `sales` table (the file [`data/sales.csv`](data/sales.csv)):

```biggo prelude
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
let sales = read_csv<Sale>("data/sales.csv")
```

```biggo
print(sales)
```

```text output
+------------+--------+---------+-----+-------+
| date       | region | product | qty | price |
+------------+--------+---------+-----+-------+
| 2026-01-05 | north  | widget  |  10 |   2.5 |
| 2026-01-17 | north  | gadget  |   3 |  10.0 |
| 2026-01-20 | south  | widget  |   0 |   2.5 |
| 2026-02-02 | south  | gadget  |   5 |  null |
| 2026-02-14 | north  | widget  |   7 |   2.5 |
| 2026-02-20 | east   | gizmo   |   2 |  99.9 |
| 2025-12-30 | east   | widget  |   4 |   2.5 |
| 2026-03-01 | south  | widget  |  12 |   2.5 |
| 2026-03-09 | east   | gadget  |   1 |  10.0 |
| 2026-03-15 | north  | gizmo   |   1 | 100.0 |
+------------+--------+---------+-----+-------+
```

## A table is a query that has not run yet

`read_csv` does not read the file, and `where` does not filter anything right away. Each operation
only *extends the plan*. A variable that holds a table therefore holds a plan, not data. The plan
runs when the program needs an actual result, that is, when you call:

| Function | What it does |
| --- | --- |
| `print(t)` | Runs the plan and prints the first 50 rows |
| `write_csv` `write_parquet` `write_json` `write_excel` `write_sql` | Runs the plan and writes the whole result |
| `write_markdown` `write_html` `to_markdown` `to_html` | Run the plan and give the whole result as a table for a document or a page |
| `count(t)` | Runs the plan and gives the number of rows (`int`) |
| `collect(t)` | Runs the plan and keeps the result in memory, giving a new table |
| `to_rows(t)` | Runs the plan and gives a `list` of records |
| `scalar(t)` | Runs the plan and gives the value of a table that has one column and one row |
| `describe(t)` `histogram(t, ...)` `linreg(t, ...)` | Run the plan to compute statistics |
| `assert_eq(t1, t2)` | Runs both tables and compares them |
| `assert_unique(t, ...)` `assert_no_nulls(t, ...)` | Run what they need of the plan to [check it](#checking-a-table), and give the table back |

Before a plan runs, the whole plan is optimized: it filters as early as possible, reads only the
columns that are used, and stops reading once it has enough rows. You can see this with `explain(t)`
or the `biggo explain` command.

```biggo explain
sales
  |> derive(revenue = qty * (price ?? 0.0))
  |> where(region == "north")
  |> select(product, revenue)
  |> take(2)
  |> print()
```

```text output
plan:
  Limit: take 2
    Project: product, revenue
      Filter: region == "north"
        Project: date, region, product, qty, price, revenue = float(qty) * (price ?? 0.0)
          Scan csv "data/sales.csv": date, region, product, qty, price
optimized plan:
  Project: product, revenue = float(qty) * (price ?? 0.0)
    Limit: take 2
      Scan csv "data/sales.csv": product, qty, price where region == "north" limit 2
```

One consequence is that **a table used twice is computed twice**. If an intermediate table is
expensive to compute and is used in several places, `collect` it first:

```biggo
let large = collect(sales |> where(qty > 5))      // the file is read once, here
print(count(large), large |> agg(units = sum(qty)))
```

```text output
3
+-------+
| units |
+-------+
|    29 |
+-------+
```

`collect` keeps every column that its table has, whether or not something later reads it: of a wide
table, `select` the columns that you need before you collect it.

## Column expressions

Inside the arguments of operations such as `where`, `derive`, and `agg`, you can use column names
like variables. An expression like this is computed *a whole column at a time* by the engine, not
row by row by the interpreter. What you can use in a column expression:

- Column names, literals, and values from the program (variables, function results)
- All operators: arithmetic, comparison, `and`, `or`, `not`, `??`
- `if ... else ...` (the `else` is required) and `match`
- Built-in functions that work on scalar values: `round`, `upper`, `year`, `to_int`, `is_null`, and so on
  ([full list](06-builtins.md#scalar-functions))

```biggo
let min_qty = 4                                   // a value from the program can be used in an expression
fn tax_rate() -> float { 0.07 }

sales
  |> where(qty >= min_qty and region != "east")
  |> derive(
    revenue = qty * (price ?? 0.0),
    label = upper(region) + "-" + product,
    size = match qty { 4 | 5 => "small", _ => "large" },
  )
  |> derive(taxed = round(revenue * (1 + tax_rate()), 2))   // a column you just created can be used
  |> select(date, label, size, revenue, taxed)
  |> print()
```

```text output
+------------+--------------+-------+---------+-------+
| date       | label        | size  | revenue | taxed |
+------------+--------------+-------+---------+-------+
| 2026-01-05 | NORTH-widget | large |    25.0 | 26.75 |
| 2026-02-02 | SOUTH-gadget | small |     0.0 |  0.0  |
| 2026-02-14 | NORTH-widget | large |    17.5 | 18.73 |
| 2026-03-01 | SOUTH-widget | large |    30.0 | 32.1  |
+------------+--------------+-------+---------+-------+
```

A part of an expression that does not touch any column (such as `1 + tax_rate()`) is computed
**once**, when the plan is built, and its value is embedded in the plan. It is not called again for
every row.

### Your own functions on columns

A function you declare with `fn` can be called on columns, like a built-in one:

```biggo
fn revenue(qty: int, price: float?) -> float {
  to_float(qty) * (price ?? 0.0)
}

fn size(qty: int) -> string {
  if qty >= 10 { "large" } else if qty >= 5 { "medium" } else { "small" }
}

print(
  sales
    |> group(order = size(qty))
    |> agg(orders = count(), revenue = sum(revenue(qty, price)))
    |> sort(desc(revenue)),
)
print(revenue(3, 2.5), size(3))
```

```text output
+--------+--------+---------+
| order  | orders | revenue |
+--------+--------+---------+
| small  |      6 |   349.8 |
| large  |      2 |    55.0 |
| medium |      2 |    17.5 |
+--------+--------+---------+
7.5 small
```

Such a call costs nothing at run time. The engine does not call the function once per row:
before the query runs, the call is replaced by the body of the function, with the columns in
place of its parameters, and the result is computed a whole column at a time. A variable of the
function is worked out once for each row, in however many places the body reads it. `biggo explain`
shows the query with the body written out. The same function still works on single values,
as in the last line.

For this to be possible, the function must be one whose body is a formula of its parameters:

- It is declared with `fn` at the top of a file, above the query that uses it (or in a file
  that is imported).
- Its body uses operators, `if` with `else`, `match`, built-in functions of values, variables
  of its own (`let`), and other functions of this kind.
- It does not call itself, print, or build lists, records or maps from its parameters.

```biggo error
fn first_word(s: string) -> string { split(s, " ")[0] }
print(sales |> derive(short = first_word(product)))
```

```text output
error: `first_word` cannot be used on a column: in its body, a column cannot be used in this kind of expression; on a column a function can use operators, `if` with `else`, `match` and built-in functions of values
 --> example.bgo:2:42
  |
2 | print(sales |> derive(short = first_word(product)))
  |                                          ^^^^^^^
```

(Here `split_part(s, " ", 0)` does the same on a column.) An argument that is not a column,
such as a threshold held in a variable, is passed as usual.

Other rules worth knowing:

- A variable and a column with the same name is a compile error
  (`is both a column of this table and a variable`). Rename the variable.
- null works the same way as it does outside tables: `price > 50` gives null for a row where `price` is null
- A column whose name contains a space or matches a keyword is wrapped in backticks: `` `order date` ``
- An expression that can fail at run time (such as `%` by zero) is computed only for the rows that
  actually need it: `if n != 0 { 10 % n } else { 0 }` is always safe, and so is
  `where(n != 0) |> derive(rest = 10 % n)`, as no step sees a row that an earlier one has dropped.
  What nobody sees may not be computed at all: a column that is never used, or the rows after the
  first ten of a `take(10)`, do not stop a program

## Selecting rows

```biggo
// where: keeps the rows where the condition is true (rows where the condition is null are dropped)
print(sales |> where(price > 50) |> select(product, price))
print(sales |> where(is_null(price)))

// take / skip: the first n rows / skip the first n rows
print(sales |> sort(desc(qty)) |> skip(1) |> take(2) |> select(product, qty))

// distinct: removes duplicate rows, by the whole row or only by the given columns
print(sales |> distinct(region))
print(sales |> select(region, product) |> distinct() |> count())

// tail: the last n rows; sample: some rows picked at random, the same ones every time
print(sales |> tail(2) |> select(date, product), sales |> sample(4) |> count())
// drop_nulls: without the rows that have no value in the given columns
print(sales |> drop_nulls(price) |> count())
```

```text output
+---------+-------+
| product | price |
+---------+-------+
| gizmo   |  99.9 |
| gizmo   | 100.0 |
+---------+-------+
+------------+--------+---------+-----+-------+
| date       | region | product | qty | price |
+------------+--------+---------+-----+-------+
| 2026-02-02 | south  | gadget  |   5 |  null |
+------------+--------+---------+-----+-------+
+---------+-----+
| product | qty |
+---------+-----+
| widget  |  10 |
| widget  |   7 |
+---------+-----+
+--------+
| region |
+--------+
| north  |
| south  |
| east   |
+--------+
8
+------------+---------+
| date       | product |
+------------+---------+
| 2026-03-09 | gadget  |
| 2026-03-15 | gizmo   |
+------------+---------+
4
9
```

| Operation | Result |
| --- | --- |
| `where(cond)` | Rows where `cond` is `true`; `cond` is `bool` or `bool?` |
| `take(n)` | The first `n` rows |
| `skip(n)` | Every row except the first `n` |
| `tail(n)` | The last `n` rows |
| `sample(n)`, `sample(fraction = 0.1)` | `n` rows, or about a share of them, picked at random; `seed = 7` picks others |
| `distinct()` | The unique rows, in order of first appearance |
| `distinct(a, b)` | The unique values of columns `a`, `b` (the result has only the given columns) |
| `drop_nulls()`, `drop_nulls(a, b)` | Without the rows that have a null in any column, or in columns `a`, `b`, which are no longer nullable after it |

The `n` of `take`, `skip`, `tail` and `sample` can be a program expression (`take(limit * 2)`), but it
must not be negative.

## Selecting and creating columns

```biggo
print(sales |> select(product, qty) |> take(2))
// select can create new columns with name = expression
print(sales |> select(product, year = year(date), total = qty * (price ?? 0.0)) |> take(2))
print(sales |> drop(date, price) |> rename(quantity = qty, area = region) |> take(2))
// derive adds a column, or replaces the column that has the same name
print(sales |> derive(qty = qty * 10, big = qty >= 5) |> take(2))
```

```text output
+---------+-----+
| product | qty |
+---------+-----+
| widget  |  10 |
| gadget  |   3 |
+---------+-----+
+---------+------+-------+
| product | year | total |
+---------+------+-------+
| widget  | 2026 |  25.0 |
| gadget  | 2026 |  30.0 |
+---------+------+-------+
+-------+---------+----------+
| area  | product | quantity |
+-------+---------+----------+
| north | widget  |       10 |
| north | gadget  |        3 |
+-------+---------+----------+
+------------+--------+---------+-----+-------+------+
| date       | region | product | qty | price | big  |
+------------+--------+---------+-----+-------+------+
| 2026-01-05 | north  | widget  | 100 |   2.5 | true |
| 2026-01-17 | north  | gadget  |  30 |  10.0 | true |
+------------+--------+---------+-----+-------+------+
```

| Operation | Result |
| --- | --- |
| `select(a, b, c = expr)` | Only the given columns, in the order written |
| `drop(a, b)` | Every column except the given ones |
| `rename(new = old)` | Renames the column; its position stays the same |
| `derive(c = expr)` | Every existing column, plus the new columns at the end; a name that matches an existing column replaces it |
| `fill_nulls(c = value)` | Every column, with `value` in place of the nulls of `c`, which is no longer nullable |

`columns(t)` gives the names of the columns as a list, without running the query.

Within a single `derive`, a later column can use a column declared before it. In the example above,
`big = qty >= 5` sees the `qty` that has already been multiplied by 10.

### Labels for codes and ranges

`recode` looks a value up in a map, and `cut` gives the range that a number falls in:

```biggo
let areas = { "north": "N", "south": "S" }

sales
  |> select(
    region,
    area = recode(region, areas),              // null for a region that the map does not have
    kept = recode(region, areas, region),      // or a default, here the region itself
    qty,
    range = cut(qty, [0, 5, 10]),
    size = cut(qty, [0, 5, 10], ["small", "medium", "large"]),
  )
  |> take(6)
  |> print()
```

```text output
+--------+------+------+-----+------------+--------+
| region | area | kept | qty | range      | size   |
+--------+------+------+-----+------------+--------+
| north  | N    | N    |  10 | 10 or more | large  |
| north  | N    | N    |   3 | 0 to 4     | small  |
| south  | S    | S    |   0 | 0 to 4     | small  |
| south  | S    | S    |   5 | 5 to 9     | medium |
| north  | N    | N    |   7 | 5 to 9     | medium |
| east   | null | east |   2 | 0 to 4     | small  |
+--------+------+------+-----+------------+--------+
```

The map and the edges are ordinary values. They can come from another table: this reads the names of
the products from one that has them.

```biggo
let names = from_rows([
  { code: "widget", name: "Widget, blue" },
  { code: "gizmo", name: "Gizmo (new)" },
])
let none: map<string, string> = {}
let by_code = fold(to_rows(names), none, fn(all, row) { put(all, row.code, row.name) })
print(sales |> derive(name = by_code[product]) |> count_by(product, name))
```

```text output
+---------+--------------+-------+
| product | name         | count |
+---------+--------------+-------+
| widget  | Widget, blue |     5 |
| gadget  | null         |     3 |
| gizmo   | Gizmo (new)  |     2 |
+---------+--------------+-------+
```

For a table with many codes, or with more than one column to look up, a [join](#join) is the better
way.

Ranges are strings, so `sort(range)` would put `"10 or more"` before `"5 to 9"`. The smallest number
of each range has them in their order:

```biggo
sales
  |> group(range = cut(qty, [0, 5, 10]))
  |> agg(orders = count(), units = sum(qty), from = min(qty))
  |> sort(from)
  |> drop(from)
  |> print()
```

```text output
+------------+--------+-------+
| range      | orders | units |
+------------+--------+-------+
| 0 to 4     |      6 |    11 |
| 5 to 9     |      2 |    12 |
| 10 or more |      2 |    22 |
+------------+--------+-------+
```

## Sorting

```biggo
print(sales |> sort(region, desc(qty)) |> select(region, product, qty) |> take(5))
print(sales |> sort(desc(price), product) |> select(product, price) |> skip(7))
```

```text output
+--------+---------+-----+
| region | product | qty |
+--------+---------+-----+
| east   | widget  |   4 |
| east   | gizmo   |   2 |
| east   | gadget  |   1 |
| north  | widget  |  10 |
| north  | widget  |   7 |
+--------+---------+-----+
+---------+-------+
| product | price |
+---------+-------+
| widget  |   2.5 |
| widget  |   2.5 |
| gadget  |  null |
+---------+-------+
```

- `sort(a, b)` sorts by `a` first, then looks at `b` when the values are equal. The default is ascending.
- `desc(x)` reverses the order to descending, and `asc(x)` lets you state ascending explicitly
- A key can be an expression: `sort(desc(qty * price))`
- **null comes last**, with both `asc` and `desc`, unless `nulls = "first"` puts it first:
  `sort(price, nulls = "first")`
- Rows with equal keys keep their original order (stable sort)
- `sort` followed by `take(n)` is combined into a top-n: the whole table does not have to be sorted

## Summarizing by group: group and agg

`group(...)` splits the rows into groups by the values of columns, then `agg(...)` reduces each group to one row.

```biggo
sales
  |> group(region)
  |> agg(
    orders = count(),            // number of rows
    priced = count(price),       // number of non-null values
    units = sum(qty),
    avg_qty = mean(qty),
    high = max(price),
    products = count_distinct(product),
  )
  |> sort(region)
  |> print()
```

```text output
+--------+--------+--------+-------+--------------------+-------+----------+
| region | orders | priced | units |            avg_qty |  high | products |
+--------+--------+--------+-------+--------------------+-------+----------+
| east   |      3 |      3 |     7 | 2.3333333333333335 |  99.9 |        3 |
| north  |      4 |      4 |    21 | 5.25               | 100.0 |        3 |
| south  |      3 |      2 |    17 | 5.666666666666667  |   2.5 |        2 |
+--------+--------+--------+-------+--------------------+-------+----------+
```

The available aggregates:

| Function | Result | Accepts |
| --- | --- | --- |
| `count()` | Number of rows in the group | — |
| `count(x)` | Number of non-null values | Any type |
| `count_distinct(x)` | Number of distinct values (null is not counted) | Any type |
| `sum(x)` | Sum | Numbers, `duration` |
| `mean(x)` | Mean (`float`) | Numbers |
| `median(x)` | Median (`float`) | Numbers |
| `quantile(x, 0.9)` | The value 90% of the way from the smallest to the largest (`float`) | Numbers |
| `stddev(x)` `variance(x)` | Standard deviation and variance of a sample (divide by n−1) | Numbers |
| `stddev_pop(x)` `variance_pop(x)` | The same of a whole population (divide by n) | Numbers |
| `product(x)` | All the values multiplied (`float`) | Numbers |
| `weighted_mean(x, weight)` | Mean in which each value counts as much as its weight (`float`) | Numbers |
| `min(x)` `max(x)` | Smallest/largest value | Any type except `bool` |
| `arg_min(x, by)` `arg_max(x, by)` | Value of `x` in the row where `by` is smallest/largest | Any type, by any type except `bool` |
| `mode(x)` | The value that occurs most often; of several such, the smallest | Any type |
| `first(x)` `last(x)` | Value of the first/last row of the group | Any type |
| `count_if(cond)` | Number of rows where the condition is true | `bool` |
| `any(cond)` `all(cond)` | Whether the condition is true in some row, or in every row | `bool` |
| `count_null(x)` | Number of nulls | Any type |
| `string_agg(x, ", ")` | The values joined, in the order of the rows, with the separator between them | `string` |
| `corr(y, x)` `cov(y, x)` | Correlation, covariance | Numbers |
| `slope(y, x)` `intercept(y, x)` | Linear regression line | Numbers |

Every aggregate skips null (except `count()`, which counts rows, and `count_null(x)`). When there are
no values to aggregate at all, `count` gives `0` and the others give null, except for `sum` of a
non-nullable column on an empty table, which gives `0`.

`count_by(a)` is short for the most frequent question, how many rows there are of each value:
`sales |> count_by(product)` has the products with their numbers of rows in a column `count`, the most
frequent first.

The argument of an aggregate can be an expression, and the result of an aggregate can be used in further computation:

```biggo
sales
  |> group(month = month(date), large = qty >= 5)      // group keys can be computed
  |> agg(
    per_order = sum(qty) / count(),
    revenue = round(sum(qty * (price ?? 0.0)), 1),
  )
  |> sort(month, large)
  |> print()
```

```text output
+-------+-------+-----------+---------+
| month | large | per_order | revenue |
+-------+-------+-----------+---------+
|     1 | false |       1.5 |    30.0 |
|     1 | true  |      10.0 |    25.0 |
|     2 | false |       2.0 |   199.8 |
|     2 | true  |       6.0 |    17.5 |
|     3 | false |       1.0 |   110.0 |
|     3 | true  |      12.0 |    30.0 |
|    12 | false |       4.0 |    10.0 |
+-------+-------+-----------+---------+
```

`agg` without `group` aggregates the whole table into a single row (you always get one row, even when the table is empty):

```biggo
print(sales |> agg(rows = count(), total = sum(qty), best = max(price)))
print(sales |> where(qty > 1000) |> agg(rows = count(), total = sum(qty), best = max(price)))
```

```text output
+------+-------+-------+
| rows | total |  best |
+------+-------+-------+
|   10 |    45 | 100.0 |
+------+-------+-------+
+------+-------+------+
| rows | total | best |
+------+-------+------+
|    0 |     0 | null |
+------+-------+------+
```

Rules of `agg`:

- Every argument must be `name = expression`, and the expression must be an aggregate
  or be computed from aggregates and the group's columns
- A column that is not a group key must be inside an aggregate: `agg(x = qty)` is an error
- The result has the group's columns followed by the columns declared in `agg`
- **The order of the groups in the result is the order in which each group first appears in the data**.
  If you want a different order, use `sort`.
- The result of `group` (before any `agg`) can be used only with `agg` and `pivot`, but you can keep
  it in a variable and apply `agg` to it in several ways

### Totals

`totals = true` adds the rows that a report ends its parts with: one for each value of the first group
column, and a last one for the whole table.

```biggo
sales
  |> group(region, product)
  |> agg(units = sum(qty), avg_price = round(mean(price), 2), totals = true)
  |> sort(region, product)
  |> print()
```

```text output
+--------+---------+-------+-----------+
| region | product | units | avg_price |
+--------+---------+-------+-----------+
| east   | gadget  |     1 |     10.0  |
| east   | gizmo   |     2 |     99.9  |
| east   | widget  |     4 |      2.5  |
| east   | null    |     7 |     37.47 |
| north  | gadget  |     3 |     10.0  |
| north  | gizmo   |     1 |    100.0  |
| north  | widget  |    17 |      2.5  |
| north  | null    |    21 |     28.75 |
| south  | gadget  |     5 |      null |
| south  | widget  |    12 |      2.5  |
| south  | null    |    17 |      2.5  |
| null   | null    |    45 |     25.82 |
+--------+---------+-------+-----------+
```

A total has null in the group columns that it adds up. As nulls go last in a `sort`, each total comes
after its parts. To give them a name, replace the null: `derive(region = region ?? "all regions")`.

- With more group columns there is a total for each step on the way: `group(year, month, day)` gives
  the days, then the months, the years, and the whole. There is none for a month over all years: that is
  a `group(month)` of its own.
- A total is computed from the rows, not from the results above it, so the mean of a region is that of
  all its rows, and `count_distinct` counts a product once.
- A `where` after the `agg` leaves out rows of the result, and the totals stay as they are. A `where`
  before it changes what is added up.
- A group column that can be null has to get a value for it first, as in
  `group(region = region ?? "unknown")`, so that no group looks like a total.
- An empty table has no totals.

## join

`join` matches the rows of two tables where the keys are equal.

```biggo
type Order = { order_id: int, customer_id: int?, amount: float }
type Customer = { customer_id: int, name: string, city: string }
let orders = read_csv<Order>("data/orders.csv")
let customers = read_csv<Customer>("data/customers.csv")
print(orders)
print(customers)

// inner join (the default): only the rows that have a match
print(orders |> join(customers, on = customer_id) |> sort(order_id))
// left join: every row of the left table; the right side is null when there is no match
print(orders |> join(customers, on = customer_id, how = "left") |> sort(order_id))
// semi / anti: rows of the left table that have / do not have a match in the right table
print(customers |> join(orders, on = customer_id, how = "anti"))
```

```text output
+----------+-------------+--------+
| order_id | customer_id | amount |
+----------+-------------+--------+
|        1 |          10 |   25.0 |
|        2 |          11 |   10.5 |
|        3 |          10 |    4.0 |
|        4 |          13 |   99.0 |
|        5 |        null |    1.0 |
+----------+-------------+--------+
+-------------+------+------------+
| customer_id | name | city       |
+-------------+------+------------+
|          10 | Ann  | Bangkok    |
|          11 | Bob  | Chiang Mai |
|          12 | Cho  | Phuket     |
+-------------+------+------------+
+----------+-------------+--------+------+------------+
| order_id | customer_id | amount | name | city       |
+----------+-------------+--------+------+------------+
|        1 |          10 |   25.0 | Ann  | Bangkok    |
|        2 |          11 |   10.5 | Bob  | Chiang Mai |
|        3 |          10 |    4.0 | Ann  | Bangkok    |
+----------+-------------+--------+------+------------+
+----------+-------------+--------+------+------------+
| order_id | customer_id | amount | name | city       |
+----------+-------------+--------+------+------------+
|        1 |          10 |   25.0 | Ann  | Bangkok    |
|        2 |          11 |   10.5 | Bob  | Chiang Mai |
|        3 |          10 |    4.0 | Ann  | Bangkok    |
|        4 |          13 |   99.0 | null | null       |
|        5 |        null |    1.0 | null | null       |
+----------+-------------+--------+------+------------+
+-------------+------+--------+
| customer_id | name | city   |
+-------------+------+--------+
|          12 | Cho  | Phuket |
+-------------+------+--------+
```

| `how` | Rows in the result |
| --- | --- |
| `"inner"` (the default) | Pairs whose keys match |
| `"left"` | Every row of the left table; the right-side columns are null when there is no match |
| `"right"` | Every row of the right table; the left-side columns are null when there is no match |
| `"full"` | Every row of both tables |
| `"semi"` | Rows of the left table that have a match (only the left table's columns, no repeated rows) |
| `"anti"` | Rows of the left table that have no match |
| `"cross"` | Every row of the left table with every row of the right one; it takes no key, and is for small tables |

Specifying the key:

- `on = key` when the column has the same name in both tables. The result has a single key column.
- `on = a == b` when the names differ: `a` is the column of the left table, and `b` that of the right
  one. The result keeps both columns.
- `on = [key, a == b]` when the key has several columns, or `on = a == b and c == d`

`left_on = a, right_on = b` is an older way to write `on = a == b`, and works as before.

```biggo
type Order = { order_id: int, customer_id: int?, amount: float }
type Customer = { customer_id: int, name: string, city: string }
let orders = read_csv<Order>("data/orders.csv")
let people = read_csv<Customer>("data/customers.csv") |> rename(id = customer_id)

orders
  |> join(people, on = customer_id == id)
  |> select(order_id, id, name, amount)
  |> sort(order_id)
  |> print()

// total per city, including customers that have no order yet
people
  |> join(orders, on = id == customer_id, how = "left")
  |> group(city)
  |> agg(orders = count(order_id), total = sum(amount))
  |> sort(city)
  |> print()
```

```text output
+----------+----+------+--------+
| order_id | id | name | amount |
+----------+----+------+--------+
|        1 | 10 | Ann  |   25.0 |
|        2 | 11 | Bob  |   10.5 |
|        3 | 10 | Ann  |    4.0 |
+----------+----+------+--------+
+------------+--------+-------+
| city       | orders | total |
+------------+--------+-------+
| Bangkok    |      2 |  29.0 |
| Chiang Mai |      1 |  10.5 |
| Phuket     |      0 |  null |
+------------+--------+-------+
```

Rules of `join`:

- A null key matches nothing (including another null)
- The keys on both sides must have the same type (for `int` and `float`, convert one side first)
- A non-key column with the same name in both tables is a compile error: `rename` or `drop` it on one side first
- The type of the result reflects `how`: in a left join, every right-side column becomes `T?`
- By default, the right table is held in memory, and the left one is read past it, so a table that is much larger
  than the other is best on the left. When the left one has few rows, the engine reads the right one
  past it instead. See [disk-backed joins](12-workflows.md) for larger inputs

### A join that must not repeat rows

When the right table has a key twice, each matching row on the left comes out twice, and a sum over the
result counts it twice. Nothing looks wrong: the number is only too large. `expect = "one"` says what the
query relies on, and the program stops where that is not so:

```biggo error
let sold = from_rows([{ item: "pen", qty: 2 }, { item: "ink", qty: 1 }])
let prices = from_rows([
  { item: "pen", price: 1.5 }, { item: "ink", price: 7.0 }, { item: "ink", price: 8.0 },
])
sold |> join(prices, on = item, how = "left", expect = "one") |> print()
```

```text output
error: a row of the left table has 2 partners in the right one, and gives as many rows; `assert_unique` finds the keys that a table has more than once
 --> example.bgo:5:56
  |
5 | sold |> join(prices, on = item, how = "left", expect = "one") |> print()
  |                                                        ^^^^^
  = in the row with item = "ink"
```

Each row of the left table has to give exactly one row. In an inner join that means one partner; in a
left or a full join a row without a partner is fine, as it gives one row all the same. It takes no time
worth mentioning, so it can stand wherever you look something up. It looks at the rows that the query
needs: a left row that a later `where` leaves out is not asked about.

### The nearest row: asof

Prices, exchange rates and staff lists change, and each row of such a table says since when it holds.
`asof = day >= since` takes, for each row of the left table, the last row of the right one that is not
later:

```biggo
let rates = from_rows([
  { currency: "EUR", since: @2026-01-01, rate: 36.5 },
  { currency: "EUR", since: @2026-02-01, rate: 37.0 },
  { currency: "USD", since: @2026-01-15, rate: 34.0 },
])
let payments = from_rows([
  { day: @2026-01-20, paid_in: "EUR", amount: 100.0 },
  { day: @2026-02-01, paid_in: "EUR", amount: 50.0 },
  { day: @2026-01-10, paid_in: "USD", amount: 80.0 },
])
payments
  |> join(rates, on = paid_in == currency, asof = day >= since, how = "left")
  |> derive(baht = amount * rate)
  |> print()
```

```text output
+------------+---------+--------+----------+------------+------+--------+
| day        | paid_in | amount | currency | since      | rate |   baht |
+------------+---------+--------+----------+------------+------+--------+
| 2026-01-20 | EUR     |  100.0 | EUR      | 2026-01-01 | 36.5 | 3650.0 |
| 2026-02-01 | EUR     |   50.0 | EUR      | 2026-02-01 | 37.0 | 1850.0 |
| 2026-01-10 | USD     |   80.0 | null     | null       | null |   null |
+------------+---------+--------+----------+------------+------+--------+
```

On 10 January there was no rate for the dollar yet. A left join keeps the payment and gives null; an
inner join, which is the default, would leave it out.

- `asof = a >= b` takes the last row up to the same moment, and `a > b` the last one before it.
  `a <= b` and `a < b` look the other way, for the first row from then on. `asof = day` is short for
  `day >= day`, and gives one column.
- `on` names what has to be equal, as in any join. Without it the nearest of all rows is taken.
- The columns hold dates, times, durations or numbers, of the same type on both sides. A null is near
  nothing.
- Each left row gets one row at most. Of right rows with the same value, `>=` and `>` take the last one in
  the table, and `<=` and `<` the first.
- The right table can be in any order.

## window

`window` computes a value for each row from the other rows in the same "window", without collapsing rows.
`by` splits the table into partitions, and `order` sets the order within a partition.

```biggo
type Visit = { day: date, site: string, visits: int? }
let log = read_csv<Visit>("data/visits.csv")

log
  |> window(
    by = site,
    order = day,
    n = row_number(),
    prev = lag(visits),
    running = cumsum(visits),
    avg2 = moving_avg(visits, 2),
    site_total = sum(visits),
    share = round(visits / sum(visits), 2),
  )
  |> print()
```

```text output
+------------+------+--------+---+------+---------+------+------------+-------+
| day        | site | visits | n | prev | running | avg2 | site_total | share |
+------------+------+--------+---+------+---------+------+------------+-------+
| 2026-01-01 | a    |     10 | 1 | null |      10 | 10.0 |         45 |  0.22 |
| 2026-01-02 | a    |     15 | 2 |   10 |      25 | 12.5 |         45 |  0.33 |
| 2026-01-03 | a    |   null | 3 |   15 |      25 | 15.0 |         45 |  null |
| 2026-01-04 | a    |     20 | 4 | null |      45 | 20.0 |         45 |  0.44 |
| 2026-01-01 | b    |      7 | 1 | null |       7 |  7.0 |         17 |  0.41 |
| 2026-01-02 | b    |      7 | 2 |    7 |      14 |  7.0 |         17 |  0.41 |
| 2026-01-03 | b    |      3 | 3 |    7 |      17 |  5.0 |         17 |  0.18 |
+------------+------+--------+---+------+---------+------+------------+-------+
```

| Function | Value for each row |
| --- | --- |
| `row_number()` | Position of the row in its partition, starting from 1 |
| `rank()` `dense_rank()` | Rank by `order`; equal rows get the same rank, and after them `rank` skips numbers where `dense_rank` does not |
| `percent_rank()` `ntile(n)` | The rank as a share from 0 to 1; which of `n` parts of nearly equal size the row is in |
| `lag(x)`, `lag(x, n)` | Value of `x` in the row `n` rows before (default 1); null if there is none |
| `lead(x)`, `lead(x, n)` | Value of `x` in the row `n` rows after |
| `diff(x)` `pct_change(x)` | The change from the row before, and the change as a share: 0.25 is 25% up |
| `fill_forward(x)` `fill_backward(x)` | `x`, or where it is null the last value before it, or the next one after it |
| `cumsum(x)` | Running total from the start of the partition up to this row |
| `cum_count(x)` `cum_mean(x)` `cum_min(x)` `cum_max(x)` | Number, mean, smallest and largest of the values so far |
| `moving_avg(x, n)` | Mean of this row and the `n − 1` rows before it |
| `moving_sum(x, n)` `moving_min(x, n)` `moving_max(x, n)` | Sum, smallest and largest of the same rows |
| `moving_stddev(x, n)` `moving_count(x, n)` | Standard deviation of the same rows, and how many of them have a value |
| `moving_sum(x, over = days(7))` and the others | The same of [the rows of the last 7 days](#the-last-days-over) |
| `sum` `mean` `min` `max` `count` etc. | The aggregate of the whole partition, repeated on every row |

- `by` and `order` take a single column or a list: `by = [site, region]`, `order = [desc(visits), day]`
- Without `by`, the whole table is one partition
- The result has every existing column plus the declared columns.
  **The number and order of rows are the same as in the source table**: `order` only sets the order
  used for the computation. If you want the result sorted, add a `sort` afterwards.
- The `n` of `lag`/`lead`/`moving_avg` must be written as a literal number

A common pattern, top-n per group:

```biggo
sales
  |> window(by = region, order = desc(qty), place = row_number())
  |> where(place <= 2)
  |> select(region, place, product, qty)
  |> sort(region, place)
  |> print()
```

```text output
+--------+-------+---------+-----+
| region | place | product | qty |
+--------+-------+---------+-----+
| east   |     1 | widget  |   4 |
| east   |     2 | gizmo   |   2 |
| north  |     1 | widget  |  10 |
| north  |     2 | widget  |   7 |
| south  |     1 | widget  |  12 |
| south  |     2 | gadget  |   5 |
+--------+-------+---------+-----+
```

The price that was in force on a day, where a price holds until the next one: put the prices and the
sales in one table, in the order of the days, and carry the last price forward.

```biggo
let prices = from_rows([
  { day: @2026-01-01, product: "widget", list_price: 2.5 },
  { day: @2026-02-10, product: "widget", list_price: 2.8 },
  { day: @2026-01-15, product: "gadget", list_price: 10.0 },
])
let no_qty: int? = null
let no_price: float? = null

union(
  prices |> select(day, product, sold = no_qty, list_price, is_sale = false),
  sales |> select(day = date, product, sold = qty, list_price = no_price, is_sale = true),
)
  |> window(by = product, order = [day, is_sale], in_force = fill_forward(list_price))
  |> where(is_sale and product != "gizmo")
  |> select(day, product, sold, in_force)
  |> sort(product, day)
  |> print()
```

```text output
+------------+---------+------+----------+
| day        | product | sold | in_force |
+------------+---------+------+----------+
| 2026-01-17 | gadget  |    3 |     10.0 |
| 2026-02-02 | gadget  |    5 |     10.0 |
| 2026-03-09 | gadget  |    1 |     10.0 |
| 2025-12-30 | widget  |    4 |     null |
| 2026-01-05 | widget  |   10 |      2.5 |
| 2026-01-20 | widget  |    0 |      2.5 |
| 2026-02-14 | widget  |    7 |      2.8 |
| 2026-03-01 | widget  |   12 |      2.8 |
+------------+---------+------+----------+
```

A sale from before the first price has none. `is_sale` comes second in `order`, so that a price holds
from the day on that it is dated.

### The last days: over

The last 7 rows are the last 7 days only if there is one row for every day. With `over`, a function
that begins with `moving_` takes the rows of a length of time, however many those are:

```biggo
sales
  |> window(
    order = date,
    units = moving_sum(qty, over = days(30)),
    orders = moving_count(over = days(30)),
    three = moving_sum(qty, 3),
  )
  |> select(date, product, qty, units, orders, three)
  |> sort(date)
  |> print()
```

```text output
+------------+---------+-----+-------+--------+-------+
| date       | product | qty | units | orders | three |
+------------+---------+-----+-------+--------+-------+
| 2025-12-30 | widget  |   4 |     4 |      1 |     4 |
| 2026-01-05 | widget  |  10 |    14 |      2 |    14 |
| 2026-01-17 | gadget  |   3 |    17 |      3 |    17 |
| 2026-01-20 | widget  |   0 |    17 |      4 |    13 |
| 2026-02-02 | gadget  |   5 |    18 |      4 |     8 |
| 2026-02-14 | widget  |   7 |    15 |      4 |    12 |
| 2026-02-20 | gizmo   |   2 |    14 |      3 |    14 |
| 2026-03-01 | widget  |  12 |    26 |      4 |    21 |
| 2026-03-09 | gadget  |   1 |    22 |      4 |    15 |
| 2026-03-15 | gizmo   |   1 |    23 |      5 |    14 |
+------------+---------+-----+-------+--------+-------+
```

- The time is that of the first column of `order`, a `date` or a `datetime`. It may not be null:
  leave out the rows without a time first, with `drop_nulls`.
- The rows are those of the time that ends with this row. With `over = days(7)`, the window of the
  8th has the rows of the 2nd to the 8th, and not those of the 1st.
- All rows of the same time have the same window, which has all of them in it, unlike a window of so
  many rows.
- `over` is any [`duration`](03-types.md#dates-and-times-date-datetime-duration) above zero, such as
  `hours(1)`, and a value of the program. With `order = desc(day)` the window has the days to come.

## union, intersect and except

`union(a, b, ...)` appends the rows of tables that have the same columns: the same names, whatever
their order, with the same types. It does not remove duplicate rows.

```biggo
let north = sales |> where(region == "north") |> select(product, qty)
let east = sales |> where(region == "east") |> select(product, qty)
print(union(north, east))
print(union(north, east) |> distinct(product))
```

```text output
+---------+-----+
| product | qty |
+---------+-----+
| widget  |  10 |
| gadget  |   3 |
| widget  |   7 |
| gizmo   |   1 |
| gizmo   |   2 |
| widget  |   4 |
| gadget  |   1 |
+---------+-----+
+---------+
| product |
+---------+
| widget  |
| gadget  |
| gizmo   |
+---------+
```

`intersect(a, b)` gives the distinct rows of `a` that are also rows of `b`, and `except(a, b)` those
that are not. They compare whole rows, and take two nulls for equal:

```biggo
let north = sales |> where(region == "north") |> select(product)
let east = sales |> where(region == "east") |> select(product)
print(intersect(north, east) |> count(), except(sales |> select(product), east) |> count())
```

```text output
3 0
```

## Rows for what did not happen

A table of sales has no row for a month without a sale, so a chart of it draws a line past the gap, and
a mean over its rows is that of the months with a sale. `complete` adds the rows that are missing:

```biggo
let gizmos = sales
  |> where(product == "gizmo")
  |> group(month = start_of_month(date), region)
  |> agg(units = sum(qty))

gizmos
  |> complete(month = date_range(@2026-01-01, @2026-03-31, every = "month"), region)
  |> fill_nulls(units = 0)
  |> print()
```

```text output
+------------+--------+-------+
| month      | region | units |
+------------+--------+-------+
| 2026-01-01 | east   |     0 |
| 2026-01-01 | north  |     0 |
| 2026-02-01 | east   |     2 |
| 2026-02-01 | north  |     0 |
| 2026-03-01 | east   |     0 |
| 2026-03-01 | north  |     1 |
+------------+--------+-------+
```

`complete(t, a, b)` gives a row for every value of `a` with every value of `b`. A combination that `t`
has no row for gets one, with null in the other columns, which `fill_nulls` can then fill.

- A name alone, like `region` above, stands for the values that the column has in the table. `a = values`
  gives them: a list, as in `size = ["S", "M", "L"]`, or a table of one column.
- No row of `t` is lost. Those whose value is not among the ones given come at the end, and so do those
  with a null.
- The rows are in the order of the values, those of the first column first.
- It makes as many rows as there are combinations: a column of 10,000 customers with one of 365 days is
  3,650,000.

`date_range(first, last)` is a table with a column `date` that has every day from the first to the last,
both of them included. `every` is `"day"`, `"week"`, `"month"`, `"quarter"` or `"year"`, or a duration such
as `days(10)`. Months are counted from the first day: from 31 January they are 28 February, then 31 March.
Between two datetimes it gives moments, where `every` can also be `"hour"`, `"minute"`, `"second"`, or
`minutes(15)`.

## Checking a table

A query often relies on something that the types do not say: that there is one row for each customer, or
that every sale has a price. Two operations say it in the program. If it is not so, the program stops,
and the message shows a row to look at:

```biggo error
let prices = from_rows([
  { item: "pen", price: 1.5 }, { item: "ink", price: 7.0 }, { item: "ink", price: 8.0 },
])
prices |> assert_unique(item) |> print()
```

```text output
error: 2 rows have the same `item`
 --> example.bgo:4:11
  |
4 | prices |> assert_unique(item) |> print()
  |           ^^^^^^^^^^^^^^^^^^^
  = the rows with item = "ink"
```

- `assert_unique(t, a, b)`: no two rows have the same values in these columns. Without names it is about
  whole rows. A null counts as a value, as in `distinct`.
- `assert_no_nulls(t, a, b)`: these columns have a value in every row. Without names it is about all
  columns. After it, their type is no longer nullable, so that `price * 2` needs no `??`.

Both give the table back, so that they fit between other steps, or stand on a line of their own. They
look at the table at once, before the rest of the query runs, and read only the columns that they are
about. A table that takes long to make is best kept with `collect` first, or it is made once for the check
and once for the rest.

```biggo
sales
  |> assert_unique(date, region, product)
  |> assert_no_nulls(qty)
  |> agg(units = sum(qty))
  |> print()
```

```text output
+-------+
| units |
+-------+
|    45 |
+-------+
```

For any other condition, count the rows that break it:
`assert(count(sales |> where(qty < 0)) == 0, "a sale has a negative quantity")`.

## Reshaping: pivot, unpivot, explode

### pivot: rows → columns

`pivot(column, [value...], aggregate)` creates one new column for each value given.
Each column holds the aggregate of the rows where `column` has that value. The `group` before
`pivot` determines what the rows of the result are.

```biggo
let wide = sales
  |> group(product)
  |> pivot(region, ["north", "south", "east"], sum(qty))
  |> sort(product)
print(wide)

// several aggregates must be named; the column name is value_name
sales
  |> group(month = month(date))
  |> pivot(product, ["widget", "gadget"], orders = count(), best = max(price), others = null)
  |> sort(month)
  |> print()
```

```text output
+---------+-------+-------+------+
| product | north | south | east |
+---------+-------+-------+------+
| gadget  |     3 |     5 |    1 |
| gizmo   |     1 |  null |    2 |
| widget  |    17 |    12 |    4 |
+---------+-------+-------+------+
+-------+---------------+---------------+-------------+-------------+
| month | widget_orders | gadget_orders | widget_best | gadget_best |
+-------+---------------+---------------+-------------+-------------+
|     1 |             2 |             1 |         2.5 |        10.0 |
|     2 |             1 |             1 |         2.5 |        null |
|     3 |             1 |             1 |         2.5 |        10.0 |
|    12 |             1 |             0 |         2.5 |        null |
+-------+---------------+---------------+-------------+-------------+
```

You have to list the values that become columns yourself, because the type of the table (its list of
columns) must be known at compile time. The list is written in the call, or in a `let` at the top of
the file. You can find the values with `distinct(region)`. A value that is in the list but has no
data gives null (or `0` for `count`). `first` and `last` cannot be used in `pivot`.

A value that is **not** in the list stops the program with a message that names it, because its rows
would be missing from every total. The argument `others` says what to do with such rows instead:

- `others = "other"` puts all of them in one more column, called `other`. A null counts as a value
  that is not in the list
- `others = null` leaves them out

```biggo
let main = ["widget", "gadget"]
print(sales |> group(region) |> pivot(product, main, sum(qty), others = "other") |> sort(region))
```

```text output
+--------+--------+--------+-------+
| region | widget | gadget | other |
+--------+--------+--------+-------+
| east   |      4 |      1 |     2 |
| north  |     17 |      3 |     1 |
| south  |     12 |      5 |  null |
+--------+--------+--------+-------+
```

```biggo error
print(sales |> pivot(region, ["north", "south"], sum(qty)))
```

```text output
error: `pivot` has no column for the value "east" of `region`; add to its list what is missing, or give all other rows one column with `others = "other"`, or leave them out with `others = null`
 --> example.bgo:1:22
  |
1 | print(sales |> pivot(region, ["north", "south"], sum(qty)))
  |                      ^^^^^^
  = in the row with region = "east"
```

### unpivot: columns → rows

`unpivot(a, b, ...)` does the reverse: each row becomes several rows, one for each column given.
You get two new columns: the name of the original column, and its value.

```biggo
let wide = sales |> group(product) |> pivot(region, ["north", "south"], sum(qty), others = null)
print(wide |> unpivot(north, south, names = "region", values = "qty") |> sort(product, region))
```

```text output
+---------+--------+------+
| product | region |  qty |
+---------+--------+------+
| gadget  | north  |    3 |
| gadget  | south  |    5 |
| gizmo   | north  |    1 |
| gizmo   | south  | null |
| widget  | north  |   17 |
| widget  | south  |   12 |
+---------+--------+------+
```

- The given columns must have the same type
- `names` and `values` name the new columns (the defaults are `"name"` and `"value"`). They must be written as literal strings.
- Columns that are not given are kept, and their values are repeated in every row that is produced

### explode: one row → many rows

`explode(column)` splits a string that holds several values separated by `,` into one row per value,
and trims the whitespace around each value. A second argument changes the separator.

```biggo
let people = from_rows([
  { name: "Ann", langs: "en, th,ja" },
  { name: "Bo", langs: "th" },
  { name: "Cy", langs: null },
])
print(people |> explode(langs))
print(people |> explode(langs) |> group(langs) |> agg(speakers = count()) |> sort(langs))
print(from_rows([{ path: "usr/local/bin" }]) |> explode(path, "/"))
```

```text output
+------+-------+
| name | langs |
+------+-------+
| Ann  | en    |
| Ann  | th    |
| Ann  | ja    |
| Bo   | th    |
| Cy   | null  |
+------+-------+
+-------+----------+
| langs | speakers |
+-------+----------+
| en    |        1 |
| ja    |        1 |
| th    |        2 |
| null  |        1 |
+-------+----------+
+-------+
| path  |
+-------+
| usr   |
| local |
| bin   |
+-------+
```

A row whose value is null stays as one row whose value is null.

With `json = true` the column holds JSON lists, as a web service or a database gives them, and each
item becomes a row:

```biggo
let orders = from_rows([
  { id: 1, items: "[{\"sku\": \"tea\", \"qty\": 2}, {\"sku\": \"cup\", \"qty\": 1}]", tags: "[\"new\", \"gift\"]" },
  { id: 2, items: "[]", tags: null },
])
print(orders |> select(id, tags) |> explode(tags, json = true))
orders
  |> select(id, item = items)
  |> explode(item, json = true)
  |> derive(sku = json_get(item, "sku"), qty = to_int(json_get(item, "qty")))
  |> drop(item)
  |> print()
```

```text output
+----+------+
| id | tags |
+----+------+
|  1 | new  |
|  1 | gift |
|  2 | null |
+----+------+
+----+------+------+
| id | sku  |  qty |
+----+------+------+
|  1 | tea  |    2 |
|  1 | cup  |    1 |
|  2 | null | null |
+----+------+------+
```

An item is given as [`json_get`](05-data-sources.md#json-inside-a-column) gives a value: a string
without its quotes, `null` as null, and anything else as its text. An empty list stays as one row
whose value is null; `where(not is_null(item))` leaves such rows out. A text that is no JSON list
stops the program.

## Statistics

```biggo
let points = from_rows([
  { x: 1, y: 2.1 },
  { x: 2, y: 3.9 },
  { x: 3, y: 6.2 },
  { x: 4, y: 7.8 },
  { x: 5, y: 10.1 },
])

// correlation and the regression line y = slope * x + intercept
print(points |> agg(r = corr(y, x), slope = slope(y, x), intercept = intercept(y, x)))

// linreg gives a record for the regression line, including r²
let line = linreg(points, y, x)
print(line)
print((line.slope ?? 0.0) * 6 + (line.intercept ?? 0.0))      // predict y at x = 6
```

```text output
+--------------------+--------------------+---------------------+
|                  r |              slope |           intercept |
+--------------------+--------------------+---------------------+
| 0.9986517555689657 | 1.9899999999999998 | 0.05000000000000071 |
+--------------------+--------------------+---------------------+
{slope: 1.9899999999999998, intercept: 0.05000000000000071, r2: 0.9973053289009772}
11.989999999999998
```

- `corr(y, x)` is the Pearson correlation coefficient; `cov(y, x)` is the sample covariance
- `slope(y, x)` and `intercept(y, x)` are the least-squares line: **the dependent variable comes first**
- Rows where `x` or `y` is null are skipped. If fewer than 2 rows remain, or `x` has no variation, the result is null.
- All four are aggregates, so you can use them with `group` to find the relationship for each group separately
- `linreg(t, y, x)` gives a record `{ slope, intercept, r2 }`. Every field is `float?`.

`describe` summarizes every column in a single pass over the data, and `histogram` counts the distribution of a numeric column:

```biggo
print(describe(sales))
print(histogram(sales, qty, bins = 4))
```

```text output
+---------+--------+-------+-------+--------------------+--------------------+------+--------+-------+
| column  | type   | count | nulls |               mean |             stddev |  min | median |   max |
+---------+--------+-------+-------+--------------------+--------------------+------+--------+-------+
| date    | date   |    10 |     0 |               null |               null | null |   null |  null |
| region  | string |    10 |     0 |               null |               null | null |   null |  null |
| product | string |    10 |     0 |               null |               null | null |   null |  null |
| qty     | int    |    10 |     0 |  4.5               |  4.034572812303401 |  0.0 |    3.5 |  12.0 |
| price   | float? |     9 |     1 | 25.822222222222223 | 42.14584136595739  |  2.5 |    2.5 | 100.0 |
+---------+--------+-------+-------+--------------------+--------------------+------+--------+-------+
+-----------+---------+-------+
| bin_start | bin_end | count |
+-----------+---------+-------+
|       0.0 |     3.0 |     4 |
|       3.0 |     6.0 |     3 |
|       6.0 |     9.0 |     1 |
|       9.0 |    12.0 |     2 |
+-----------+---------+-------+
```

- `describe(t)` gives a table with one row per column: the type, the number of values, the number of nulls,
  and for numeric columns the mean, standard deviation, minimum, median, and maximum
- `histogram(t, column)` divides the range between the minimum and the maximum into 10 bins of equal
  width (`bins = n` changes the number), then counts the values in each bin. The maximum falls in
  the last bin. null is not counted. "Not a number" and infinity have no place in any bin: they stop
  the program, and `where(is_finite(x))` leaves them out before.
- Both return an ordinary table, which you can pass on to `where` or `sort`, or write to a file

## Tables and lists of records

`to_rows` pulls the result of a query out as a `list` of records for use in ordinary code,
and `from_rows` creates a table from a `list` of records.

```biggo
let top = to_rows(sales |> sort(desc(qty)) |> take(2) |> select(product, qty))
print(top)
print(top[0].product, map(top, fn(row) { row.qty * 2 }))

each(top, fn(row) {
  print(row.product, "sold", row.qty)
})

let cities = from_rows([
  { city: "Bangkok", people: 10.5 },
  { city: "Chiang Mai", people: null },
])
print(cities |> where(not is_null(people)))

// an empty list has no row type, so you have to state it yourself
print(from_rows<{ id: int, note: string? }>([]))
```

```text output
[{product: "widget", qty: 12}, {product: "widget", qty: 10}]
widget [24, 20]
widget sold 12
widget sold 10
+---------+--------+
| city    | people |
+---------+--------+
| Bangkok |   10.5 |
+---------+--------+
+----+------+
| id | note |
+----+------+
```

`to_rows` loads every row into memory as interpreter values, so it suits small results
(summaries, top-n, config values). Work on large amounts of data should stay in the form of table
operations for as long as possible.

`scalar` gives the value of a table that has one column and one row, which is how the result of one query
becomes a value in another:

```biggo
let average = scalar(sales |> agg(m = mean(qty))) ?? 0.0
print(average)
print(sales |> where(qty > average) |> select(product, qty))
```

```text output
4.5
+---------+-----+
| product | qty |
+---------+-----+
| widget  |  10 |
| gadget  |   5 |
| widget  |   7 |
| widget  |  12 |
+---------+-----+
```

## Functions that take and return tables

You write a reusable step as an ordinary function that takes and returns a table, and then use it
in a pipeline like a built-in function.

```biggo
type Priced = table<{ product: string, qty: int, price: float? }>
type Revenue = table<{ product: string, revenue: float }>

fn revenue_by_product(t: Priced, min_qty: int) -> Revenue {
  t
    |> where(qty >= min_qty)
    |> group(product)
    |> agg(revenue = sum(qty * (price ?? 0.0)))
}

sales
  |> revenue_by_product(2)
  |> sort(desc(revenue))
  |> print()
```

```text output
+---------+---------+
| product | revenue |
+---------+---------+
| gizmo   |   199.8 |
| widget  |    82.5 |
| gadget  |    30.0 |
+---------+---------+
```

A function like this does not slow anything down: it is called once to *build the plan*, and then
the whole plan is optimized together, as if you had written the steps directly one after another.

The type of a table parameter names the columns that the function needs. A table with more
columns can be passed, as `sales` is above, with its `date` and `region`: the function is given
the columns it named, and the others are left out, before any data is read. So one function
serves every table that has those columns.

```biggo
fn units(t: table<{ qty: int }>) -> int {
  scalar(t |> agg(total = sum(qty)))
}

let returns = from_rows([{ product: "widget", qty: 2, reason: "broken" }])
print(units(sales), units(returns), sales |> where(region == "north") |> units())
```

```text output
45 2 21
```

- The columns are matched by name, in any order. Their types must be the same, except that a
  column that cannot be null fits where one that can is wanted.
- The result of the function has the columns its return type says.
- The same holds wherever a table type is written, as in `let slim: table<{ qty: int }> = sales`.

To keep the columns that it does not know of, a function takes a
[table of any kind of row](02-language.md#functions-for-values-of-any-type). It can name every
column that the tables have with which it is called:

```biggo
fn with_revenue<T>(t: table<T>) {
  t |> derive(revenue = qty * (price ?? 0.0))
}

print(sales |> where(region == "south") |> with_revenue())
```

```text output
+------------+--------+---------+-----+-------+---------+
| date       | region | product | qty | price | revenue |
+------------+--------+---------+-----+-------+---------+
| 2026-01-20 | south  | widget  |   0 |   2.5 |     0.0 |
| 2026-02-02 | south  | gadget  |   5 |  null |     0.0 |
| 2026-03-01 | south  | widget  |  12 |   2.5 |    30.0 |
+------------+--------+---------+-----+-------+---------+
```

A function that adds or drops columns leaves out `-> type`, as this one does: the checker knows
which columns come out. One that only picks or sorts rows can say that the columns stay as they are:
`fn latest<T>(t: table<T>) -> table<T>`.

## Row order and reproducible results

The engine runs on several cores, but **the result is the same every time, no matter how many cores the machine has**:

- Operations that do not sort (`where` `select` `derive` `join` ...) keep the row order of the source data
- `group` gives the groups in order of first appearance
- `sort` is a stable sort
- Sums of `float` are added in a fixed order, so every digit of the result is the same, no matter how many threads are used
- An error is part of the result: a query fails on any number of threads or on none, and with the
  same message. A query that stops early, such as `take(5)`, does not fail for a bad value in a
  row that it never needed, however far ahead other cores had read
- A sum of `int` overflows only if the sum itself does not fit, whatever the order of the rows

The number of threads is set with [`--threads`](07-tools.md#biggo-run) (the default is the number of cores).
