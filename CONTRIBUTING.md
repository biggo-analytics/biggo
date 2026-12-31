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
please open an issue first: a name that is taken by a built-in is taken from every program.

### Build it

You need a current [Rust](https://rustup.rs) and the C compiler of your system.

```sh
git clone https://github.com/biggo-analytics/biggo.git && cd biggo
cargo run -q -p biggo-cli -- run testdata/sales.bgo
cargo test --no-fail-fast -- --skip survives_      # all tests but the two that take long
```

### Find your way

[Architecture](docs/08-architecture.md) describes how a program goes through the compiler and the engine,
which part is in which crate, and where the tests are. It has step by step instructions for
[a new function, a new aggregate and a new table operation](docs/08-architecture.md#adding-a-feature).
[CLAUDE.md](CLAUDE.md) is written for a coding assistant, and is as useful to people: it lists what the
compiler does not remind you of, and the rules that keep results the same on any number of threads.

### Before you open a pull request

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --no-fail-fast -- --skip survives_
```

- Behaviour that is new needs a test that fails without the change. Most tests are whole programs in
  `testdata/`, with what they print beside them. `BIGGO_BLESS=1 cargo test --test golden --test docs`
  writes the new output; read it in `git diff` before you commit it.
- A function is described in [docs/06-builtins.md](docs/06-builtins.md), with an example. The programs in
  the documentation are run by the tests, so they cannot be wrong for long.
- A function gives the same answer on a column as on a single value, and says what it does with null.
- What people will notice goes into [CHANGELOG.md](CHANGELOG.md), under "Not released yet".
- A commit does one thing. Its message says why, since what it does can be read in the change.

The checks of a pull request run everything on Linux, macOS and Windows, with the slow tests, random
queries, damaged files and mistakes. If one fails and you do not see why, ask in the pull request.

What you contribute is published under the [MIT License](LICENSE) of biggo.
