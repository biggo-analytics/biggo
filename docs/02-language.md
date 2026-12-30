# The language

This page explains the syntax and semantics of the parts of the biggo language that do not involve
tables: values, variables, operators, `if`, `match`, functions, lambdas, lists, records, maps and
`import`. Tables are covered in [Working with tables](04-tables.md), and the details of types are in
[The type system](03-types.md).

Every example in the documentation is actually run during `cargo test`. The output you see is the
real output.

## Program structure

A program is a sequence of *statements*, of which there are 5 kinds:

| Statement | Example |
| --- | --- |
| `import` | `import "lib/shapes.bgo"`, `import "lib/shapes.bgo" as shapes` |
| `type` | `type Sale = { region: string, qty: int }` |
| `let` | `let total = 10` |
| `fn` | `fn double(n: int) -> int { n * 2 }` |
| expression | `print(total)` |

A program runs from top to bottom. There is no `main` function.

### Where a statement ends

A statement ends at the end of the line. There is no `;`. A statement continues onto the next line
when it is clearly not finished, that is, when:

- it is inside `(...)` or `[...]` brackets that are not closed yet
- the line ends with an operator, such as `1 +`
- the next line starts with an operator, such as `|>` `+` `and` `??` `.`

```biggo
let total = 1 +
  2
let longer = [1, 2, 3]
  |> map(fn(n) { n * total })
  |> fold(0, fn(sum, n) { sum + n })
print(total, longer)
```

```text output
3 18
```

The exceptions are `-`, `(` and `[`: at the start of a line they always begin a new statement,
because each of the three can start an expression by itself (`-x`, `(a + b)`, `[1, 2]`).

### A value that nothing uses

A statement that only computes a value does nothing, so it is an error. Most often a `print` is
missing, or the line was meant to go on:

```biggo error
let price = 100
let fee = 5
let total = price
  - fee
total == 95
print(total)
```

```text output
error: this value is not used, as a line that begins with `-` starts a new statement; to go on from the line above, put the whole expression in parentheses, or move the `-` to the end of the line above
 --> example.bgo:4:3
  |
4 |   - fee
  |   ^^^^^

error: this comparison is not used; `==` compares, and `let name = value` gives a name a value
 --> example.bgo:5:1
  |
5 | total == 95
  | ^^^^^^^^^^^
```

The same goes for a statement inside a block, except the last one, whose value is that of the block.
At the prompt of the REPL a value is shown, so it is used.

### comment

`//` to the end of the line is a comment. There are no multi-line comments.

The lines right above a `fn`, `let` or `type` say what it is for. An editor shows them wherever the
name is used, and `:help due` at the prompt of the REPL prints them:

```biggo
// What a customer pays, with the tax.
//
// `discount` is a share of the price, such as 0.1.
fn due(price: decimal, discount: decimal = 0d) -> decimal {
  price * (1d - discount) * 1.07d
}
print(due(200d, discount = 0.5d))
```

```text output
107
```

An empty line between the comment and the declaration keeps the two apart.

## Basic values

```biggo
print(42, 1_000_000, 3.14, 2.5e3)
print(19.99d)
print("hello", "tab\there", "quote: \"x\"")
print(true, false, null)
print(@2026-01-31, @2026-01-31T18:30:00)
```

```text output
42 1000000 3.14 2500.0
19.99
hello tab	here quote: "x"
true false null
2026-01-31 2026-01-31T18:30:00
```

| Type | Literal | Notes |
| --- | --- | --- |
| `int` | `42`, `1_000_000` | 64-bit integer. `_` can separate digits |
| `float` | `3.14`, `2.5e3` | 64-bit floating point (IEEE 754) |
| `decimal` | `19.99d`, `5d` | Exact decimal with 6 decimal places. Ends with `d` |
| `string` | `"text"`, `f"{n} rows"`, `r"\d+"` | UTF-8. Supported escapes: `\n` `\t` `\r` `\0` `\\` `\"` `` \` ``, and `\u{e3f}` for the character with that number in Unicode, here `฿`. More under [Strings](#strings) |
| `bool` | `true`, `false` | |
| `date` | `@2026-01-31` | A calendar date. It must be a date that exists. The `@` tells it from a subtraction |
| `datetime` | `@2026-01-31T18:30:00` | Seconds are optional. Up to 6 digits of fractional seconds. No time zone |
| null | `null` | "No value". Allowed only with a type that ends in `?` |

`duration` (a span of time) has no literal. You create one with the functions `days(n)`, `hours(n)`,
`minutes(n)`, `seconds(n)`, or by subtracting two datetime values. See
[The type system](03-types.md#dates-and-times-date-datetime-duration).

### Strings

With an `f` before its quotes, a string has values in it. Each stands in braces:

```biggo
let region = "north"
let units = [5, 7]
print(f"{region}: {len(units)} orders, {sum(units)} units")
print(f"{@2026-01-31}: {format_number(sum(units) * 99.5, 2, ",")} baht")
print(f"{{region}} stands for {region}")
```

```text output
north: 2 orders, 12 units
2026-01-31: 1,194.00 baht
{region} stands for north
```

- A value is any expression. In a table operation it can read columns:
  `derive(label = f"{region}: {qty}")`.
- It is written as `to_string` writes it. For another form use
  [`format_number`, `format_percent` or `format_date`](06-builtins.md#string).
- A value that can be null is an error before the program runs. Say what stands in the text then:
  `{name ?? "-"}`, or `{to_string(qty) ?? "-"}` for what is not a string.
- A brace of the text is written twice: `{{` and `}}`.

A text of several lines stands between `"""`:

```biggo
let query = """
  select region, sum(qty) as units
    from sales
   group by region
  """
print(query)
```

```text output
select region, sum(qty) as units
  from sales
 group by region
```

- The text begins in the line after the quotes that open it, and those that close it stand in a line
  of their own. The line break before them does not belong to the text.
- The space before the closing quotes is taken off every line, so that the text can be set in with
  the program around it. A line with less space than that is an error.
- A `"` needs no backslash in it. With an `f` before the quotes, it has values in it too.

In a raw string, with an `r` before the quotes, a backslash is only a backslash, as in the pattern
`r"\d+"`. It ends at the first `"`, or in `r"""` at the first `"""`.

## Variables

`let` binds a name to a value. The value of a variable cannot change (there is no reassignment), but
you can declare the same name again, which creates a new variable that shadows the old one.

```biggo
let price = 100
let price = price * 1.07      // a new variable, computed from the old one
let label: string = "total"   // you can state the type
let nothing: int? = null      // null always needs a type
print(label, price, nothing)
```

```text output
total 107.0 null
```

Usually you do not need to write the type, because the compiler infers it from the value. You must
write it when the value does not determine the type fully, such as `null` or the empty list `[]`.

## Operators

Listed from the tightest binding to the loosest:

| Level | Operator | Meaning | Associativity |
| --- | --- | --- | --- |
| 1 | `f(x)` `x.name` `x[i]` | function call, field, index | left to right |
| 2 | `-x` | negative value | |
| 3 | `*` `/` `%` | multiply, divide, remainder | left to right |
| 4 | `+` `-` | add, subtract | left to right |
| 5 | `??` | if the left side is null, use the right side | right to left |
| 6 | `==` `!=` `<` `<=` `>` `>=` `in` `not in` | comparison, membership in a list | cannot be chained |
| 7 | `not` | logical negation | |
| 8 | `and` | logical and | left to right |
| 9 | `or` | logical or | left to right |
| 10 | `\|>` | pass a value into a function | left to right |

```biggo
print(1 + 2 * 3, (1 + 2) * 3, -2 * 3, 10 - 4 - 3)
print(7 / 2, 6 / 3, 7 % 3, -7 % 3, 7.5 % 2)
print(not true or true, 1 < 2 and 2 < 3)
print("data" + "base", [1, 2] + [3])
print(3 in [1, 2, 3], "x" not in ["a", "b"])
```

```text output
7 9 -6 3
3.5 2.0 1 -1 1.5
true true
database [1, 2, 3]
true true
```

Rules worth knowing:

- **`/` always gives a `float`**, even when the division is exact (`6 / 3` is `2.0`). If you want an
  integer, use `to_int(a / b)`. The exception is when the dividend or the divisor is a `decimal`:
  the result is then a `decimal`.
- **An `int` that overflows stops the program**. It does not wrap around silently:
  `9223372036854775807 + 1` is the runtime error `integer overflow`, and `x % 0` is
  `division by zero`. Dividing a `float` by zero gives `inf`.
- **Comparisons cannot be chained**: `1 < x < 10` is a syntax error. Write `1 < x and x < 10`.
- `+` also puts two strings together, and two lists. `f"{a} {b}"` does it with values of any type.
- You can mix `int` and `float`. The `int` side is converted to `float` automatically. The full
  rules are in [The type system](03-types.md#automatic-conversions).
- `and` / `or` evaluate the right side only when necessary.
- **`x in list`** is true when the list has a value equal to `x`, and `x not in list` is the
  opposite. The list can be written out or be any `list` value of the program. In a table
  operation `x` can be a column, but the list cannot depend on one:
  `where(region in ["north", "east"])`. Like `==`, a null `x` gives null.

## null

A value that "may be missing" has a type that ends in `?`, such as `int?`. The rule for null is the
same as in SQL: **a computation that involves null gives null**.

```biggo
let n: int? = null
print(n + 1, n > 1, upper("a") + (if is_null(n) { "!" } else { "?" }))
print(n ?? 0, is_null(n), not is_null(n))
// and / or can know the answer even when the other side is null
print(false and n > 1, true or n > 1, true and n > 1)
```

```text output
null null A!
0 true false
false true null
```

There are two tools for handling null:

- `a ?? b`: uses `a` if it is not null, otherwise uses `b` (the result is not null if `b` is not
  null)
- `is_null(a)`: always gives `true`/`false`

There are also two things that are not allowed, which the compiler checks for you:

```biggo error
let n: int? = null
if n > 1 { print("big") }
```

```text output
error: this condition can be null; say what null means, with the condition in parentheses, for example `(a > b) ?? false`
 --> example.bgo:2:4
  |
2 | if n > 1 { print("big") }
  |    ^^^^^
```

The condition of an `if` must be a `bool` that is not null. The program has to say for itself what
null means, for example `if (n > 1) ?? false { ... }`. The parentheses are needed, because `??`
binds more tightly than a comparison.

```biggo error
let n: int? = null
print(n == null)
```

```text output
error: comparing with `null` always gives null; use `is_null(...)` to test for null
 --> example.bgo:2:7
  |
2 | print(n == null)
  |       ^^^^^^^^^
```

By the rule above, `x == null` always gives null, which is almost never what you intend, so it is an
error at compile time.

## if

`if` is an expression: it has a value, and that value is the value of the branch that is chosen.

```biggo
let qty = 7
let size = if qty == 0 {
  "none"
} else if qty < 5 {
  "small"
} else {
  "large"
}
print(size, if qty > 5 { 1 } else { 2.5 })
```

```text output
large 1.0
```

Every branch must have a compatible type (`1` and `2.5` combine into `float`; a value and `null`
combine into a type with `?`). An `if` without an `else` has no value. Use it only for side effects
such as `print`.

## match

`match` compares a value against patterns, one arm at a time from top to bottom, and gives the value
of the first arm that matches.

```biggo
fn size(qty: int) -> string {
  match qty {
    < 0 => "returned"
    0 => "none"
    1 | 2 | 3 => "a few"
    4 to 99 => "many"
    _ => "a lot"
  }
}
print(map([0, 2, 50, -1, 500], size))
```

```text output
["none", "a few", "many", "returned", "a lot"]
```

| Pattern | Matches |
| --- | --- |
| `5`, `"north"`, `true`, `@2026-01-01`, `null` | that value |
| `1 to 9` | the values from 1 to 9, both of them included |
| `< 5`, `<= 5`, `> 5`, `>= 5` | the values of which the comparison is true |
| `_` | every value |
| `n` | every value, which the arm can then call `n` |
| `{ qty: 0, region }` | a record whose fields match; see below |
| `1 \| 2` | what one of the patterns matches |

Arms are separated by a newline or `,`. The matched value is computed once, no matter how many arms
there are. Ranges and comparisons work on numbers, strings, dates and datetimes.

**An arm has to be there for every value.** The checker looks at what the patterns take together, so
that `_` is only needed when something is left:

```biggo error
fn grade(score: int) -> string {
  match score { < 50 => "fail", 50 to 89 => "pass", > 90 => "excellent" }
}
```

```text output
error: this `match` does not cover every value, such as `90`; add a `_ => ...` arm
 --> example.bgo:2:9
  |
2 |   match score { < 50 => "fail", 50 to 89 => "pass", > 90 => "excellent" }
  |         ^^^^^
```

A pattern of which nothing is left is an error too, as in
`match qty { 1 to 5 => "a", 3 => "b", ... }`.

A null value does not match any literal, range or comparison. It matches only `null`, `_` and a
name. Below an arm `null => ...`, a name stands for a value that is not null:

```biggo
fn label(score: int?) -> string {
  match score {
    null => "no score"
    100 => "perfect"
    n => f"{100 - n} points lost"
  }
}
print(label(null), label(100), label(55))
```

```text output
no score perfect 45 points lost
```

### Conditions

A condition can stand after the pattern. The arm is then only taken where the condition is true, and
the arms below have to cover the values again:

```biggo
fn packs(qty: int) -> string {
  match qty {
    0 => "none"
    n if n % 12 == 0 => f"{div(n, 12)} dozen"
    n => f"{n} pieces"
  }
}
print(map([0, 7, 24], packs))
```

```text output
["none", "7 pieces", "2 dozen"]
```

A name in a pattern is always a new one. To compare with a variable, write a condition:

```biggo error
let limit = 10
print(match 7 { limit => "at the limit", _ => "somewhere else" })
```

```text output
error: a name in a pattern stands for any value, and `limit` is a variable already; to compare with it write `x if x == limit`
 --> example.bgo:2:17
  |
2 | print(match 7 { limit => "at the limit", _ => "somewhere else" })
  |                 ^^^^^
```

### Records in patterns

`{ field: pattern }` matches a record whose field matches. A field by itself, as in `{ days }`,
gives the arm the value of the field under its own name. Fields that the pattern leaves out can be
anything.

```biggo
type Order = { region: string, express: bool, days: int? }
fn delivery(order: Order) -> string {
  match order {
    { days: null } => "not known yet"
    { region: "north" | "south", express: true } => "tomorrow"
    { express: true, days: d } => f"in {div(d, 2)} days"
    { days } => f"in {days} days"
  }
}
print(delivery({ region: "north", express: true, days: 6 }))
print(delivery({ region: "east", express: true, days: 6 }))
print(delivery({ region: "east", express: false, days: 6 }))
```

```text output
tomorrow
in 3 days
in 6 days
```

A record that is written out right after `match` compares several values at once:

```biggo
fn fizzbuzz(n: int) -> string {
  match { three: n % 3, five: n % 5 } {
    { three: 0, five: 0 } => "fizzbuzz"
    { three: 0 } => "fizz"
    { five: 0 } => "buzz"
    _ => to_string(n)
  }
}
print(join(map(range(1, 16), fizzbuzz), " "))
```

```text output
1 2 fizz 4 buzz fizz 7 8 fizz buzz 11 fizz 13 14 fizzbuzz
```

You can also use `match` in column expressions, with all of these patterns. See
[Working with tables](04-tables.md#column-expressions).

## block

`{ ... }` is a block: a sequence of statements with its own variable scope. The value of a block is
the value of its last expression.

```biggo
let area = {
  let width = 3
  let height = 4
  width * height
}
print(area)
```

```text output
12
```

Variables in a block are not visible from outside. A function body and the branches of an `if` are
blocks too. The language has no `return`: a function gives the value of the last expression in its
body.

## Functions

```biggo
fn area(width: float, height: float) -> float {
  width * height
}

// the result type is optional: the compiler works it out from the function body
fn show(name: string, size: float) {
  print(name, "has area", size)
}

show("room", area(3, 4.5))
// you can pass arguments by name, in any order, but they must come after the positional arguments
print(area(height = 2, width = 10), area(10, height = 2))
```

```text output
room has area 13.5
20.0 20.0
```

- A parameter must always state its type.
- The result type (`-> T`) can be omitted, except that a function that calls itself (recursive) must
  state it.
- A function that has no value (one that ends with `print`, for example) needs no `->`.
- `area(3, 4.5)`: `3` is an `int` but the parameter is a `float`, so it is converted automatically.

### Default values

A parameter can have a default, which it takes in a call that leaves it out:

```biggo
fn greet(name: string, greeting: string = "hello", marks: int = 1) -> string {
  greeting + ", " + name + repeat("!", marks)
}

print(greet("Ann"), greet("Bo", "hi"), greet("Cy", marks = 3))
```

```text output
hello, Ann! hi, Bo! hello, Cy!!!
```

- The parameters with a default come after those without. A call gives the ones it wants from
  the left, or picks one by name, as `marks = 3` does above.
- A default is a value written out: a number, a string, `true`, `null`, a date, or a list, a
  record or a map of those. It cannot be computed, so it is the same wherever the function is
  called from.
- A function that is passed as a value, as in `map(xs, greet)`, is called with all of its
  arguments.

### Name visibility

A top-level function can be called from anywhere in the file, even if it is declared further down.
But **a function sees only the variables declared before it in the file**.

```biggo
let rate = 0.07
print(with_tax(100))        // you can call it before it is declared

fn with_tax(amount: float) -> float { amount * (1 + rate) }
```

```text output
107.0
```

If a function is above a variable that it uses, the compiler rejects it:

```biggo error
fn with_tax(amount: float) -> float { amount * (1 + rate) }
let rate = 0.07
```

```text output
error: undefined name `rate`
 --> example.bgo:1:53
  |
1 | fn with_tax(amount: float) -> float { amount * (1 + rate) }
  |                                                     ^^^^
```

This rule prevents almost every mistake. One case is left that has to wait until run time:
*calling* a function before the `let` of a variable it uses has run:

```biggo error
print(with_tax(100))        // rate has no value yet at this point
let rate = 0.07
fn with_tax(amount: float) -> float { amount * (1 + rate) }
```

```text output
error: `rate` is used before it has a value
 --> example.bgo:3:53
  |
3 | fn with_tax(amount: float) -> float { amount * (1 + rate) }
  |                                                     ^^^^
```

A safe approach: declare constants at the top, then the functions, and then the code that calls
them.

### recursion

```biggo
fn factorial(n: int) -> int {
  if n <= 1 { 1 } else { n * factorial(n - 1) }
}
fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
print(factorial(20), fib(20))
```

```text output
2432902008176640000 6765
```

Calls can nest 100,000 levels deep. Beyond that the program stops with
`stack overflow: the program recurses too deeply`. The language has no `for`/`while` loops:
repeated work uses `map`, `filter`, `fold`, `each` on a list (see below) or recursion.

### Functions inside functions

You can declare a `fn` inside a block. The inner function sees the variables of the outer function
(a closure).

```biggo
fn total_with_fee(amounts: list<float>, fee: float) -> float {
  fn add_fee(amount: float) -> float { amount + fee }
  fold(map(amounts, add_fee), 0.0, fn(sum, x) { sum + x })
}
print(total_with_fee([10, 20.5], 1))
```

```text output
32.5
```

### Functions for values of any type

A function can leave open which types it is for. It has names for them, between `<` and `>` after
its own name, and each call decides what they stand for:

```biggo
fn first_of<T>(xs: list<T>) -> T? {
  if len(xs) == 0 { null } else { xs[0] }
}
print(first_of([3, 4]), first_of(["a", "b"]))

// two names, for types that need not be the same
fn pairs<A, B>(xs: list<A>, f: fn(A) -> B) -> list<{ from: A, to: B }> {
  map(xs, fn(x) { { from: x, to: f(x) } })
}
print(pairs([1, 2], fn(n) { n * 1.5 }))

// tables of any kind of row that has a column `qty`
fn with_share<T>(t: table<T>) {
  t |> window(total = sum(qty)) |> derive(share = qty / total) |> drop(total)
}
from_rows([{ region: "north", qty: 3 }, { region: "south", qty: 1 }]) |> with_share() |> print()
```

```text output
3 a
[{from: 1, to: 1.5}, {from: 2, to: 3.0}]
+--------+-----+-------+
| region | qty | share |
+--------+-----+-------+
| north  |   3 |  0.75 |
| south  |   1 |  0.25 |
+--------+-----+-------+
```

In the first call `T` is `int`, and the result can be used as an `int?`. In the second one it is
`string`. Where the arguments do not say what a name stands for, the call does:

```biggo continue
print(first_of<int>([]) ?? 0)
```

```text output
0
```

The function may do whatever works for the types that it is called with. If something does not, the
call is an error, and the note says which part of the function is behind it:

```biggo error
fn twice<T>(x: T) { x * 2 }
print(twice(4), twice(1.5), twice("a"))
```

```text output
error: `twice` cannot be used with `T` = string: cannot apply `*` to string and int; `to_int(s)` and `to_float(s)` make a number of a string, and `to_string(x)` a string of a number
 --> example.bgo:2:29
  |
2 | print(twice(4), twice(1.5), twice("a"))
  |                             ^^^^^
  = in `twice`, at example.bgo:1: fn twice<T>(x: T) { x * 2 }
```

- A mistake that has nothing to do with the types is reported even if nothing calls the function.
- A name stands for one type in a call. If two arguments give it different ones, it is the type
  that has room for both, as `float` has for an `int` and a `float`.
- It can be used on [columns](04-tables.md#your-own-functions-on-columns), like any other function.
- Passed on as a value, as in `map(xs, twice)`, it is for the types that are wanted there. Where
  none are, wrap it in a function that says which: `let f = fn(x: int) { twice(x) }`.
- Only a function at the top of a file can have names for types. A lambda and a function inside a
  function can use those of the function around them.

## lambda and functions as values

A `fn(...) { ... }` without a name is a lambda: a function that is a value. You can store it in a
variable, pass it as an argument, or return it from another function.

```biggo
let double = fn(x: int) -> int { x * 2 }
print(double(21))

// a function type is written fn(parameter types) -> result type
fn twice(f: fn(int) -> int, x: int) -> int { f(f(x)) }

// a lambda passed as an argument needs no types: they come from the parameter that receives it
print(twice(double, 3), twice(fn(n) { n + 1 }, 3))

// a function that returns a function: the lambda remembers the variables around it
fn adder(amount: int) -> fn(int) -> int {
  fn(n) { n + amount }
}
let add5 = adder(5)
print(add5(1), map([1, 2, 3], add5))
```

```text output
42
12 5
6 [6, 7, 8]
```

You can omit the parameter types of a lambda when the context already determines them, that is,
when the lambda:

- is an argument of a function whose parameter has a function type (including `map`, `filter`,
  `fold`, `each`)
- is the value of a `let` that states a type
- is the last value of a function whose declared result type is a function

Anywhere else you must write them yourself:

```biggo error
let inc = fn(x) { x + 1 }
```

```text output
error: cannot tell the type of `x` here; write it, as in `x: int`
 --> example.bgo:1:14
  |
1 | let inc = fn(x) { x + 1 }
  |              ^
```

A function declared with a name can also be used as a value (`map(xs, double)`), but **a built-in
function cannot be used as a value**. Wrap it in a lambda: `map(names, fn(s) { upper(s) })`.

## list

A list is a sequence of values of the same type, written in `[...]`. Its type is `list<T>`.

```biggo
let primes = [2, 3, 5, 7, 11]
print(primes[0], primes[-1], len(primes))      // a negative index counts from the end
print(primes + [13], range(5), range(2, 6))

print(map(primes, fn(p) { p * p }))
print(filter(primes, fn(p) { p % 4 == 3 }))
print(fold(primes, 0, fn(sum, p) { sum + p }))
each(filter(primes, fn(p) { p > 6 }), fn(p) { print("big prime:", p) })

let empty: list<string> = []
print(empty, len(empty), [1, 2.5], [1, null])
```

```text output
2 11 5
[2, 3, 5, 7, 11, 13] [0, 1, 2, 3, 4] [2, 3, 4, 5]
[4, 9, 25, 49, 121]
[3, 7, 11]
28
big prime: 7
big prime: 11
[] 0 [1.0, 2.5] [1, null]
```

| Function | Result |
| --- | --- |
| `len(xs)` | the number of elements |
| `xs[i]` | element number `i`, counting from 0; `-1` is the last one; out of range is a runtime error |
| `xs + ys` | a new list, the two concatenated |
| `range(n)`, `range(a, b)` | `[0, ..., n-1]`, `[a, ..., b-1]` (at most 10 million elements) |
| `map(xs, f)` | the list of `f(x)` |
| `filter(xs, f)` | only the elements for which `f(x)` is `true` |
| `fold(xs, start, f)` | starts from `start`, then `acc = f(acc, x)` one element at a time |
| `each(xs, f)` | calls `f(x)` one element at a time for its side effects; has no value |

The elements of a list must be data: numbers, strings, dates, records, maps or lists, which can be
nested. A list cannot hold functions or tables. A value of any type cannot be changed after it is
created, so functions such as `+` and `map` always create a new list.

`fold` needs a `start` with a definite type, and the function must return the same type as `start`:
to accumulate a `float`, start with `0.0`, not `0`.

## record

A record is a value with named fields. Write it as `{ name: value, ... }` and read a field with `.`.

```biggo
let ann = { name: "Ann", age: 31, tags: ["admin", "dev"] }
print(ann, ann.name, ann.age + 1, ann.tags[0])

type Point = { x: float, y: float }
fn norm(p: Point) -> float { sqrt(p.x * p.x + p.y * p.y) }
print(norm({ x: 3, y: 4 }))

let points: list<Point> = [{ x: 1, y: 2 }, { x: 0.5, y: 0 }]
print(map(points, fn(p) { p.x + p.y }))
```

```text output
{name: "Ann", age: 31, tags: ["admin", "dev"]} Ann 32 admin
5.0
[3.0, 0.5]
```

The type of a record is the list of its fields with their types, in order: `{ x: float, y: float }`.
Two record types are the same type when their fields have the same names, in the same order, with
matching types. A record that is *written out directly* (`{ x: 3, y: 4 }`) is converted field by
field to fit the type that is required, for example `3` becomes `3.0` above.

A record does not change once it is made. `{ ...r, name: value }` makes another from it: the
fields of `r`, where a field that is named takes the new value, and a name that `r` does not
have is one field more.

```biggo
let ann = { name: "Ann", age: 31 }
let older = { ...ann, age: ann.age + 1 }
print(older, ann)
print({ ...ann, age: "thirty-one", city: "Bangkok" })

let people = [ann, { name: "Bo", age: 17 }]
print(map(people, fn(p) { { ...p, adult: p.age >= 18 } }))
```

```text output
{name: "Ann", age: 32} {name: "Ann", age: 31}
{name: "Ann", age: "thirty-one", city: "Bangkok"}
[{name: "Ann", age: 31, adult: true}, {name: "Bo", age: 17, adult: false}]
```

The new value of a field may have another type than the old one, as `age` has in the second
`print`: the type of the result is worked out from what is written.

A table row is also a record: `to_rows(table)` gives a `list` of records, and `from_rows(list)`
creates a table from a list of records. See
[Working with tables](04-tables.md#tables-and-lists-of-records).

## map

A map pairs keys with values. Write it as `{ key: value, ... }`, where each key is a literal. Its
type is `map<K, V>`.

```biggo
let stock = { "tea": 4, "cake": 0 }
print(stock["tea"], stock["milk"], stock["milk"] ?? 0)   // a missing key gives null

let more = put(put(stock, "milk", 9), "tea", 5)          // put returns a new map
print(more, stock)
print(keys(more), values(more), len(more), has_key(more, "milk"))

// an empty map needs a type
let none: map<string, int> = {}
let counts = fold(["a", "b", "a"], none, fn(seen, word) {
  put(seen, word, (seen[word] ?? 0) + 1)
})
print(counts)
```

```text output
4 null 0
{"tea": 5, "cake": 0, "milk": 9} {"tea": 4, "cake": 0}
["tea", "cake", "milk"] [5, 0, 9] 3 true
{"a": 2, "b": 1}
```

- A key is a `string`, `int`, `bool` or `date`; a value is data of any type (the same as the
  elements of a list).
- `m[key]` has the type `V?`: it is null when the key is not there. Use `??` to set a default value.
  In a query the key can be a column, and [`recode`](06-builtins.md#codes-and-ranges) does the same
  with a default.
- A map remembers the order in which its keys were first inserted. `keys`, `values` and printing
  follow that order.
- `put` does not modify the original map. It returns a new map. Where nothing else holds the original,
  as in the `fold` above, nothing has to be copied for that, so a map of many thousand keys can be built
  one `put` at a time.

A `{ ... }` that starts with `name:` is a record, one that starts with `literal:` is a map, and
anything else is a block. So the keys of a map that is written out directly must be literals. If a
key comes from a variable, use `put`.

## pipeline

`a |> f(b, c)` means exactly the same as `f(a, b, c)`: the value on the left is the first argument.
The right side of `|>` must be a function call.

```biggo
fn bounded(x: int, low: int, high: int) -> int {
  if x < low { low } else if x > high { high } else { x }
}
print(15 |> bounded(0, 10))
[3, 1, 2]
  |> map(fn(n) { n * 10 })
  |> filter(fn(n) { n > 10 })
  |> print()
```

```text output
10
[30, 20]
```

`|>` binds the loosest, so the whole expression on the left is the value that is passed:
`1 + 2 |> print()` prints `3`.

## import

`import "path"` brings in the top-level definitions (variables, functions, types) of another file.
The path is relative to the location of the file that contains the `import`.

The file [`lib/geometry.bgo`](lib/geometry.bgo):

```biggo check
type Rect = { width: float, height: float }

fn area(rect: Rect) -> float { rect.width * rect.height }

let unit_square: Rect = { width: 1, height: 1 }
```

A program that uses it:

```biggo
import "lib/geometry.bgo"

let door: Rect = { width: 0.9, height: 2.0 }
print(area(door), area(unit_square))
```

```text output
1.8 1.0
```

- `import` must be at the top of the file, before any other statement.
- An imported file is *run* once (its top-level statements really execute, including `print`),
  before the file that imports it. It runs only once, no matter how many places import it.
- All the files are checked before the first of them runs, so an error in any of them stops the
  program before it has done anything.
- The paths of data files in an imported file are relative to the location of that file itself.
- A circular import (A imports B, B imports A) is an error, and so is a file larger than 16 MB.
- `biggo build` also bundles the imported files into the executable.

### A name for the file

`import "path" as name` keeps the names of the file apart from yours. They are reached through the
name that you give the file, which may be used for a function, a variable or a type:

```biggo
import "lib/geometry.bgo" as geometry

let area = 25.0
let rug: geometry.Rect = { width: 2.0, height: 1.5 }
print(geometry.area(rug), geometry.area(rug) / area)
print(map([rug, geometry.unit_square], geometry.area))
```

```text output
3.0 0.12
[3.0, 1.0]
```

It is the better choice for a file that several programs share: it can declare a name more without
getting in the way of a program that has this name already, and the reader of the program sees where
a function comes from.

- The name belongs to the file that contains the `import`. Another file that needs `geometry.bgo`
  imports it itself, and may call it something else. It is still run only once.
- Without `as`, the files of a program share one scope: the names from an imported file, including
  those from the files that it imports without `as` in turn, can be used directly. A name that is
  declared again later shadows the earlier one.
- A file imported with `as` has a scope of its own. It sees what it declares and imports itself, and
  nothing of the file that imports it.

## Names

The names of variables, functions, types and columns start with a letter or `_`, followed by
letters, digits or `_`. Letters are Unicode letters, so you can use Thai, as the example below does.

```biggo
let ยอดขาย = [120, 80]
let ภาษี = fn(ยอด: int) -> float { ยอด * 0.07 }
print(map(ยอดขาย, ภาษี))

// a name that contains spaces or clashes with a keyword goes inside backticks
let `unit price` = 2.5
print(`unit price` * 4)
```

```text output
[8.4, 5.6000000000000005]
10.0
```

In backticks, a line break, a backtick and a backslash are written `\n`, `` \` `` and `\\`, as in a
string: a column with the header `Price`, a line break and `(THB)` is `` `Price\n(THB)` ``.

Keywords: `let` `fn` `type` `import` `if` `else` `match` `and` `or` `not` `in` `true` `false` `null`

The name of a built-in function (such as `print`, `sum`, `map`, `where`) cannot be used to name a
function, but it can be used as the name of a variable or a column, because a built-in function is
always called in the form `name(...)`, which can be told apart from a variable.

## Errors at run time

Most errors are caught at compile time. The rest, which can only be known at run time, stop the
program and report the location:

```biggo error
fn bucket(id: int, buckets: int) -> int {
  id % buckets
}
print("before")
print(bucket(7, 0))
```

```text output
before
error: division by zero
 --> example.bgo:2:3
  |
2 |   id % buckets
  |   ^^^^^^^^^^^^
```

A query runs when its result is needed, which can be far from where it is written. Its error points at
the expression that failed, with the values that it read in the first row that it failed for, what could
be written instead, and the line at which the query ran:

```biggo error
let orders = from_rows([{ id: 1, paid: "250" }, { id: 2, paid: "1,200" }])
let amounts = orders |> derive(amount = to_int(paid))

print(amounts |> agg(total = sum(amount)))
```

```text output
error: cannot convert '1,200' to an int
 --> example.bgo:2:41
  |
2 | let amounts = orders |> derive(amount = to_int(paid))
  |                                         ^^^^^^^^^^^^
  = in the row with paid = "1,200"
  = `try_to_int` gives null instead, and `parse_number` reads it as 1200.0
  = the query runs at line 4
```

The runtime errors of the language (not counting those that come from data, such as a missing file
or a value of the wrong type in a CSV):

| Error | When it happens |
| --- | --- |
| `integer overflow` | the result of `+` `-` `*` or `-x` on an `int` exceeds 64 bits |
| `division by zero` | `%` by zero, or `/` `%` of a `decimal` by zero |
| `decimal overflow` | the result of a `decimal` exceeds 38 digits |
| `index ... is out of range` | a list index is out of range |
| `stack overflow` | function calls nest more than 100,000 levels deep |
| `assertion failed` | an `assert` / `assert_eq` fails |
| `... is used before it has a value` | a top-level variable is read before its `let` has run |

A program that ends with an error exits with exit code 1. Everything it printed before that is still
there in full.
