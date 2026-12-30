# Coverage gaps

`cargo fallow health --coverage-gaps` reports the code that no test runs. The
flag adds the `coverage-gaps` check to `health`. The other checks of the run, the
CRAP scores and the health score stay the same.

```bash
cargo fallow health --coverage-gaps
cargo llvm-cov --lcov --output-path lcov.info
cargo fallow health --coverage-gaps --coverage lcov.info
cargo fallow health --only-rules coverage-gaps --format json --quiet
```

`--only-rules` with `coverage-gaps`, `untested-file` or `untested-export` also
starts the check. Without the flag and without one of these names, the check does
not run.

## Rules

| Rule | Default | What it reports |
| --- | --- | --- |
| `untested-file` | `warn` | A source file of a library or a binary with functions, when no test runs one of them. |
| `untested-export` | `warn` | A `pub` function or method of a library that no test runs, in a file with other tested code. |

A function in an `untested-file` finding has no `untested-export` finding of its
own. The check does not report test code, generated files, proc-macro crates,
build scripts, examples, benchmarks, methods of a trait or methods of an
`impl Trait for Type` block.

## How the check decides

With `--coverage`, the `DA` lines of the LCOV file decide. A function counts as
tested when one line of the function has a count above 0. These cases give no
finding:

- A file or a function with no line in the data. The build that wrote the data
  did not have it.
- A file with a line after its end in the data. The data is older than the file.
- A `const fn` with no executed line. The compiler can run the function, and the
  data does not count that run.

Without `--coverage`, the module graph decides, and the check compiles nothing.
The search starts at the test code: each `#[test]` function and `#[cfg(test)]`
item, each integration test, each documentation test and each build script. It
follows each name that the code can use. The search gives credit when the syntax cannot decide:

- A method call reaches each method with the name.
- A type that a test reaches also reaches its trait methods, because an
  operator, `Drop` or a generic call can run them with no name in the code.
- An item with an attribute macro and a function with `#[no_mangle]` count as
  reached.
- A module name in an attribute, as in `#[serde(with = "module")]`, reaches each
  item of the module.
- A function with a `cfg_attr` that can add `#[test]` counts as a test.
- An item with a name from a `#[doc = ".."]` attribute or an indented code block
  counts as reached. In a documentation text with a code block in a list or in a
  quote, or with a fence of more than three characters, each word counts.
- `main` of a binary counts as reached when its package has an integration test,
  or when reached code can start a process. `main` of a target that `cargo test`
  runs with `harness = false` also counts as reached.
- A file that a test target also compiles, for example with `#[path = ".."]`,
  counts as reached for each function that the test target reaches.
- A crate with code that the graph does not have, for example an `include!` of a
  build output, gives no finding. The same applies to each workspace crate that
  such code can call. `undecided_packages` names these packages.

A name in reached code is no proof of a run. Thus a function with no finding can
still have no test. Use `--coverage` for an exact answer.

## Report

The section is `sections.coverage-gaps`. Its `summary` has these members:

| Member | Meaning |
| --- | --- |
| `source` | `lcov` with `--coverage`, else `static`. |
| `runtime_files` | The library and binary files with a function outside test code and outside `impl Trait for Type` blocks. |
| `covered_files` | The runtime files with a function that a test runs. |
| `file_coverage_pct` | `covered_files` as a percentage of the runtime files that the data decides. |
| `untested_files`, `untested_exports` | The findings of each rule. |
| `undecided_files` | The runtime files that the data does not decide. |
| `undecided_packages` | The packages that the module graph does not decide. |

Each output format, `--changed-since`, `--package`, `--baseline` and
`report --from` work the same as for the other rules.

## Gate

The gate is `health-coverage-gaps`. It counts a rule with the `error` severity.
Both rules have the `warn` severity, so the run exits 0. To fail the run, use
`--fail-on-findings`, or set the severity:

```toml
[workspace.metadata.fallow.rules]
untested-file = "error"
untested-export = "warn"
```

To accept a gap, add its path to `exclude` in
`[workspace.metadata.fallow.health]`, or write a comment:

```rust
// fallow-ignore-next-line untested-export
pub fn only_for_manual_runs() {}
```

`// fallow-ignore-file untested-file` in a file hides the finding of the file.
