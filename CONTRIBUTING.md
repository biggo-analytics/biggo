# Taking part

Reports of mistakes, ideas and changes are all welcome. This page says how to make each of them easy to
work with. No knowledge of compilers is needed for a good report, or for a better sentence in the
documentation.

## Report a mistake

[Open an issue](https://github.com/biggo-analytics/biggo/issues/new/choose) and give the shortest program
that shows it, with a few rows of data that are made up: `from_rows([...])` in the program itself is best.
Say what you expected, and paste what biggo printed.

A wrong result is the worst kind of mistake there is here. If biggo gives another number than another tool,
or another one on another number of threads, please report it even if you are not sure.

## Propose a feature

[ROADMAP.md](ROADMAP.md) lists what is planned, with its priority, and what is left out on purpose. If your
idea is not there, open an issue and describe the task that you want to do, with the data before and after
it. How it is written in the language can be found together.

## Change something

Small corrections can come as a pull request right away. For a new function, or a change to the language,
please open an issue first. The [1.x compatibility policy](docs/13-compatibility.md) keeps existing
programs working by reserving the same set of global names and keywords. Consider a CLI command
or an explicitly selected namespace for a new feature.

### Build it

You need a current [Rust](https://rustup.rs) and the C compiler of your system.

```sh
git clone https://github.com/biggo-analytics/biggo.git && cd biggo
cargo run --locked -q -p biggo-cli -- run docs/workflows/sales.bgo
cargo test --locked --workspace --no-fail-fast -- --skip survives_broken_input --skip survives_mangled_programs
```

This command skips the two long robustness tests by their full names. A shorter
substring can also skip numerical regression tests. Use `cargo test --locked --workspace
--no-fail-fast` for the full default suite. Optional integrations need their own
[environment and test commands](docs/13-compatibility.md#before-tagging).

### Find your way

[Architecture](docs/08-architecture.md) describes how a program goes through the compiler and the engine,
which part is in which crate, and where the tests are. It has step by step instructions for
[a new function, a new aggregate and a new table operation](docs/08-architecture.md#adding-a-feature).
[CLAUDE.md](CLAUDE.md) is written for a coding assistant, and is as useful to people: it lists what the
compiler does not remind you of, and the rules that keep results the same on any number of threads.

### Before you open a pull request

```sh
cargo fmt --all
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

- Behaviour that is new needs a test that fails without the change. Most tests are whole programs in
  `testdata/`, with what they print beside them. `BIGGO_BLESS=1 cargo test --test golden --test docs`
  writes the new output; read it in `git diff` before you commit it.
- A function is described in [docs/06-builtins.md](docs/06-builtins.md), with an example. The programs in
  the documentation are run by the tests, so they cannot be wrong for long.
- A function gives the same answer on a column as on a single value, and says what it does with null.
- Describe user-visible changes, compatibility implications and migration steps in
  [CHANGELOG.md](CHANGELOG.md) under the version being developed.
- A commit does one thing. Its message says why, since what it does can be read in the change.

The CI configuration targets Linux, macOS and Windows with stable Rust. Additional
Linux jobs cover databases, random queries, damaged files, compiler diagnostics
and optional integrations. Check the results for the commit you are reviewing.

For engine changes, compare one worker with several workers and check the full
output. The [compute guide](docs/workflows/compute.md) explains how to require a
shader dispatch during tests. The [performance checks](docs/workflows/performance.md)
compare a base and a proposed binary on the same machine and check generated queries
against DuckDB. Include the versions, OS, adapter, worker counts and input sizes
when reporting a performance issue.

What you contribute is published under the [MIT License](LICENSE) of biggo.
