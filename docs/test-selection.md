# Test selection

`cargo fallow tests` runs only the tests that a change can affect. It has two
steps:

```bash
cargo fallow tests map
cargo nextest run -E "$(cargo fallow tests select --print-filter)"
```

- `tests map` runs each test of the workspace one time with coverage. It
  writes a map from each function to the tests that run it.
- `tests select` compares the commit of the map with the working tree. It
  prints the tests to run, as a list, as JSON or as a nextest filter
  expression.

The selection is an estimate. Run the full suite in CI.

## Requirements

- [`cargo-nextest`](https://nexte.st).
- The `llvm-tools` component: `rustup component add llvm-tools`.
- For `tests map`, a working tree with no changes to tracked files. The map
  describes the commit of `HEAD`.

## Build a map

```bash
cargo fallow tests map
cargo fallow tests map --out test-map.json
cargo fallow tests map -- --features my-feature
```

The command builds the workspace with `-C instrument-coverage` in its own target
folder, `target/fallow/tests/target`. Then it runs one `cargo nextest run
--workspace`. A target runner gives each test process its own profile folder,
so one parallel run gives the data of each test. A spawned binary of the
workspace writes its profile to the same folder, so the map also sees the code
that an integration test runs in a child process.

After each test, the runner keeps only the names of the functions that ran,
and deletes the raw profiles. One `llvm-cov export` of each binary then gives
the line range of each function.

The map goes to `target/fallow/tests/map-<commit>.json`. `--out` writes a copy,
for example to share it as a CI artifact. Arguments after `--` go to `cargo
nextest run`.

A test that fails, or whose profiles do not convert, stays in the map with no
data. Each selection runs such a test.

A child process that a test starts with an empty environment does not see
`LLVM_PROFILE_FILE`. It writes its profile as `default*.profraw` in its working
folder, and the map does not get its lines. The build deletes these files and
reports their number as `lost_profiles`. To keep the lines, give the child the
`LLVM_PROFILE_FILE` value of the test, also after `env_clear()`.

## Select the tests

```bash
cargo fallow tests select
cargo fallow tests select --format json
cargo fallow tests select --print-filter
cargo fallow tests select --map test-map.json
```

Without `--map`, the command reads the cached map of the commit that is
closest to `HEAD` among the ancestors of `HEAD`. The diff starts from the
commit of the map. It holds the commits after the map commit, the changes of
the working tree and the untracked files.

The rules choose a larger set when the map cannot tell:

| Change | Selection |
| --- | --- |
| A line in a known function | Each test that runs the function. A function that no test runs selects no test. |
| A line outside each known function, for example a type, a constant or a new test function | Each test of the package and of each package that depends on it |
| A new, deleted or renamed file, or a file that is not Rust, in a package | Each test of the package and of each package that depends on it |
| A file outside each package | Each test, unless an input rule names the file |
| A hunk that changes only blank lines and comments | No test |
| Any change | Each test that has no data in the map |

A package depends on another package through `[dependencies]` or
`[build-dependencies]`. A package with a `[dev-dependencies]` entry on one of
these packages also runs its tests.

The precision is one function. A change in a function selects each test that
enters the function, also when the test does not reach the changed line.

## Input rules

Tests often read files outside the packages, for example fixtures. By default,
a change to such a file selects each test. An input rule names the packages
that read the files under a path prefix:

```toml
[workspace.metadata.fallow.tests.inputs]
"tests/fixtures" = ["my-cli"]
"docs/schema.json" = ["my-cli", "my-lib"]
```

A changed file under `tests/fixtures/` then selects each test of `my-cli` and
of each package that depends on it.

## Output

`--format json` gives a `tests-select` document:

- `commit`: the commit of the map.
- `all`: true when the change selects each test.
- `packages`: the packages whose tests all run.
- `tests`: the single tests to run, as `binary_id` and `name`.
- `unmapped`: the number of tests in `tests` that have no data in the map.
- `filter`: the nextest filter expression.
- `files`: the `outcome` of each changed file: `comments-only`, `tests`,
  `package`, `input-rule` or `all`.

`tests map --format json` gives a `tests-map` document with the commit, the
path of the map, its size and `lost_profiles`. `docs/output-schema.json` holds the schema of
both documents.

## Exit codes

- `0`: the command ran.
- `2`: an error. `CARGO_FALLOW_NO_TEST_MAP` means that no cached map has a
  commit that `HEAD` contains. `CARGO_FALLOW_TEST_MAP_FAILED` means that the
  instrumented build or a tool failed. `tests map` on a working tree with
  changes gives `CARGO_FALLOW_INVALID_ARGUMENT`.

## Limits

- A test that reads a file at run time depends on that file, and coverage
  cannot see that. Use an input rule.
- A child process with an empty environment gives no lines to the map. See
  `lost_profiles` above.
- A change to a `macro_rules!` definition is outside each function. It selects
  the tests of its package and of the packages that depend on it.
- Code that `#[cfg]` removes from the build has no function in the map. A change
  there selects the tests of its package.
- nextest runs no doctests, so the selection has no doctests.
