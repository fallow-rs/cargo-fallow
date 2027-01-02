# Flags

`cargo fallow flags` lists the Cargo features and the environment toggles of
the workspace, and finds the flags that have no effect. The check runs only as
its own command. Bare `cargo fallow` and `cargo fallow audit` do not
include it.

```bash
cargo fallow flags
cargo fallow flags --retirement --format json --quiet
cargo fallow flags --only-rules dead-flag-guard --format json
cargo fallow flags --fail-on-findings --format sarif
```

## What counts as a flag

- A **Cargo feature** (`cargo_feature`) is an entry of a `[features]` table.
  The check reads each `cfg(feature = "..")`, `cfg_attr(feature = "..", ..)`,
  `cfg!(feature = "..")` and `cfg_if!` branch, also a `cfg` inside `cfg_attr`.
- An **environment toggle** (`environment_variable`) is a variable that the
  code reads with a literal name through `std::env::var`, `std::env::var_os`
  or `option_env!`, and uses as a switch. The code asks only whether the
  variable is set, or compares its text with a value such as `1` or `true`. The
  check follows the value into one variable of the same block. A name
  with the word `ENABLE`, `DISABLE`, `FEATURE`, `FLAG` or `EXPERIMENTAL` is
  also a toggle.

`summary.flags` in the JSON report has one entry for each flag, with its name,
its kind, its place and the number of its uses.

## Rules

| Rule | Cargo feature | Environment toggle |
| --- | --- | --- |
| `undeclared-flag` | A `cfg` names a feature that no package of the file declares. | No other text of the repository names the toggle. |
| `unused-flag` | The feature turns on nothing, and no code checks it. | The code reads the toggle and drops the value. |
| `always-on-flag` | Each package of the workspace builds with the feature, or each build that reaches a guard meets it. | |
| `dead-flag-guard` | No build meets the condition of the guard. | No build compiles the read. |

Each rule has the `warn` severity by default. The `flag-findings` gate counts a
finding only with `--fail-on-findings`, with `--ci`, or when
`[workspace.metadata.fallow.rules]` sets the rule to `error`:

```toml
[workspace.metadata.fallow.rules]
dead-flag-guard = "error"
always-on-flag = "off"
```

`--fail-on-parse-error` adds the `parse-error` gate, as for bare `cargo fallow`.

## How the check decides

A guard is judged together with the `cfg` conditions around it, also those on
the `mod` declarations of its file, and with the features that turn on each
other. With
`full = ["std"]`, no build meets `all(feature = "full", not(feature = "std"))`.
A guard on `compile_error!` must be dead in each correct build, so the check
does not judge it.

The conditions around a guard also have the `required-features` of the target.

A toggle needs a name that says that it is one: the name of a workspace package
at the start, or a word such as `ENABLE`. The check lists each other toggle in
`summary.flags`, and never as `undeclared-flag`. A name with the prefix of
another tool, such as `CI` or `GITHUB_`, is no toggle of the workspace.

The check does not read a module file whose `mod` declaration no build meets.
It does not know the names behind an import with `*` from another crate, an
import with its own `#[cfg(test)]` and `extern crate std as name`.

The check gives credit when the code does not decide the case:

- A build script, a Cargo configuration file (`.cargo/config.toml` or
  `.cargo/config`) or a `--cfg` flag in a text of the repository can set a
  feature. Cargo then does not turn on the features that it implies, so the
  check ignores the `[features]` table when it judges a guard.
- A feature counts as declared when a `check-cfg` list or one of these sources
  names it.
- A feature counts as used when a source file has its name in quotes, also in
  macro tokens, or when a build script reads `CARGO_FEATURE_<NAME>`. A comment
  with a word such as `deprecated` or `no-op` on the feature also keeps it.
- A guard in the tokens of a macro is never a finding, because the caller of
  the macro can have other features. A macro of the workspace with the name
  `cfg`, `cfg_if` or `option_env` gives no guard and no read.
- A feature is `always-on-flag` only in a package with `publish = false` that
  another member uses. A text with `no-default-features` in the repository
  turns this part of the rule off.
- When the check cannot read a source file, it reports no unused feature and
  no stale comment or baseline entry.

The messages in a saved report of cargo-fallow do not count as a text that
names a toggle.

The rules overlap with two other checks. `unused-feature` of `dead-code` judges
only packages that a registry cannot publish, and gives credit to a name
anywhere in the repository. The `unexpected_cfgs` lint of rustc finds an
undeclared feature in the code that one build compiles.

## Suppressions

```rust
// fallow-ignore-next-line always-on-flag -- the module moves in the next release
#[cfg(feature = "std")]
fn open() {}
```

`fallow-ignore-next-line flags` hides each rule of the check.
`--baseline`, `--changed-since` and `-p` work the same as for the other
checks, see [adoption](adoption.md).

## Retirement plan (`--retirement`)

Pass `--retirement` to attach a structured retirement plan to the report.
Without `--retirement`, the output does not change.

The plan groups active findings by `(flag_kind, flag_name, package)` into
`summary.retirement.candidates`. Each candidate includes:

- `flag_kind`: `cargo-feature` or `env-var`.
- `flag_name` and optional `package` (for Cargo features).
- `reasons`: distinct rule ids (`always-on-flag`, `unused-flag`,
  `dead-flag-guard`, `undeclared-flag`).
- `recommended_action`: a Rust-specific retirement step.
- `sites`: sorted `(path, line, role)` sites (`declaration`, `guard`, or
  `read`), with `rules` listing any rule ids triggered at that site.
- `confidence`: `high` for static Cargo or `cfg` evidence, `medium` for
  environment-variable heuristics.

In `--format human`, `--format compact`, and `--format markdown`, the retirement
section appears after the findings. With `--summary`, the JSON output keeps the
scalar counts (`total_candidates`, `high_confidence`, `medium_confidence`).
