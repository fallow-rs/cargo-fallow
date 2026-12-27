# Test selection

`cargo fallow tests` runs only the tests that a change can affect. It has two
steps:

```bash
cargo fallow tests map
cargo nextest run --workspace -E "$(cargo fallow tests select --print-filter)"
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
cargo fallow tests map --features my-feature
```

The command builds the workspace in `target/fallow/tests/<workspace key>/target-local`.
It adds `-C instrument-coverage` to host crates whose manifest folder resolves
to the workspace root or a folder below it. This includes excluded crates,
vendored dependencies and local patches under the root. Dependencies outside
the root get no coverage flag from the command.

The command then runs `cargo nextest run --workspace` once.
A target runner gives each test process its own profile folder, so one
parallel run gives the data of each test. A spawned
binary of the workspace writes its profile to the same folder, so the map also
sees the code that an integration test runs in a child process.

The `cargo-fallow` binary is the compiler wrapper of this build, and it adds
the coverage flag. So `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS` and each
`rustflags` key of a Cargo config file stay in force. A compiler wrapper from
`RUSTC_WRAPPER` or from `build.rustc-wrapper` still starts the compiler.

After each test, the runner keeps only the names of the functions that ran,
and deletes the raw profiles. One `llvm-cov export` of each binary then gives
the line range of each function.

The map goes to `target/fallow/tests/<workspace key>/map-<commit>.json`. The key
is a hash of the workspace root, so two workspaces can share a target folder.
The cache keeps at most 16 maps and deletes older ones. `--out` writes a
permanent copy, for example to share it as a CI artifact. The command keeps
the permissions of an existing output file. If the `--out` path is a symbolic
link, the command writes to its target and keeps the link.

`--features`, `--all-features` and `--no-default-features` go to each cargo
call of the build. The map records these flags. Two map builds of one
workspace cannot run at the same time.

The build runs each test one time, with no retry. A test runner from the
environment or from `target.<host>.runner` in a Cargo config file still starts
each test binary. A `target.'cfg(...)'.runner` table stops the build, because the
command cannot tell whether it applies.

Each selection runs a test if the map has no data for it. The command keeps
these tests in the map without data.

- A test that fails
- A test that nextest lists but that has no record, for example after a timeout
- A test with no profile, or with a profile that does not convert
- A test that ran a function of a binary whose export failed
- A test of a workspace member outside the root
- A test of a package that depends on an outside crate that uses a local crate

An outside crate can compile a local generic or inline function without
coverage counters. The last rule also applies to indirect dependencies.
If any test can start a workspace binary with this gap, each selection runs
all tests.

A child process that a test starts with an empty environment does not see
`LLVM_PROFILE_FILE`. It writes its profile as `default*.profraw` in its working
folder, and the map does not get its lines. Each test that runs in that folder
while such a file appears stays in the map with no data. The build deletes these
files and reports their number as `lost_profiles`. It looks only in the workspace
root and in the package folders. To keep the data, give the
child the `LLVM_PROFILE_FILE` value of the test, also after `env_clear()`.

## Select the tests

```bash
cargo fallow tests select
cargo fallow tests select --format json
cargo fallow tests select --print-filter
cargo fallow tests select --map test-map.json
```

Use a regular UTF-8 file of at most 256 MiB for `--map`. The same limit
applies to cached maps.

Without `--map`, the command reads the cached map of the commit that is
closest to `HEAD` among the ancestors of `HEAD`. The diff starts from the
commit of the map. It holds the commits after the map commit, the changes of
the working tree and the untracked files.

A map holds the tests of one set of features. The `run:` line and `feature_flags`
in the JSON output give the feature flags of the map build. Give the same flags
to `cargo nextest run`. The flags do not change the selection, and
`--print-filter` prints only the filter. The `run:` line also repeats `--map` and
`--manifest-path`.

The rules choose a larger set when the map cannot tell. Each rule only adds
tests:

| Change | Selection |
| --- | --- |
| A line in a known function | Each test that runs the function. A function that no test runs selects no test. |
| New lines inside one known function | Each test that runs the function |
| A change after which the function no longer holds the changed lines, for example a new test in the same git hunk as an edit of the test above it | Each test that runs the function, and each test of the package and of each package that depends on it |
| A line outside each known function, for example a type, a constant, a comment or new lines between two functions | Each test of the package and of each package that depends on it |
| The first line of a function, which can rename a test | Each test of the package and of each package that depends on it |
| A line in a `const fn`, whose result can be a constant that the compiler computes | Each test of the package and of each package that depends on it |
| A line in a crate that runs at compile time: a proc-macro crate, a build dependency, or a workspace package that one of these uses | Each test that runs the function, and each test of the package and of each package that depends on it |
| A new, deleted, renamed or copied file, a file with no line data in `git diff`, or a file that is not Rust | Each test of the package and of each package that depends on it. A rename selects the package of each side. |
| In the workspace root: `Cargo.lock`, `Cargo.toml`, a toolchain file or a file in `.cargo/`. In a parent folder: a toolchain file or a Cargo config file | Each test |
| A file in the workspace, outside each package | Each test, unless an input rule names the file |
| Another file of the repository, outside the workspace root | No test |
| Any change, or no change | Each test that has no data in the map |

A changed line in a closure or a nested function selects the tests of that
function and of the function around it. A changed line outside the closure does
not select a test that runs only the closure.

A changed line with a brace, a string quote or a block comment delimiter can move
the end of a function. The command then parses the file of the working tree. The
change selects the package when the function no longer holds each changed line,
or when the file does not parse. The parser does not see a function in a macro
call, for example in `proptest!`.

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
of each package that depends on it. A rule adds its packages: a file in a
package still selects the tests of its own package too.

## Output

`--format json` gives a `tests-select` document:

- `commit`: the commit of the map.
- `feature_flags`: the feature flags of the map build, as cargo arguments. The
  list is empty for the default features and for a map of an older version.
- `all`: true when the change selects each test.
- `packages`: the packages whose tests all run.
- `tests`: the single tests to run, as `binary_id` and `name`.
- `unmapped`: the number of tests in `tests` that have no data in the map.
- `filter`: the nextest filter expression.
- `files`: for each changed file, the `outcome` (`tests`, `package` or `all`),
  the number of single `tests` that it adds, and the `packages` that it adds.

`tests map --format json` gives a `tests-map` document with the commit, the
path of the map from the workspace root, its size and `lost_profiles`. `docs/output-schema.json` holds the schema of
both documents.

## Exit codes

- `0`: the command ran.
- `2`: an error. `CARGO_FALLOW_NO_TEST_MAP` means that no cached map has a
  commit that `HEAD` contains, or that the command cannot read the cached map.
  `CARGO_FALLOW_TEST_MAP_FAILED` means that the instrumented build or a tool
  failed. `tests map` on a working tree with changes gives
  `CARGO_FALLOW_INVALID_ARGUMENT`.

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
- The package graph holds the workspace members only. A member that depends on
  a workspace package through a path dependency outside the workspace does not
  count as a dependent.
- A child process that ends before it writes its profile gives no lines and no
  warning.
- From the Cargo config, the build reads `build.rustc-wrapper` and the runner
  only in the `.cargo/config.toml` and `.cargo/config` files. It does not read
  a file that an `include` key names.
- The selection does not name a test that only another set of features has. Give
  `tests map` and `cargo nextest run` the same feature flags.
