# Cookbook

Answers to "How do I ...?". The first two parts put [SQL](#coming-from-sql) and
[pandas](#coming-from-pandas) beside the biggo for the same thing. After them come
[recipes](#recipes) for tasks that come up again and again, and a
[list of the answers](#also-answered) that stand on other pages. Each recipe is a whole program: copy
it, and put in your own file and columns.

The examples use these tables:

```biggo prelude
type Sale = { date: date, region: string, product: string, qty: int, price: float? }
type Order = { order_id: int, customer_id: int?, amount: float }
type Customer = { customer_id: int, name: string, city: string }

let sales = read_csv<Sale>("data/sales.csv")
let orders = read_csv<Order>("data/orders.csv")
let customers = read_csv<Customer>("data/customers.csv")
```

## Coming from SQL

A pipeline is written in the order in which it works: first the table, then one step after another. So
there is no `having` and no `qualify`: a `where` after `agg` or after `window` is what they are. And a
column that one step makes is there for the next, without a subquery.

| SQL | biggo |
| --- | --- |
| `select region, qty from sales` | `sales \|> select(region, qty)` |
| `select *, qty * price as revenue from sales` | `sales \|> derive(revenue = qty * price)` |
| `select distinct region from sales` | `sales \|> distinct(region)` |
| `where qty > 5 and region <> 'east'` | `sales \|> where(qty > 5 and region != "east")` |
| `where region in ('north', 'south')` | `sales \|> where(region in ["north", "south"])` |
| `where price is not null` | `sales \|> where(not is_null(price))` |
| `where date between '2026-01-01' and '2026-01-31'` | `sales \|> where(between(date, @2026-01-01, @2026-01-31))` |
| `where product like 'g%'` | `sales \|> where(like(product, "g%"))` |
| `coalesce(price, 0)` | `sales \|> derive(price = price ?? 0.0)` |
| `case when qty >= 10 then 'large' else 'small' end` | `sales \|> derive(size = if qty >= 10 { "large" } else { "small" })` |
| `order by region, qty desc` | `sales \|> sort(region, desc(qty))` |
| `order by qty desc limit 3 offset 1` | `sales \|> sort(desc(qty)) \|> skip(1) \|> take(3)` |
| `select count(*) from sales` | `count(sales)` |
| `select region, sum(qty) as units from sales group by region` | `sales \|> group(region) \|> agg(units = sum(qty))` |
| `... having sum(qty) > 10` | `sales \|> group(region) \|> agg(units = sum(qty)) \|> where(units > 10)` |
| `count(*) filter (where qty > 5)` | `sales \|> group(region) \|> agg(large = count_if(qty > 5))` |
| `group by rollup (region, product)` | `sales \|> group(region, product) \|> agg(units = sum(qty), totals = true)` |
| `sum(qty) over (partition by region)` | `sales \|> window(by = region, units = sum(qty))` |
| `sum(qty) over (partition by region order by date rows unbounded preceding)` | `sales \|> window(by = region, order = date, so_far = cumsum(qty))` |
| `row_number() over (partition by region order by qty desc)` | `sales \|> window(by = region, order = desc(qty), place = row_number())` |
| `lag(qty) over (order by date)` | `sales \|> window(order = date, before = lag(qty))` |
| `orders join customers using (customer_id)` | `orders \|> join(customers, on = customer_id)` |
| `orders left join customers using (customer_id)` | `orders \|> join(customers, on = customer_id, how = "left")` |
| `from customers c where exists (select 1 from orders o where o.customer_id = c.customer_id)` | `customers \|> join(orders, on = customer_id, how = "semi")` |
| `from customers c where not exists (...)` | `customers \|> join(orders, on = customer_id, how = "anti")` |
| `select product from sales union all select city from customers` | `union(sales \|> select(name = product), customers \|> select(name = city))` |

What is different:

- `/` between two whole numbers gives a fraction: `7 / 2` is 3.5, and `div(7, 2)` is 3.
- null works as in SQL: `price > 5` is null where the price is, and `where` leaves that row out. But
  `price == null` is an error, since it could never be true. `is_null(price)` asks for it.
- The groups come in the order in which they first appear, and the rows in that of the file, every time
  the program runs. `sort` puts null last, unless you say `nulls = "first"`.
- `let` gives a name to a query, as `with` does. A table that is used twice is computed twice, unless
  [`collect`](04-tables.md#a-table-is-a-query-that-has-not-run-yet) keeps its rows.
- A table cannot have two columns of the same name. `join` gives the key once, and any other name that
  is in both tables needs a `rename` or a `drop` first.
- What a query relies on can stand in it: `expect = "one"` in a `join`
  [stops the program](04-tables.md#a-join-that-must-not-repeat-rows) where a row would come out twice.

To ask a database itself, [`read_sql`](05-data-sources.md#sqlite) sends it a query in its own SQL.

## Coming from pandas

A column is a name in a program, and not a string: `qty`, and not `"qty"`. So a name that is not in the
table, or a sum over texts, is an error before the first row is read. And a table has no index: what a
row is known by is a column like any other.

| pandas | biggo |
| --- | --- |
| `sales.head(3)` | `sales \|> take(3)` |
| `sales.describe()` | `describe(sales)` |
| `sales[["region", "qty"]]` | `sales \|> select(region, qty)` |
| `sales.drop(columns="price")` | `sales \|> drop(price)` |
| `sales.rename(columns={"qty": "units"})` | `sales \|> rename(units = qty)` |
| `sales[(sales.qty > 5) & (sales.region != "east")]` | `sales \|> where(qty > 5 and region != "east")` |
| `sales[sales.region.isin(["north", "south"])]` | `sales \|> where(region in ["north", "south"])` |
| `sales.dropna(subset="price")` | `sales \|> drop_nulls(price)` |
| `sales.fillna({"price": 0})` | `sales \|> fill_nulls(price = 0.0)` |
| `sales.assign(revenue=sales.qty * sales.price)` | `sales \|> derive(revenue = qty * price)` |
| `np.where(sales.qty >= 10, "large", "small")` | `sales \|> derive(size = if qty >= 10 { "large" } else { "small" })` |
| `sales["product"].map({"widget": "W", "gadget": "G"})` | `sales \|> derive(code = recode(product, { "widget": "W", "gadget": "G" }))` |
| `pd.cut(sales.qty, [0, 5, 10, 99], right=False)` | `sales \|> derive(range = cut(qty, [0, 5, 10]))` |
| `sales.sort_values(["region", "qty"], ascending=[True, False])` | `sales \|> sort(region, desc(qty))` |
| `sales.nlargest(3, "qty")` | `sales \|> sort(desc(qty)) \|> take(3)` |
| `sales["product"].value_counts()` | `sales \|> count_by(product)` |
| `sales.groupby("region").agg(units=("qty", "sum"))` | `sales \|> group(region) \|> agg(units = sum(qty))` |
| `sales.groupby("region").qty.transform("sum")` | `sales \|> window(by = region, units = sum(qty))` |
| `sales.sort_values("date").groupby("region").qty.shift()` | `sales \|> window(by = region, order = date, before = lag(qty))` |
| `sales.sort_values("date").qty.rolling(3, min_periods=1).mean()` | `sales \|> window(order = date, mean3 = moving_avg(qty, 3))` |
| `orders.merge(customers, on="customer_id", how="left")` | `orders \|> join(customers, on = customer_id, how = "left")` |
| `pd.concat([sales, sales])` | `union(sales, sales)` |
| `sales.pivot_table(index="product", columns="region", values="qty", aggfunc="sum")` | `sales \|> group(product) \|> pivot(region, ["north", "south", "east"], sum(qty))` |
| `sales.melt(id_vars="date", value_vars=["region", "product"])` | `sales \|> select(date, region, product) \|> unpivot(region, product, names = "variable")` |
| `sales.to_csv("sales.csv", index=False)` | `write_csv(sales, "out/sales.csv")` |

What is different:

- Nothing changes in place. Each step gives a new table, and `let sales = sales |> derive(...)` goes on
  with it under the old name.
- Nothing is read or computed until the program needs a result: then all steps run together, on all
  cores. [`collect`](04-tables.md#a-table-is-a-query-that-has-not-run-yet) keeps the rows of a table
  that is used many times.
- A column of whole numbers stays one when values are missing. Its type is `int?`, and the checker asks
  what null means wherever it matters.
- A null in the column of a `group` is a group of its own, where `groupby` leaves its rows out. A null
  key of a `join` matches nothing, where `merge` puts two of them together.
- The groups come in the order in which they first appear, and not sorted.
- There is no `apply`, and no need for a loop over rows.
  [A function of your own](04-tables.md#your-own-functions-on-columns) is called on the columns like a
  built-in one, and is as fast.

## Recipes

### Begin with a file that I know nothing about

`biggo infer` looks at the file and writes the beginning of the program: the type of its rows, and the
call that reads it.

```sh
biggo infer orders.csv                 # see what is in it
biggo infer orders.csv > report.bgo    # and begin a program with that
```

`print(describe(orders))` then shows for every column how many values it has, and their range. Details:
[biggo infer](07-tools.md#biggo-infer)

### Read a folder of monthly files as one table

A `*` in the path stands for any part of a name, and `file_name` names the column that takes the path
each row came from. What the name of the file says, such as the month, is then a text like any other:

```biggo
type Hits = { day: date, hits: int, file: string }

read_csv<Hits>("data/logs/*.csv", file_name = "file")
  |> derive(month = regex_extract(file, r"\d{4}-\d{2}"))
  |> group(month)
  |> agg(days = count(), hits = sum(hits))
  |> print()
```

```text output
+---------+------+------+
| month   | days | hits |
+---------+------+------+
| 2026-01 |    2 |   22 |
| 2026-02 |    1 |    7 |
+---------+------+------+
```

### Read several sheets of a workbook as one table

A function reads one sheet and notes its name, and `union` puts the sheets one below the other. (The
first lines only make a workbook to read.)

```biggo
type Count = { branch: string, units: int }
let january: table<Count> = from_rows([
  { branch: "north", units: 10 },
  { branch: "south", units: 7 },
])
let february: table<Count> = from_rows([{ branch: "north", units: 12 }])
write_excel(january, "out/counts.xlsx", sheet = "Jan")
write_excel(february, "out/counts.xlsx", sheet = "Feb")

fn sheet(name: string) {
  read_excel<Count>("out/counts.xlsx", sheet = name) |> derive(month = name)
}

print(union(sheet("Jan"), sheet("Feb")))
```

```text output
+--------+-------+-------+
| branch | units | month |
+--------+-------+-------+
| north  |    10 | Jan   |
| south  |     7 | Jan   |
| north  |    12 | Feb   |
+--------+-------+-------+
```

### Find the values that cannot be read

A value that is not what the type says stops the program at the first one. To see all of them, read the
columns as texts, and ask for those that are there but cannot be converted:

```biggo
type Raw = { id: int, day: string?, level: string? }

read_csv<Raw>("data/readings.csv")
  |> derive(
    bad_day = is_null(try_to_date(day)) and not is_null(day),
    bad_level = is_null(try_to_int(level)) and not is_null(level),
  )
  |> where(bad_day or bad_level)
  |> print()
```

```text output
+----+------------+-------+---------+-----------+
| id | day        | level | bad_day | bad_level |
+----+------------+-------+---------+-----------+
|  2 | 2026-02-30 | 12    | true    | false     |
|  3 | 2026-01-07 | high  | false   | true      |
+----+------------+-------+---------+-----------+
```

If they do not matter, `on_error = "null"`
[makes null of them](05-data-sources.md#values-that-cannot-be-read).

### Make one spelling of many

First the spaces and the capitals, then the names that people use for the same thing. `recode` looks a
value up in a map; its third argument is for a value that is not in there.

```biggo
let typed = from_rows([
  { city: " Bangkok" },
  { city: "BKK" },
  { city: "bangkok " },
  { city: "Chiang  Mai" },
  { city: "chiang mai" },
])
let short = { "bkk": "bangkok", "cnx": "chiang mai" }

typed
  |> derive(plain = lower(trim(regex_replace(city, r"\s+", " "))))
  |> derive(city = title(recode(plain, short, plain)))
  |> count_by(city)
  |> print()
```

```text output
+------------+-------+
| city       | count |
+------------+-------+
| Bangkok    |     3 |
| Chiang Mai |     2 |
+------------+-------+
```

### Take a code apart

A group in parentheses is the part that `regex_extract` gives when its number is asked for. Where the
pattern does not match, the result is null, and stays null in what follows.

```biggo
from_rows([{ code: "TH-10-0045" }, { code: "TH-50-1200" }, { code: "10-0046" }])
  |> derive(
    country = regex_extract(code, r"^([A-Z]{2})-", 1),
    number = to_int(regex_extract(code, r"\d+$")),
  )
  |> print()
```

```text output
+------------+---------+--------+
| code       | country | number |
+------------+---------+--------+
| TH-10-0045 | TH      |     45 |
| TH-50-1200 | TH      |   1200 |
| 10-0046    | null    |     46 |
+------------+---------+--------+
```

If the parts always stand at the same place, `split_part(code, "-", 1)` is simpler.

### Find what is there twice

Count the rows of each key, and keep the keys with more than one:

```biggo
sales
  |> group(region, product)
  |> agg(rows = count(), first_day = min(date), last_day = max(date))
  |> where(rows > 1)
  |> print()
```

```text output
+--------+---------+------+------------+------------+
| region | product | rows | first_day  | last_day   |
+--------+---------+------+------------+------------+
| north  | widget  |    2 | 2026-01-05 | 2026-02-14 |
| south  | widget  |    2 | 2026-01-20 | 2026-03-01 |
+--------+---------+------+------------+------------+
```

A program that relies on there being none can [say so](04-tables.md#checking-a-table):
`assert_unique(sales, region, product)`.

### Keep the newest row of each product

Number the rows of each product from the newest on, and keep the first. The rows stay whole, with all of
their columns:

```biggo
sales
  |> window(by = product, order = desc(date), place = row_number())
  |> where(place == 1)
  |> drop(place)
  |> print()
```

```text output
+------------+--------+---------+-----+-------+
| date       | region | product | qty | price |
+------------+--------+---------+-----+-------+
| 2026-03-01 | south  | widget  |  12 |   2.5 |
| 2026-03-09 | east   | gadget  |   1 |  10.0 |
| 2026-03-15 | north  | gizmo   |   1 | 100.0 |
+------------+--------+---------+-----+-------+
```

With `place <= 3` it is the last three of each. If one column is enough,
`group(product) |> agg(price = arg_max(price, date))` is shorter.

### Fill what is missing

With a fixed value, with the last value before it, or with the mean of its group:

```biggo
type Visit = { day: date, site: string, visits: int? }

read_csv<Visit>("data/visits.csv")
  |> window(by = site, order = day, last = fill_forward(visits), usual = mean(visits))
  |> derive(zero = visits ?? 0, usual = visits ?? usual)
  |> where(site == "a")
  |> print()
```

```text output
+------------+------+--------+------+-------+------+
| day        | site | visits | last | usual | zero |
+------------+------+--------+------+-------+------+
| 2026-01-01 | a    |     10 |   10 |  10.0 |   10 |
| 2026-01-02 | a    |     15 |   15 |  15.0 |   15 |
| 2026-01-03 | a    |   null |   15 |  15.0 |    0 |
| 2026-01-04 | a    |     20 |   20 |  20.0 |   20 |
+------------+------+--------+------+-------+------+
```

### Show each part as a share of the whole

A `window` without `by` sees the whole table. Sorted by size, the running total says which few products
make most of the revenue:

```biggo
sales
  |> group(product)
  |> agg(revenue = sum(qty * (price ?? 0.0)))
  |> window(
    order = desc(revenue),
    share = revenue / sum(revenue),
    together = cumsum(revenue) / sum(revenue),
  )
  |> sort(desc(revenue))
  |> derive(share = format_percent(share, 1), together = format_percent(together, 1))
  |> print()
```

```text output
+---------+---------+-------+----------+
| product | revenue | share | together |
+---------+---------+-------+----------+
| gizmo   |   299.8 | 71.0% | 71.0%    |
| widget  |    82.5 | 19.5% | 90.5%    |
| gadget  |    40.0 | 9.5%  | 100.0%   |
+---------+---------+-------+----------+
```

### Compare each row with the others of its group

```biggo
sales
  |> window(by = region, usual = mean(qty))
  |> where(qty > 2 * usual)
  |> select(date, region, product, qty, usual = round(usual, 1))
  |> print()
```

```text output
+------------+--------+---------+-----+-------+
| date       | region | product | qty | usual |
+------------+--------+---------+-----+-------+
| 2026-03-01 | south  | widget  |  12 |   5.7 |
+------------+--------+---------+-----+-------+
```

### Compare each month with the one before

`lag` is the value of the row before, and `pct_change` the change since then as a share. `cumsum` with
the year in `by` begins anew every January.

```biggo
sales
  |> group(month = start_of_month(date))
  |> agg(units = sum(qty))
  |> window(order = month, before = lag(units), change = pct_change(units))
  |> window(by = year(month), order = month, this_year = cumsum(units))
  |> sort(month)
  |> derive(change = format_percent(change))
  |> print()
```

```text output
+------------+-------+--------+--------+-----------+
| month      | units | before | change | this_year |
+------------+-------+--------+--------+-----------+
| 2025-12-01 |     4 |   null | null   |         4 |
| 2026-01-01 |    13 |      4 | 225%   |        13 |
| 2026-02-01 |    14 |     13 | 8%     |        27 |
| 2026-03-01 |    14 |     14 | 0%     |        41 |
+------------+-------+--------+--------+-----------+
```

The row before is the month before only if no month is missing: `complete`
[adds a row](04-tables.md#rows-for-what-did-not-happen) for those without a sale. With `lag(units, 12)`
each month then stands beside the same one of the year before.

### Count by the day of the week

`day_name` is a text, and would be sorted from Friday to Wednesday. The number of the day puts them in
their order:

```biggo
sales
  |> group(n = weekday(date), day = day_name(date))
  |> agg(orders = count(), units = sum(qty))
  |> sort(n)
  |> drop(n)
  |> print()
```

```text output
+----------+--------+-------+
| day      | orders | units |
+----------+--------+-------+
| Monday   |      3 |    16 |
| Tuesday  |      2 |     4 |
| Friday   |      1 |     2 |
| Saturday |      2 |    10 |
| Sunday   |      2 |    13 |
+----------+--------+-------+
```

### Put clicks together to visits

A new visit begins where somebody was away for more than half an hour. `diff` gives the time since the
row before, which is null for the first one; counting the beginnings up to each row numbers the visits.

```biggo
from_rows([
  { user: "ann", at: @2026-01-05T09:00:00 },
  { user: "ann", at: @2026-01-05T09:10:00 },
  { user: "bo", at: @2026-01-05T09:12:00 },
  { user: "ann", at: @2026-01-05T11:00:00 },
  { user: "ann", at: @2026-01-05T11:05:00 },
])
  |> window(by = user, order = at, away = diff(at))
  |> derive(begins = (away > minutes(30)) ?? true)
  |> window(by = user, order = at, visit = cumsum(if begins { 1 } else { 0 }))
  |> group(user, visit)
  |> agg(from = min(at), clicks = count(), lasted = max(at) - min(at))
  |> print()
```

```text output
+------+-------+---------------------+--------+----------+
| user | visit | from                | clicks | lasted   |
+------+-------+---------------------+--------+----------+
| ann  |     1 | 2026-01-05T09:00:00 |      2 | 00:10:00 |
| bo   |     1 | 2026-01-05T09:12:00 |      1 | 00:00:00 |
| ann  |     2 | 2026-01-05T11:00:00 |      2 | 00:05:00 |
+------+-------+---------------------+--------+----------+
```

### See how many customers come back

Each row gets the month in which its customer came for the first time. The columns are the months since
then:

```biggo
from_rows([
  { customer: "ann", day: @2026-01-05 },
  { customer: "bo", day: @2026-01-20 },
  { customer: "ann", day: @2026-02-11 },
  { customer: "cy", day: @2026-02-02 },
  { customer: "ann", day: @2026-03-01 },
  { customer: "bo", day: @2026-03-09 },
])
  |> window(by = customer, first = start_of_month(min(day)))
  |> derive(after = f"month {months_between(first, day)}")
  |> group(first)
  |> pivot(after, ["month 0", "month 1", "month 2"], count_distinct(customer))
  |> print()
```

```text output
+------------+---------+---------+---------+
| first      | month 0 | month 1 | month 2 |
+------------+---------+---------+---------+
| 2026-01-01 |       2 |       1 |       2 |
| 2026-02-01 |       1 |       0 |       0 |
+------------+---------+---------+---------+
```

### See what changed between two versions of a table

A full join has the rows of both. What is missing on one side is new or gone, and of the others those
are kept that are not the same:

```biggo
type Item = { code: string, name: string, price: decimal }
let old: table<Item> = from_rows([
  { code: "W-01", name: "widget", price: 2.50d },
  { code: "G-07", name: "gadget", price: 10d },
  { code: "Z-99", name: "gizmo", price: 99.90d },
])
let new: table<Item> = from_rows([
  { code: "W-01", name: "widget", price: 2.80d },
  { code: "Z-99", name: "gizmo", price: 99.90d },
  { code: "S-02", name: "sprocket", price: 4d },
])

old
  |> rename(old_name = name, old_price = price)
  |> join(new, on = code, how = "full")
  |> derive(
    change = if is_null(old_name) {
      "new"
    } else if is_null(name) {
      "gone"
    } else if ((name != old_name) or (price != old_price)) ?? false {
      "changed"
    } else {
      "same"
    },
  )
  |> where(change != "same")
  |> select(code, change, old_price, price)
  |> print()
```

```text output
+------+---------+-----------+-------+
| code | change  | old_price | price |
+------+---------+-----------+-------+
| W-01 | changed |       2.5 |   2.8 |
| G-07 | gone    |      10   |  null |
| S-02 | new     |      null |   4   |
+------+---------+-----------+-------+
```

### Write one file for each region

`to_rows` makes a list of a small table, and `each` runs the same step for every one of its rows:

```biggo
each(to_rows(sales |> distinct(region)), fn(row) {
  let its = sales |> where(region == row.region) |> drop(region)
  write_csv(its, f"out/region-{row.region}.csv")
  write_excel(its, "out/regions.xlsx", sheet = row.region)
})
print(list_files("out/region-*.csv"))
```

```text output
["out/region-east.csv", "out/region-north.csv", "out/region-south.csv"]
```

The workbook has a sheet for each region.

### Make a report for last month, or for another one

The program takes the month from the command line, as in `biggo run report.bgo 2026-01`. Without one it
is the last month that is over:

```biggo check
let given = args()
let first = if len(given) > 0 {
  to_date(given[0] + "-01")
} else {
  start_of_month(add_months(today(), -1))
}

sales
  |> where(between(date, first, end_of_month(first)))
  |> group(region, product)
  |> agg(units = sum(qty), totals = true)
  |> write_excel("out/report.xlsx", sheet = format_date(first, "%Y-%m"))
```

### Stop when the data is not what it should be

A check at the top of a program costs a moment, and a wrong number in a report costs more. The program
stops at the first that does not hold, and says why:

```biggo error
sales |> assert_unique(date, region, product)
assert(count(sales |> where(qty < 0)) == 0, "a sale has a negative quantity")
assert(count(sales |> where(date > @2026-03-31)) == 0, "a sale is from the future")
sales |> assert_no_nulls(price)
```

```text output
error: `price` is null in 1 of 10 rows
 --> example.bgo:4:10
  |
4 | sales |> assert_no_nulls(price)
  |          ^^^^^^^^^^^^^^^^^^^^^^
  = first in the row with date = 2026-02-02, region = "south", product = "gadget", qty = 5, price = null
```

### Run a program every morning

This line in the table of `crontab -e` runs a report at six:

```text
0 6 * * *  /home/ann/bin/biggo run /home/ann/reports/daily.bgo || echo "no report today" | mail -s report ann
```

- The paths in a program start from its own folder, so it does not matter where it is started.
- A program that stops with an error ends with a status other than 0, for which the `||` waits. The
  error itself goes to standard error.
- A file is written under its name only once it is whole. If the program stops, the report of
  yesterday is still there.
- For a machine without biggo, [`biggo build`](07-tools.md#biggo-build) makes one executable of the
  program.

## Also answered

| How do I ... | |
| --- | --- |
| take the first two of each group | [window](04-tables.md#window) |
| use the price that held on a day | [The nearest row: asof](04-tables.md#the-nearest-row-asof) |
| find the customers without an order | [join](04-tables.md#join) |
| get a row for a month without sales | [Rows for what did not happen](04-tables.md#rows-for-what-did-not-happen) |
| add up the last seven days | [The last days: over](04-tables.md#the-last-days-over) |
| turn rows into columns, or columns into rows | [Reshaping](04-tables.md#reshaping-pivot-unpivot-explode) |
| add a line with the total | [Totals](04-tables.md#totals) |
| put numbers into ranges | [Labels for codes and ranges](04-tables.md#labels-for-codes-and-ranges) |
| read `1.234,50 €`, or `31/12/2569` | [Numbers and dates in another form](05-data-sources.md#numbers-and-dates-in-another-form) |
| read a file with a title above the table | [Titles, no header, and other words for null](05-data-sources.md#titles-no-header-and-other-words-for-null) |
| read Thai text that comes out as strange letters | [Other delimiters and encodings](05-data-sources.md#other-delimiters-and-encodings) |
| read times of another time zone | [Times with an offset from UTC](05-data-sources.md#times-with-an-offset-from-utc) |
| take values out of JSON | [Objects and lists inside them](05-data-sources.md#objects-and-lists-inside-them) |
| ask a database | [SQLite](05-data-sources.md#sqlite), [PostgreSQL](05-data-sources.md#postgresql), [MySQL](05-data-sources.md#mysql-and-mariadb) |
| put a program between other commands | [Standard input and standard output](05-data-sources.md#standard-input-and-standard-output) |
| test my own functions | [biggo test](07-tools.md#biggo-test) |
| see why a program is slow | [Where the time goes](07-tools.md#where-the-time-goes) |
