# Biggo 1.x compatibility

The baseline is the language in [the grammar](10-grammar.md), [the type system](03-types.md)
and [the built-in reference](06-builtins.md), together with the checked examples in this tree.
The baseline release is 1.0.0. Match the version in `biggo version` to the Git tag and archive checksums.

## What a program can rely on

- A valid 1.0 program should keep passing `biggo check` and keep its documented behavior through
  1.x. A change that corrects a wrong answer or addresses a security problem must describe the
  affected programs in the changelog and add a regression test.
- The same inputs, environment and program must produce the same row order and numeric results
  for different thread counts. A database needs an explicit ordering for predictable input.
  Time, random input, changing files, external services and unspecified SQL order are outside
  this guarantee.
- Keep existing command forms, exit status meanings and the existing fields and types of
  `check --format json`. Programs should use these fields instead of parsing prose. Messages,
  table spacing, physical plans, resource measurements, performance and diagnostic wording can
  change. The Rust crates, internal file layouts and benchmark scripts are implementation details.
- Keep unqualified built-in names and keywords fixed. A new global name would break a user
  function or variable. Add capabilities through CLI commands or an explicitly chosen namespace.
  The test in `crates/biggo-types/tests/compatibility.rs` checks the 1.x reserved names. Keep its
  baseline unchanged until a major version.
- Mark proposed removals in the docs and changelog and give a migration example and a warning
  at least one minor release before removal. Keep deprecated behavior through the end of 1.x.
  Send warnings to stderr without changing machine-readable output.

## Before tagging

1. Review changed language, grammar, CLI, file and database behavior. Run formatting, Clippy and
   all workspace tests on Linux, macOS and Windows. Include damaged inputs, the mutation suite,
   both slow robustness tests, examples and the compatibility baseline.
2. Run PostgreSQL and MySQL integration jobs with disposable databases and the Python and R tests.
   Exercise the optional rclone test with `cargo test -p biggo-cli --bin biggo cloud:: -- --include-ignored`.
   Test provider credentials and object permissions separately in a staging account.
3. Check the [performance comparison and differential queries](workflows/performance.md)
   and verify the standalone executable on every release target. Investigate output differences
   and measurements outside the thresholds before publishing.
4. Review dependency advisories, versions, the changelog, packaging and checksums. A local build
   or a version number in the manifest does not publish an artifact.

### Reproduce the checks

Run the default suite from the root of the source checkout. It includes both slow
robustness tests. The documentation test checks programs in the README, numbered
guides and workflow pages. The CLI tests run both shipped sales reports from a
separate working directory on one and four threads.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo deny --locked check advisories
BIGGO_PIPELINES=20000 BIGGO_DAMAGED=5000 BIGGO_MISTAKES=300 \
  cargo test --locked -p biggo-eval --test pipelines --test damaged --test mistakes
```

For the optional integrations, use a POSIX shell with rclone, Python 3, R and a
software Vulkan device installed. The compute test checks that work actually reached
the device. For a [hardware check](workflows/compute.md), use `BIGGO_TEST_GPU=on`
on a supported GPU. Software rendering gives no hardware throughput measurement.

```sh
cargo test --locked -p biggo-cli --bin biggo cloud:: -- --include-ignored
BIGGO_TEST_GPU=software cargo test --locked -p biggo-cli --test compute
cargo build --locked --release -p biggo-cli
export BIGGO_BIN="$PWD/target/release/biggo"
python3 bindings/python/test_biggo.py
Rscript --vanilla bindings/R/test.R
```

The database tests return early when their connection variables are absent. Set
`BIGGO_TEST_POSTGRES` and `BIGGO_TEST_MYSQL` to private disposable database URLs
before running `cargo test --locked -p biggo-cli --test cli server_is_read_and_written`.
They create, change and drop tables. Repeat with `BIGGO_POSTGRES_PUSHDOWN=1` to
exercise eligible server-side filters. The rclone test uses local storage.
Real bucket access and provider-side permissions require separate checks.

### Verify the release

The [release workflow](../.github/workflows/release.yml) checks the tag and changelog,
unpacks each archive and checks its sample data and adapters. On native runners it
compares the two thread counts and runs a standalone report. When the Intel macOS
archive is cross-compiled on Arm the job checks the architecture only. Test that
binary on an Intel Mac or through Rosetta before claiming runtime coverage.

Use the [installation checks](01-getting-started.md#check-your-installation) on
the downloaded archive. For the [Thai report](workflows/thai.md), expect 16 units
for Bangkok and 8 cities after filtering. Running `stats` on the unfiltered
quantity column gives a mean of 8.5 over 10 rows.

## Operating safely

A program runs with the current user's permissions. It can read environment variables, run
queries and write files. Run only trusted source, including its imports. Use read-only database
roles where possible. Keep credentials out of program arguments and source, especially when
building standalone executables, which embed the source. Keep spill volumes, input directories
and checkpoint folders private. Treat dashboard HTML files as copies of the data they contain.
Use separate staging objects for cloud writes and apply provider-side versioning where writers
can race. See [the workflow guide](12-workflows.md) for limits and opt-in settings.
