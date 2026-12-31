# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

biggo is a statically typed, pipeline-oriented language for data analysis. This Rust workspace builds
one executable, `biggo`, which runs, checks, formats, tests and packages `.bgo` programs.

[docs/08-architecture.md](docs/08-architecture.md) describes every stage and has recipes for adding a
function, an aggregate or a table operation. Read it before changing the compiler or the engine. This
file has the commands, the overall shape, and what that page leaves out.

## Commands

```sh
cargo run -q -p biggo-cli -- run FILE.bgo        # likewise check, explain, parse, fmt; run -e 'print(1 + 1)'
cargo test --locked --workspace --no-fail-fast -- --skip survives_broken_input --skip survives_mangled_programs
cargo test --locked --workspace --no-fail-fast  # include both slow robustness tests
cargo clippy --workspace --all-targets -- -D warnings   # CI has the newest stable Rust, and its lints
cargo fmt --all --check
python3 editors/vscode/sync-builtins.py          # after adding a built-in name; CI fails if it changes a file
```

One test, or one kind of test:

```sh
cargo test -p biggo-eval --test golden run_snapshots     # testdata/run/*.bgo
cargo test -p biggo-eval --test golden check_snapshots   # testdata/check/*.bgo
cargo test -p biggo-cli --test docs                      # the programs in README.md, docs/*.md and docs/workflows/*.md
cargo test -p biggo-cli --test cli fmt_rewrites          # one test by name
```

- The `survives_broken_input` and `survives_mangled_programs` tests rerun every example program with each prefix and each deleted
  character. Run them after a change to the lexer, parser, checker or VM. Their time grows with the
  square of a program's length, so keep programs in `testdata/` short. And no function there may
  double a list as it calls itself: with one character missing it never ends, and takes all the
  memory of the computer.
- The type checker, the optimizer, and the engine's aggregation, windows and expressions have almost no
  unit tests. Whole programs test them: in `testdata/`, `docs/`, `biggo-eval/src/tests.rs`,
  `biggo-cli/tests/cli.rs`, and random ones in `biggo-eval/tests/pipelines.rs`.
- Four tests of `biggo-eval` compare what must agree. After a change to the optimizer or the engine
  run `BIGGO_PIPELINES=20000 cargo test -p biggo-eval --test pipelines`, after one to a reader
  `BIGGO_DAMAGED=20000 cargo test -p biggo-eval --test damaged`, and after one to what a name stands
  for `BIGGO_MISTAKES=600 cargo test -p biggo-eval --test mistakes`: it puts mistakes into programs,
  and an editor must not be told anything wrong about the other names. `--test sources` holds all
  file formats to one reading of a value.
- `cargo test -p biggo-cli --test tpch` answers the 22 queries of `bench/tpch`, which join many tables.
  Their recorded answers are those of DuckDB: after a change to a query or an answer, run
  `bench/tpch/check.py`.
- The `*_server_is_read_and_written` tests pass without testing anything unless `BIGGO_TEST_POSTGRES`
  and `BIGGO_TEST_MYSQL` hold a server's address.
- The CI opens the extension in VS Code, and the settings of docs/07 in Neovim and Helix. With `biggo` on
  the `PATH`, `npm ci && npm test` in `editors/vscode` and `editors/try.py` do so here.
- After a change to `Cargo.lock`, `cargo deny check advisories` looks for known holes in the libraries, as
  CI does. `deny.toml` names the notices that are let through, and why.
- `biggo explain` shows each plan before and after the optimizer, and `biggo explain --timings` the rows
  and the time of each step. `--threads` or `RAYON_NUM_THREADS` sets the number of threads, and
  `BIGGO_NOW=2026-01-31T18:30:00` fixes `now()` and `today()`.
- Benchmarks: `cargo build --release`, then `python3 bench/run.py --only queries`. The data has to be
  made once: `python3 bench/gen.py 5000000`, then `biggo run` on each `bench/to_*.bgo`.

## Principles

From [ROADMAP.md](ROADMAP.md), which also lists what comes next and says, under "Order of work", when a
feature is done. Where two principles conflict, the first one wins.

1. Errors are caught before the program runs: every column's name and type is known to the checker.
2. A query gives the same result, bit for bit, on any number of threads.
3. Engine speed comes before convenience in writing the engine.
4. The documentation is true: its examples are run by the tests.
5. Everything is in one executable.

## How a program runs

```text
source → AST → HIR → bytecode → VM
                                 └ table operations build a plan → optimizer → Arrow batches
```

Dependencies go one way: `syntax ← plan ← types ← eval → exec`. The checker cannot call the engine, so
code that both need for a single value (patterns, date formats, CSV options) is in `biggo-plan`, and
`biggo-exec` holds the loop over arrays.

- **The checker decides what runs where.** In `where`, `derive`, `agg` and the like, `lower` (`verbs.rs`)
  turns an expression that reads a column into a `plan::Expr` for the engine. Any part that reads no
  column stays VM code and is computed while the plan is built, not per row, even when it stands in a
  branch of an `if` that no row takes. It is a `Param(i)` in the `TableOp`, and `TableOp::build` puts
  its value in.
- **A function used on columns is written out** into the expression (`inline.rs`). An argument, or a
  `let` of its body, that depends on a column becomes an `ExprKind::Let`, computed once for a batch.
- **Desugar in the checker when you can.** `match`, `pivot`, `distinct`, `sample`, `count_by`, `complete`
  and record updates never reach the plan or the engine as such.
- **Operators exist twice**, in the VM (`apply`, `decimal_op`, `float_op`, and `Op::AddInt` and its like
  for two `int`s) and in the engine (`binary`, `decimal_binary`). Only `engine_edges.bgo` and
  `functions_on_columns.bgo` in `testdata/run` compare a few of them. Scalar functions exist once, in the
  engine, with fast paths for single values in `biggo-eval/src/scalars.rs`.
- **All files of a program are checked before any of them runs.** An error of the engine finds its place
  in the program by the `Origin` that a `plan::Expr` carries.

## What fails silently

Matches over `Plan`, `ExprKind` and the syntax tree are mostly exhaustive, so the compiler leads you
through a new variant. It says nothing about these:

- **Any new built-in name.** Run `biggo help NAME` first: there are about 260 (`biggo help --list`), and
  it prints the names close to the one asked for. Unless the new one is a `ScalarFn`, `AggFn` or
  `WindowFn`, add it to `VERBS` (`verbs.rs`). Without that it works, but completion, the editor grammar
  and the tests do not know it, and a program can take its name. A window function also needs its entry
  in `WindowFn::OWN`. A function that only the checker puts into a query goes under `hidden` in
  `functions!`, which leaves its name to programs.
- **A scalar function.** `fixed` in `lower` lists the arguments that the engine reads once, from the
  first row. `partial` in `scalar_call` lists the functions that can give null for arguments that are
  not null. `ScalarFn::can_fail` lists those that never stop the program. The VM answers null for any
  null argument except in the functions that `scalars.rs` names. In the engine, `call` hands every
  function that it does not name to `math::call`, which fails at run time for one it does not know. A
  function with a fast path in `scalars.rs` needs calls in `scalar_functions_agree_with_the_engine`
  (`biggo-eval/src/tests.rs`), which compares only what is written there.
- **An aggregate.** Two partial results are merged (`Acc::merge`) only from five batches on: a `union` of
  five tables, a pattern that matches five files, or more than 131,072 rows or 8 MiB of one file. The tests
  that do that take their aggregates from `AGGREGATES` in `biggo-eval/src/tests.rs`.
- **A built-in that runs a query or writes** has to ask `before_query` or check `self.explain` itself
  (`Vm::builtin`), or `biggo explain` really does it.
- **A loop over rows that can take long** has to ask `stop::check` now and then, or Ctrl-C does not end it.
- **A new operator.** `infix` in the parser, `Expr::can_fail`, and for two ints an arm in the VM's
  `apply`, whose last arms compute in floats.
- **Other new syntax.** The compiler leads you to `dump.rs`, the formatter and the checker. By hand:
  `TokenKind::KEYWORDS`, `starts_expr` and `synchronize` in the parser, `strength` in the formatter, the
  VS Code grammar, the table "Keywords and operators" of docs/06, and docs/02 and docs/10. A new way to
  write a chain that gets no deeper brackets has to count its links (`MAX_LINKS`), which the stacks of
  all threads (`WORKER_STACK`) are sized for.
- **A new place where a name is declared or used** has to note it (`note_declared` and `note_name`
  in `uses.rs`), or an editor shows nothing there.
- **`Expr::error` in the checker** must come with a diagnostic, or the bytecode compiler panics.

A pipeline means what it gives when every step is collected. The optimizer may leave out an error, but
must never bring one in: a condition that can fail (`Expr::can_fail`) does not move past another that
guards it. To test a rewrite, put `collect(...)` around the input of the step in question, which the
optimizer does not look through, and compare what `biggo run` prints (`biggo explain` leaves `collect`
out). `pipelines.rs` does that with random programs.

## Reproducible results in the engine

- The number of threads may decide only how much is worked on at once. `BATCH_ROWS`, `PIECE_BYTES` and
  `RUN` are fixed, because they shape the last digits of float sums. `PART_BYTES` (`parts.rs`) can
  change: a part of a Parquet row group is always whole batches.
- Do not `collect::<Result<_>>()` from a parallel iterator: which error comes back depends on timing.
  Collect the results and pass them to `in_order` (`lib.rs`).
- Do not let the order of a hash table reach the output: the tables have random seeds.
- A float column holds one form of zero and of NaN: pass a new one through `expr::canonical`.
- Rows that a step has to keep stay in the batches they came in (`Held`). Putting them together copies
  them, and fails above 2 GB of text.
- Open a data file once for a query, through `Text` or, for many places of it at once, `Shared`. Both
  say whether another program wrote to it since, which `watched` turns into an error. Call a library
  that can panic at a damaged file inside `guarded`. Write files with `write_file`, which gives a file
  its name only once it is whole. Show paths with `shown_path`, which writes `/` on every system.
- What a text means as a number, a date or a truth value is decided in one place, `biggo_plan::read`, or
  in `biggo_plan::Spelling` where the call that reads it names another form.
- A packed file is cut into the same pieces as the plain one (`cutter` in `csv.rs`, `parts` in `json.rs`),
  so that both give the same digits. What a query has to say besides its rows goes into its `Notes`.

## Snapshots and documentation

- To accept new output, run
  `BIGGO_BLESS=1 cargo test --test golden --test docs -- snapshot documentation`, then read `git diff`.
  Any value of `BIGGO_BLESS` turns it on, even `0`. `cli.rs` also repeats some of the output by hand.
  A path of the machine must not get into a `.out`: `golden.rs` shortens that of the program's folder.
- Blessing accepts a broken program too: one type error in `testdata/run` means that nothing in the file
  runs, and its `.out` holds only the error.
- Every `.bgo` under `testdata/` needs a `.syntax` file, and those directly in `run/` and `check/` a
  `.out`. A mistake that the checker reports belongs in `check/`.
- A fenced block that begins with `biggo` in README.md or `docs/*.md` is a test. The words that can
  follow (`prelude`, `continue`, `error`, `check`, `explain`, `fragment`) are described at the top of
  `biggo-cli/tests/docs.rs`. Output is compared only with a `text output` block right after it. Code in a
  table, in a column with the heading `biggo`, is run too, as at the prompt of the REPL.
- The table rows of `docs/06-builtins.md` are compiled into the executable: `biggo help` prints them. The
  usage in `main.rs` stands in docs/07 too, and a test compares the two.
- In `biggo-cli`, `print!` and `println!` are macros of its own (`out.rs`), which end the program quietly
  when nobody reads its output.
- A new built-in takes its name away from every program that declares a function with that name.
