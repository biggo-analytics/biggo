# Architecture

This page explains how `biggo` works inside, for people who will read or change the source code.
The compiler and execution engine span eight Rust crates in `crates/`. Two WGSL shaders
handle selected integer operations on compatible compute devices.

## Overview

A biggo program has two worlds that work very differently:

- **Ordinary code** (variables, functions, `if`, lists) is translated to bytecode and run on a
  virtual machine one instruction at a time.
- **Tables** are translated to a *plan* (logical plan), which is optimized and then run by an engine
  that processes batches of columns and distributes eligible work across CPU cores and GPUs.

The type checker is what separates these two worlds, at compile time.

```text
source (.bgo)
   │  lexer + parser                          biggo-syntax
   ▼
  AST ───────────────► formatter              biggo-fmt
   │  type checker                            biggo-types
   ▼
  HIR  (names bound, types complete, table operations have a plan node attached)
   │  bytecode compiler                       biggo-eval
   ▼
bytecode ── VM ──► values (int, string, list, record, closure, ...)
              │
              │ table operations build plan nodes
              ▼
        logical plan                          biggo-plan
              │  optimizer
              ▼
        optimized plan
              │  execution engine             biggo-exec
              ▼
        Arrow record batches ──► print / write / to_rows
```

| Crate | Responsibility |
| --- | --- |
| `biggo-syntax` | Spans, tokens, lexer, parser, AST, diagnostics and literal syntax |
| `biggo-types` | Name binding, type checking, schema inference and AST to HIR conversion |
| `biggo-plan` | Schema, expressions, logical plan, optimizer, numeric and date conversion |
| `biggo-exec` | File and database access, Arrow operators, GPU dispatch, spilling and profiling |
| `biggo-eval` | Bytecode compiler, VM, sessions, imports and query lineage |
| `biggo-fmt` | Formatter |
| `biggo-lsp` | Language server |
| `biggo-cli` | Command dispatch, standalone builds, data workflows and reports |

Dependencies go one way: `syntax` ← `plan` ← `types` ← `eval` → `exec`. `biggo-types` knows nothing
about the engine (only the shape of a plan), and `biggo-exec` knows nothing about the language (it
takes a plan in and returns Arrow batches). What both need for a single value, such as what counts
as a date or what `like` matches, is in `biggo-plan`. The main external dependencies are `arrow` /
`parquet` (data format and compute kernels), `rayon` (thread pool), `rusqlite` (bundled SQLite),
`postgres`, `mysql` and `rustls` (database servers), `calamine` and `rust_xlsxwriter` (Excel), with
`zip` and `quick-xml` for a workbook that is changed, `flate2` and `zstd` (packed files), `memmap2`,
`hashbrown`, `wgpu` for compute and ICU4X for Unicode properties and language-sensitive
text operations.

## Front end: from text to AST

The **lexer** (`lexer.rs`) is hand-written and reads one byte at a time. Each token records a span
(start and end positions as `u32`) and a `newline_before` flag, which the parser uses to decide
whether a statement has ended. Comments are stored separately for the formatter.

The **parser** (`parser.rs`) is recursive descent for statements and a Pratt parser for expressions
(each operator has a "binding power"). Key design points:

- **The AST lives in an arena**: every expression is in a single `Vec`, and expressions refer to
  each other by `ExprId` (a 32-bit number). Later passes can therefore attach data to an expression
  with a table indexed by id. The type checker uses this to store the type of every expression.
- **Names are interned**: each name is a `Symbol` (a number), so names are compared by comparing
  numbers.
- **Error recovery**: on a syntax error, the parser skips to the start of the next statement and
  continues, so it reports several errors in one pass.
- **Limits**: 256 levels of nesting, and 10,000 links in one chain, such as the terms of a sum or
  the patterns of a `match`, so that strange input cannot overflow the stack. The passes after the
  parser recurse along such a chain, which is why the threads that they run on have large stacks.
- **What other languages write**, such as `&&`, `<>`, `'text'`, `SELECT` or a block after `:`, is
  recognized in the lexer, in `advice` in the parser and by its name in `foreign.rs`, and the message
  says how biggo writes it.

A **diagnostic** has a span, a message, and sometimes notes: `SourceFile::render` draws it with the
source line and `^^^`, and the notes below. Every pass, from the lexer to the VM, reports errors with
this same structure. An error of the engine carries the `Origin` of the expression that failed, so
that it is shown at `price / qty` and not at the `print` that ran the query, and notes with the values
of the row.

## The type checker

`biggo-types` does three things in one pass: it binds names to the locations of their values, checks
and infers types, and converts the AST to **HIR** (`hir.rs`), a form that can be compiled directly:

- Every name becomes `Local(slot)`, `Capture(index)`, `Global(slot)` or `Function(id)`.
- Automatic conversions are written out as nodes (`ToFloat`, `Convert`).
- Named arguments are already matched to parameters.
- Each table operation becomes a `TableExpr`: a plan node (`TableOp`) + the input tables +
  the values from the program that the column expressions refer to (parameters).

The main mechanisms (`check.rs`):

- `unify(a, b)` finds a type that both sides can convert to (used for the branches of `if`, the
  elements of a list, ...).
- `coerce(expr, type)` inserts a conversion node when the conversion loses no information.
- A lambda gets the types of its parameters from the context (`FnHint`) passed down from the place
  where it is written.
- A `match` becomes a chain of `if`s (`matches.rs`). `cover.rs` works out which values the arms
  leave: the values of a type are whole numbers there, in the order of `<`, and a set of them is a
  list of ranges. So an arm that is missing is an error, with a value that it would take, a pattern
  that nothing is left for is another, and a name below the arm of null is known not to be null.
- A function with names for types, `fn first_of<T>(xs: list<T>)`, is checked for each set of types
  that it is called with (`generics.rs`), and is an ordinary function for each of them, an
  *instance*: the VM, the inlining into queries and the optimizer never see a `T`. The checker keeps
  the syntax tree of every text (`Input`) and the names that the function sees, so that the file of
  a function need not be the one that calls it: `Function::source` in the HIR says to which text the
  places in it belong. The declaration itself is checked too, with a type for `T` that nothing is
  known of. That finds the mistakes that have nothing to do with `T`, also in a function that
  nothing calls.
- A statement that only gives a value is an error (`unused.rs`), because nothing would use the value.
- For a name that means nothing where it stands, `names.rs` looks for the one that was probably meant:
  among the columns, the variables, the built-in functions, and what other languages call them.

### Column expressions

Inside `where`, `derive`, `agg` and so on (`verbs.rs`), the checker opens a *column scope*: a name
that matches a column of the table becomes a `Column` node. Then `lower` converts the checked
expression into one of two things:

- If it contains no column at all → it stays ordinary code, which the VM evaluates **once** when the
  plan is built, and the value is passed into the plan as a parameter.
- If it contains a column → it becomes a `plan::Expr` that the engine evaluates over the whole column.

This rule is why `where(qty > threshold())` calls `threshold()` once. In
`where(since == "" or day >= to_date(since))` both `since == ""` and `to_date(since)` are such
values, and the first one is there to keep the second from failing. So `guards.rs` makes the second
one `if since == "" { null } else { to_date(since) }`: a value is computed only where the conditions
before it ask for it, as far as those read no column themselves.

A function you write yourself has no `plan::Expr` form, so a call of one with a column among its
arguments is replaced, during `lower`, by the checked body of the function with the arguments in place
of its parameters (`inline.rs`). What the engine receives is the body, written out. A parameter or a
`let` that depends on a column becomes an `ExprKind::Let`, whose value the engine computes once for
each batch, however many places read it. A value that can stop the program is computed where it is
read instead, and only for the rows that get there.

### What disappears before the engine (desugaring)

Several things in the language do not exist in the engine, because the type checker converts them
into things that already exist:

| What you write | What the checker builds |
| --- | --- |
| `match x { a => p, 1 to 5 => q, n if n > 9 => r, _ => s }` | `if x == a { p } else if x >= 1 and x <= 5 { q } else if x > 9 { r } else { s }`. The value of `x` is kept in a temporary variable, and so is each field of a record that is written out. A name of a pattern stands for the expression that reads its value |
| `f"{a}: {b}"` | `concat(a, ": ", b)`, for which none of the values can be null (`texts.rs`) |
| `distinct()` | `group` by every column, then an `agg` with no aggregates |
| `pivot(c, [v1, v2], sum(x))` | `agg(v1 = sum(if c == v1 { x } else { null }), v2 = ...)`. Below it, unless the call has `others`, is a filter that calls `listed`, a function of the engine that no program can call: it stops at a value that is not in the list |
| `linreg(t, y, x)` | `agg(slope(y, x), intercept(y, x), corr(y, x))` + `project` + taking the single row |
| a `"right"` join | a `"left"` join with the sides swapped |
| `complete(t, a, b)` | the distinct values of each column, `join`ed with one another by a key that is the same everywhere, then a `"full"` join with `t` |
| `assert_no_nulls(t, a)` | a query that counts, which runs at once, and `t` with a filter that calls `present`, another function that no program can call: the types say from there on that `a` has no null, and it holds them to it |

The benefit is that the optimizer and the engine do not need to know about anything new: `pivot`
gets filter pushdown and column pruning for free, because it is an ordinary aggregate.

## Bytecode and the virtual machine

`biggo-eval/compile.rs` converts the HIR of each function into a `Proto`: a sequence of `Op` values
with a table of constants. The VM (`vm.rs`) is a **stack machine**: each instruction takes its
operands from the top of the stack and puts the result back. Local variables live on the same stack,
at fixed positions counted from the base of the frame.

- **`Value`** is 24 bytes wide. Values larger than a number sit behind a reference count
  (`Rc`/`Arc`), so copying a value is always cheap, and values of every type are immutable.
- **Specialized instructions**: when the type checker knows that both sides are `int`, the compiler
  emits instructions such as `AddInt`, `LtInt` that need no type check at run time.
- A **closure** is a function id plus the captured values (`captures`), which are copied when the
  closure is created.
- **The last use of a variable** moves its value out instead of copying it (`last_use.rs`). `put` and
  `merge` then change a map that nobody else holds in place, so that a `fold` which puts one entry after
  another into a map does not copy the map each time. A list is always copied.
- **Loops** (`map` `filter` `fold` `each`) are compiled to `LoopStart` / `LoopNext` /
  `LoopStep` / `LoopEnd` instructions in the function that calls them, not to a nested call inside
  the VM. A function called by a loop is therefore an ordinary call in the same dispatch loop:
  recursion through a loop can go as deep as normal recursion.
- A **table operation** is a `Table(site)` instruction: it takes the input tables and the parameter
  values from the stack, then calls `TableOp::build`, which gives a `Value::Table(Arc<Plan>)`.
  Nothing has run yet.
- **Built-in functions that run a query** (`print`, `write_*`, `count`, `to_rows`, ...) call into
  `biggo-exec`. Under `biggo explain` they print the plan first, and only those run whose result the
  program goes on with. With `--timings` they all run, and print what `timings.rs` in `biggo-exec`
  noted of each step: `execute`, which starts the steps, hands every one to `timings::step`.
- The call stack can be 100,000 frames deep.

`Session` (`lib.rs`) ties everything together for one piece of source: parse → parse and type check
the files pulled in by `import` (each file once, with circular imports detected) → type check →
compile → run, the imported files first. Nothing runs, in an imported file either, unless every file
passes. Files share the scope of the one that imports them, unless `as` gives them a name: then the
checker opens an empty scope for the file (`Checker::enter`), and what is in it at the end is the
`Namespace` behind that name (`modules.rs`).

One session can take several pieces of source in a row, and each piece sees the definitions of the
earlier ones: the REPL is a session fed one line at a time, and `biggo test` is a session that runs
the test file and is then fed each `test_x()` in turn.

## Plans and the optimizer

A `Plan` (`plan.rs`) is a tree of nodes: `Scan`, `Memory`, `Filter`, `Project`, `Sort`, `Limit`,
`Group`, `Aggregate`, `Join`, `Window`, `Union`, `Unpivot`, `Explode`. Every node knows the schema
of its own result.

Before a plan runs, `optimize` (`optimize.rs`) rewrites it in this order:

1. **simplify**: evaluates expressions that contain no column down to constants (constant folding),
   and removes filters that are always `true`.
2. **push filters**: pushes each `Filter` down as close to the data as possible. It goes through
   `Project` where the columns it reads are copies, through `Aggregate` when it uses only group keys,
   through `Window` when it uses only partition columns, through `Unpivot` and `Explode` when it does
   not use what they make, down both sides of a `Join` as far as the join type allows, and finally
   **into `Scan`**, which filters rows while the file is being decoded. A condition on the key of one
   side of a join is applied to the other side too, whose rows would find no partner.
3. **push limits**: a `Sort` followed by a `Limit` becomes a top-n (`fetch`), two sorts in a row
   become one, and a `Limit` above a `Scan` stops reading the file once enough rows have been read.
   Above a `Union` it holds for each of the inputs too.
4. **drop sorts** whose order nobody sees, as below a `count`.
5. **prune columns**: walks from the top down to find which columns each node really needs, and cuts
   the rest, all the way to `Scan`, which does not decode columns that nobody uses.
6. **merge projects**: nested `Project` nodes are merged into a single layer.

Every rule keeps the result identical bit for bit, including the order of rows. What a program means
is what it would give if every step were computed as it is written, one after the other. The
optimizer may avoid an error that way, such as one in a column that nobody uses, but it never adds
one: conditions keep the order in which the program has them, and one that can fail
(`Expr::can_fail`) is not moved to where it would meet rows that an earlier step had dropped.
`biggo explain` shows the plan before and after.

## Execution engine

`biggo-exec` runs plans on **Apache Arrow**: a table is a sequence of `RecordBatch` values, each of
which stores every column as a contiguous array in memory (32,768 rows per batch). Operations work
on whole arrays with Arrow kernels, which the Rust compiler can turn into SIMD instructions.
Rayon schedules CPU work according to the worker count. The default follows the process's
available parallelism. `RAYON_NUM_THREADS` sets a different default and an explicit
`--threads` takes precedence for supported commands.

**Execution model**: `execute(plan)` returns an iterator of batches (a pull model). When a consumer
stops pulling early (such as `take(5)`), the remaining work never happens. Operations that work one
batch at a time (`Filter`, `Project`, `Unpivot`, `Explode`, the probe side of a join) use `par_map`:
it pulls as many batches as there are cores, processes them at the same time, and emits them
**in the original order**. Before each such round it looks whether somebody has pressed Ctrl-C
(`stop.rs`).

**Scan** (`scan.rs`): a file is split into "pieces" that can be decoded independently. CSV
(`csv.rs`) and JSON (`json.rs`) are cut every 2 MiB at the end of a row. In CSV, whether a line
break is inside a quoted value depends on all the text before it, so the text is looked at in
blocks, several at once, for each state that a block can start in. A row of JSON ends before a line
that begins with a brace. In a list of objects, `cuts.rs` finds the commas between them, looking at
blocks in the same way. Pieces are decoded as many at a time as there are cores, and the scan's
filter runs inside the piece. The size of a piece is fixed and does not depend on the number of
cores, so that the batches that flow out are the same on every machine. In a piece the fields are
found first, and then each wanted column is read from top to bottom. Of an object of a JSON file,
`wanted.rs` takes the fields and the paths that a row type names, in one pass over its text, and
steps over the rest. When a field is missing, `outline.rs` says what the file has instead. Every
source reads a text as `biggo_plan::read` says, so that a value which is written the same is read
the same from a CSV file, a workbook or a database. Where the call names another form for numbers or
dates, a `Spelling` (`biggo-plan/src/spelling.rs`) reads the texts instead, in all of the sources
that take one. A value that cannot be read is a `Fault`: it ends the piece, or, with
`on_error = "null"`, it is null, and the piece counts it. What there is to say of a whole query is
kept in the `Notes` of its plan, which the command prints when the program has ended.

A packed file (`packed.rs`) has to be unpacked from its start to its end. One core does that and cuts what
comes out at the same places as if it were a file, so that the batches are the same. The pieces are decoded
by the other cores while it goes on. What comes in through standard input (`stdin.rs`) is held in memory,
and read like a file that is mapped.

Of a Parquet file (`parts.rs`), the row groups are left out whose least and greatest values show that
no row can pass the filter (`row_groups.rs`). A piece is a part of a row group that takes about 32 MiB
once it is decoded, and always whole batches, so that how a row group is divided does not change the
batches. Of a part, the columns that the filter reads are decoded first. If no row passes, that is
all. If few do, only their values are decoded in the other columns. A simple comparison
against a string literal can operate on dictionary entries before decoding surviving strings.
A row count without a filter can skip column decoding.

The database readers can send selected predicates to PostgreSQL and SQLite when the
corresponding [pushdown setting](12-workflows.md) is enabled. Biggo evaluates the original
condition locally as well. The plan must retain every column needed for this check.

A text file is mapped into memory (`mapped.rs`), which survives that another program cuts the file
off meanwhile. A Parquet file is opened once for all of its pieces (`shared.rs`). After each piece the
reader asks whether another program wrote to the file. The libraries for Parquet and Excel can panic at
a damaged file, and `guard.rs` makes an error of that.

**Writing**: a file is written under another name and gets its own once it is whole (`draft.rs`). Rows that
are added to a file are gathered in a file beside it too, and copied to its end when all of them are there;
if that fails, the file is cut back to the length it had. CSV and JSON text (`write.rs`) is made of one
batch on each core, and written in the order of the batches.

A workbook that is there already is changed as little as can be (`workbook.rs`). The new sheet is
first written as a workbook of its own. Then the parts of the old one are copied into the new file
byte by byte, but for the sheet that is replaced and the few parts that have to know of it: the list
of the sheets, the texts and the styles that they share. In those, `markup.rs` changes only the
places that say something else, so that what biggo knows nothing of is still there.

**Keys** (`keys.rs`), by which rows are grouped or joined, have one of three forms: a number or a date
is a word of 8 bytes, a single text is its bytes, and anything else is encoded as bytes in Arrow's row
format. `Groups` is the hash table that numbers the different keys.

**Aggregate** (`aggregate.rs`) is a two-stage hash aggregation:

1. Batches are gathered into "runs" of 4 batches. Each run is aggregated on its own core into a
   partial result: `Groups` finds the number of each row's group, and the accumulator of each
   aggregate updates over the whole batch in a tight loop. Independent aggregate calls on a
   sufficiently large batch can run in parallel.
2. The partial results are merged: if there are few groups, they are merged one run at a time; if
   the group count reaches the partition threshold, workers merge disjoint sets of hashed keys.
   Each worker gets the IDs of the groups assigned to it. Finally the groups are restored to
   first-appearance order.

For fixed-width types, `count_distinct` simply keeps the values of each group, then sorts and counts
them at the end on every core, which is faster than maintaining a hash set per group along the way.

**Holding rows** (`held.rs`). In-memory sorts, windows and join builds keep batches,
combine the columns needed for the operation and return rows a batch at a time.
[Bounded execution](#bounded-execution) can split some of these operations into smaller pieces.

**Join** (`join.rs`) is a hash join: it numbers the keys of the right table, then looks up the batches
of the left table there in parallel. Known row counts and upper bounds guide how much of the
left input to sample. When the left side is small enough and the join permits it, Biggo can
discard unmatched right rows during the build. Large eligible single-key numeric and date joins
build the index in parallel. Semi and anti joins need only the keys. A left batch can produce
multiple output batches when a row has several matches.

**Sort** (`ops.rs`): for a top-n each batch gives only its own best rows, so that no more than a few
batches are held. A full-table sort encodes the key of each row as bytes that can be compared directly
(in parallel, range by range), then sorts the row numbers on every core, carrying the first 16 bytes of
the key along with each row number so that most comparisons finish without reading the full key. Rows
with equal keys are decided by row number, so it is a stable sort that gives the same result however
the work is divided.

**Window** (`window.rs`): sorts by partition and order, finds the partition boundaries with a
vectorized comparison of adjacent rows, computes the functions in that order, then puts the
results back in the original row order. Workers can process independent functions and disjoint
sets of complete partitions. Keeping each partition together preserves ties and frame boundaries. A window of a length of time is a
first and a last row for each row. Its sums are put together of parts, and never by taking away what
has left the window, which would leave an error of a large float behind. If the next step keeps only
the first rows of each partition, as `where(place <= 3)` does after `place = row_number()`, each
batch gives only its own first rows, as for a top-n.

### GPU dispatch

`gpu.rs` uses wgpu to select compute adapters. The native backends are Vulkan on Linux,
Metal on macOS and Direct3D 12 or Vulkan on Windows. The CPU path remains available on
each platform. The [compute guide](workflows/compute.md) describes size thresholds,
adapter selection, driver requirements and how to check actual dispatches.

- `predicate.wgsl` evaluates supported integer comparisons, boolean combinations and
  membership tests on columns without nulls.
- `reduce.wgsl` computes partial results for supported single-group integer sums, means,
  minima and maxima. The CPU merges the partial results.
- Integer inputs retain all 64 bits as pairs of 32-bit words. Busy or unavailable
  adapters, unsupported expressions and failed dispatches use the CPU path.

### Reproducible results

A requirement of the engine is that **results must be identical bit for bit, however many threads
there are**. This shapes the design in several places:

- `par_map` always returns batches in input order, and an error comes after the batches before it.
- The size of file pieces and of aggregate runs is a constant that does not depend on the number of
  cores. A `float` sum (which depends on the order of addition) is therefore always added up in the
  same groupings.
- Sums of `int` and `decimal` are exact, and so are the means made of them: 128 bits hold them, and
  whether a sum is too large is asked once, at the end.
- The groups of `group` come out in the order in which they were first seen, even when they are
  merged by partition.
- Sorting breaks ties by row number.

`bench/run.py` checks this every time: it runs each query with every core and with a single core,
then compares the printed output.

### Expressions that can fail

`plan::Expr::can_fail` says whether an expression can stop the program (for example `%` by zero, or
`int` overflow). A branch of `if`, or the right side of `and`/`or`/`??`, that can fail is evaluated
only on the rows that need it (`eval_where`), so that `if n != 0 { x % n } else { 0 }` means what
it says even though the engine evaluates whole columns. For an expression that cannot fail, both
branches are evaluated and then one is selected, which is faster.

## Tools

- The **formatter** (`biggo-fmt`) converts the AST into a Wadler-style "document" (`Doc`: text,
  groups, places where a line may break), then lets the layout step choose which groups fit on a
  line. Comments are put back using their position in the source.
- The **language server** (`biggo-lsp`) keeps the text of the open files, re-analyzes the whole file
  on every change (the checker is fast enough: several hundred thousand lines per second, and a
  version that a newer one has overtaken is skipped). It answers a hover request from an `Index` of
  the file (`uses.rs`), which `Checker::index` makes when the first one comes, also for a file with
  errors: the type of every expression, and for every name where it is declared, in this file or in
  another. What the reference says about the built-in functions comes from `biggo-cli`. The same
  index answers what a name leads to, and what the steps of a pipeline give (`hints.rs`).
- The check of a call ends at the first **mistake** in it, so what the other arguments name is
  looked at afterwards (`broken.rs`), as columns or as values, by what the function called does with
  them. Where the table is not known, a name may be a column that nobody sees, and is not `sure`
  (`Use`).
- For the **references** of a name the server makes an index of every program that imports the file
  with the declaration (`Workspace::users_of`). A file is the same one however its path is written,
  and one that is not open is read again when its `Stamp` is another (`biggo-eval/src/files.rs`). To
  **rename**, the server also makes an index of each program as it would be, and refuses unless
  every name still leads to the same declaration and every expression has the type that it had
  (`allow` in `names.rs`). So the rules for what hides what are in the checker alone.
- For a **completion** the text usually does not parse, so the server analyzes a copy of it: a name
  stands at the cursor, and the brackets and statements that are open there are closed. The checker
  runs on that copy (`Checker::names_at`) and, when it comes to the name at the cursor, notes what
  it would resolve a name against there: the columns of the table operation it is checking, the
  variables of the enclosing blocks and functions, or the fields of the record before a `.`.
- **Diagnostics and monitoring.** `doctor` inspects local settings and devices. `diagnose` adds
  codes and hints to static diagnostics. `lineage` describes dependencies between logical table
  operations. `profile` executes programs, including writes, and reports per-step row counts,
  elapsed time, sampled process resources and a summary of GPU dispatches. Counter semantics
  differ by operating system. See [Profiling](workflows/profile.md).
- **File workflows.** The CLI implements incremental processing, validation, schema evolution,
  CSV partitioning, statistical summaries, multilingual text transformations and dashboards.
  The [workflow guide](12-workflows.md) covers their file formats, dependencies and limits.
- **`biggo build`** copies its own executable, then writes the program's source into a 256 KiB block
  reserved in the binary (found by a marker). An executable that finds a program in this block runs
  it instead of reading the command line.

## Testing

| Kind | Where | What it checks |
| --- | --- | --- |
| unit tests | `src/` of each crate | individual parts: lexer, parser, VM, file readers, sorting |
| golden: syntax | `testdata/**/*.syntax` | the syntax tree or syntax errors of every example file |
| golden: run | `testdata/run/*.out` | the output and runtime errors of the example programs |
| golden: check | `testdata/check/*.out` | every type error message |
| golden: errors | `testdata/errors/*.syntax` | syntax errors, and what other languages write |
| golden: plan | `testdata/sales.plan` | the plan before and after optimization |
| robustness | `survives_mangled_programs`, `survives_broken_input` | parsing and evaluating damaged programs, including prefixes, suffixes and deleted characters |
| compatibility | `biggo-types/tests/compatibility.rs` | the 1.x baseline for global names and keywords |
| execution | `biggo-cli/tests/compute.rs`, `spill.rs` | GPU and CPU answers, spill equivalence, ordering and error behavior |
| workflows | `biggo-cli/tests/workflows.rs`, `multilingual.rs` | CLI pipelines, data quality, diagnostics, Unicode digits and Thai CSV |
| optimizer | `biggo-eval/tests/pipelines.rs` | pipelines made at random give what the same pipelines give with `collect` after every step, and never an error that those do not |
| sources | `biggo-eval/tests/sources.rs` | the same text or number is read the same from CSV, JSON, Parquet, Excel and SQLite, as each type |
| many tables | `biggo-cli/tests/tpch.rs` | the 22 queries of `bench/tpch`, on 1 and on 7 threads, have the recorded answers; `bench/tpch/check.py` compares those with DuckDB |
| mistakes | `biggo-eval/tests/mistakes.rs` | with a mistake put into it at random, a program tells an editor of its other names what it told before, or that this is not certain |
| damaged files | `biggo-eval/tests/damaged.rs` | files of every format with a part of them changed, cut out or doubled give rows or an error, never a crash; a sheet is written into a damaged workbook, or the file stays as it was |
| formatter | `biggo-fmt/tests` | formatting does not change the meaning, and formatting again gives the same result, for every example file |
| docs | `biggo-cli/tests/docs.rs` | executable examples in the reference and their expected output |
| consistency | `biggo-types/tests/in_sync.rs` | every built-in function is in the editor grammar and in the reference |
| CLI | `biggo-cli/tests/cli.rs` | real commands through real processes: run, repl, fmt, test, build, lsp |
| language server | `biggo-lsp/tests/session` | what an editor asks for, over messages as an editor sends them |
| editors | `editors/vscode/test`, `editors/try.py` | the extension in VS Code, and the settings of [Tools](07-tools.md#other-editors) in Neovim and Helix |

```sh
cargo test --locked --workspace --no-fail-fast     # default suite, including both slow tests
BIGGO_BLESS=1 cargo test        # rewrite the golden files and the output in the docs to match current behavior
BIGGO_PIPELINES=20000 cargo test --test pipelines   # more random pipelines, after a change to the optimizer or the engine
BIGGO_DAMAGED=20000 cargo test --test damaged       # more damaged files, after a change to a reader
BIGGO_MISTAKES=600 cargo test --test mistakes       # more mistakes, after a change to what a name stands for
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

After `BIGGO_BLESS=1`, always read the diff of the files that changed: blessing is a statement that
the new behavior is correct.

The [CI workflow](../.github/workflows/ci.yml) specifies native jobs for Linux, macOS
and Windows on stable Rust. The default tests include both long robustness tests.
Separate jobs and steps cover the following checks.

- Generated pipelines, damaged files and program mutations
- PostgreSQL and MySQL reads and writes using disposable databases. The corresponding
  integration tests require `BIGGO_TEST_POSTGRES` and `BIGGO_TEST_MYSQL`.
- Linux software Vulkan dispatch, a local rclone remote and the Python and R adapters
- Formatting, Clippy, dependency advisories, editor grammars and editor integration

The [performance workflow](../.github/workflows/performance.yml) compares pull requests
with the base commit on one Linux runner. It also compares generated queries with DuckDB.
A cross-target compile check alone cannot establish runtime or driver behavior.

The [release workflow](../.github/workflows/release.yml) checks that a version tag such
as `v1.0.0` matches `Cargo.toml` and a section in `CHANGELOG.md`. Its build matrix
targets x86-64 and Arm64 on Linux and macOS, plus x86-64 on Windows. The publishing
job packages the VS Code extension, generates checksums and creates a GitHub release.
A subsequent job updates the Homebrew formula. Check the [release criteria](13-compatibility.md#before-tagging)
and the workflow results for the specific tag.

## Bounded execution

The per-query cache in `replay.rs` holds complete scans for repeated branches.
`partition.rs` distributes an eligible operator's rows to temporary Arrow IPC streams
and restores their order by ordinal. `spill.rs` uses stable merges to combine sorted
runs with logarithmically many open files. [Workflow limits](12-workflows.md) describe
the budget and the operators that still need their full working set in RAM.

## Where the engine is going

[The original engine design](design/engine.md) records the proposed scheduler, memory
accounting and connector model. The [implementation notes](design/engine.md#built-since)
distinguish the current code from earlier proposals.

## Adding a feature

The [1.x policy](13-compatibility.md) freezes unqualified built-in and keyword names.
The examples below describe how existing language features are wired through the compiler.
The compiler leads you to most of the places that a new feature needs. Those that it says nothing about
are listed in [CLAUDE.md](../CLAUDE.md), under "What fails silently".

**A scalar function** (such as `reverse(s)`):

1. Add a variant to `ScalarFn`, with its name (`biggo-plan/src/expr.rs`).
2. Give the types of the arguments and the result in `scalar_call` (`biggo-types/src/verbs.rs`).
3. Write the computation on Arrow arrays in `call` (`biggo-exec/src/expr.rs`). A string function
   that has no ready-made Arrow kernel is written for one value in `biggo-plan/src/text.rs` and
   applied to each row in `biggo-exec/src/text.rs`.
4. Run `python3 editors/vscode/sync-builtins.py`, which adds the name to the editor grammar, and
   describe the function in `docs/06-builtins.md` (the `in_sync` test warns you if you forget).

You do not need to touch the VM: scalar values are computed through the same path as columns
(`call_scalar`), so you get the same behavior in both places automatically. If the function is
called often on single values, the VM can compute it itself (`biggo-eval/src/scalars.rs`), with
the same one-value function from `text.rs`; the test `scalar_functions_agree_with_the_engine`
then holds the two to the same answers.

A function that takes a list or a map, such as `recode` and `cut`, takes it whole, as one value of
the program: a column cannot hold one. See `lookups.rs` in `biggo-types` and in `biggo-exec`.

**An aggregate**: add it to `AggFn`, give its type in `agg_type`, and add an accumulator to `Acc`
(`new`, `update`, `merge`, `finish`). `merge` must give the same result as updating continuously.

**A table operation**: if it can be written in terms of existing operations, desugar it in the type
checker (like `pivot`). If not, add a node to `Plan` and `TableOp`, teach the optimizer (`map_plan`,
`push_filters`, `prune`) which columns the new node needs, then write its executor in `biggo-exec`.

**A built-in function for ordinary code** (like `len`): add it to `Builtin` (`hir.rs`), type check
it in `builtins.rs`, and run it in `Vm::builtin`.
