<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/fallow-rs/cargo-fallow/main/assets/logo-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/fallow-rs/cargo-fallow/main/assets/logo.svg">
    <img src="https://raw.githubusercontent.com/fallow-rs/cargo-fallow/main/assets/logo.svg" alt="cargo fallow" width="360">
  </picture>
</p>

<p align="center">
  <strong>Keep Rust workspaces clean without reading every line.</strong><br>
  cargo-fallow finds unused dependencies, <code>pub</code> items that only their own crate uses, duplicated code, complex functions and boundary violations.<br>
  Its mutation tests show the code changes that your tests do not detect.
</p>

<p align="center">
  <a href="https://github.com/fallow-rs/cargo-fallow/actions/workflows/ci.yml"><img src="https://github.com/fallow-rs/cargo-fallow/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/fallow-rs/cargo-fallow/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/rust-1.98%2B-8B7355.svg" alt="MSRV 1.98"></a>
  <a href="https://crates.io/crates/cargo-fallow"><img src="https://img.shields.io/crates/v/cargo-fallow.svg" alt="crates.io"></a>
  <a href="https://github.com/fallow-rs/cargo-fallow/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
</p>

<p align="center">
  <a href="docs/README.md">Docs</a> ·
  <a href="#install">Install</a> ·
  <a href="#in-your-terminal">Terminal</a> ·
  <a href="#in-your-editor">Editor</a> ·
  <a href="#in-pull-requests">Pull requests</a> ·
  <a href="#mutation-testing">Mutation testing</a> ·
  <a href="#with-scripts-and-coding-agents">Agents</a>
</p>

---

Run it in the root of any Cargo workspace:

```bash
cargo fallow
```

`cargo fallow` is the Rust version of [fallow](https://github.com/fallow-rs/fallow).
It reads `cargo metadata`, parses your source with `ra_ap_syntax` (the parser
of rust-analyzer), and builds a module graph of the workspace. The static
checks work from this graph and the syntax tree, so you do not have to
compile the workspace first.

> [!IMPORTANT]
> cargo-fallow is at version 0.x. The JSON output can change in a minor
> release. The [CHANGELOG](CHANGELOG.md) lists each change.

## What cargo-fallow finds

| Question | Check | Command |
|---|---|---|
| Which dependencies, `pub` items or `.rs` files are unused? | [Unused dependencies](docs/dependencies.md), [visibility leaks](docs/visibility.md), and [unused `.rs` files](docs/unused-files.md), with an [auto-fix](docs/fix.md) that keeps `Cargo.toml` formatting | `cargo fallow dead-code`, `cargo fallow fix` |
| What is copied? | [Clone groups](docs/structure.md) on normalized token streams, in three modes (`exact`, `structural`, `loose`) | `cargo fallow duplication` |
| Where is the code hard to change or growing too large? | [Functions over cyclomatic or cognitive limits](docs/structure.md), [CRAP score from LCOV](docs/structure.md#crap-score), [file and function line limits](docs/structure.md), and a [0 to 100 health score](docs/check.md#health-score) | `cargo fallow health` |
| Which files and public functions does no test run? | [Coverage gaps](docs/coverage-gaps.md) from LCOV data or from the module graph (opt-in) | `cargo fallow health --coverage-gaps` |
| Which functions did a person write two times? | [Similar functions](docs/similar-code.md) with other names or another structure (opt-in, local) | `cargo fallow similar-code` |
| Do crates and modules follow your dependency rules? | [Crate, module, source, item, glob re-export and `cfg` rules](docs/structure.md#item-rules-and-glob-re-export-rules) in `Cargo.toml` | `cargo fallow architecture` |
| What does a change affect? | [Items, references, complexity, hotspots and findings](docs/lookup.md) | `cargo fallow inspect --file src/lib.rs` |
| Which rules apply to a new file? | [Boundary rules for a path](docs/lookup.md#check-the-rules-for-file-paths) | `cargo fallow guard src/new.rs` |
| How does one file reach another? | [Shortest import path](docs/trace.md) | `cargo fallow trace --path src/app.rs src/db.rs` |
| Does a change add a problem? | [A verdict on the introduced findings](docs/audit.md), and a review brief | `cargo fallow audit --base main` |
| Which findings does my edit add or fix? | [The analysis again after each change](docs/watch.md), and [diagnostics with quick fixes in the editor](docs/editors.md) | `cargo fallow watch`, `cargo fallow lsp` |
| Which public API does a change remove? | [Added, removed and changed items of each published library](docs/api.md) against a base ref | `cargo fallow api --base <REF>` |
| Which code can be a security defect? | [Candidates to verify](docs/security.md): passwords with a weak hash, and with `--candidates` also secrets, ciphers, predictable randomness, HTTP requests and shell scripts (opt-in) | `cargo fallow security` |
| Which feature flags have no effect? | [Cargo features and environment toggles](docs/flags.md) that are undeclared, unused, always on or dead (opt-in) | `cargo fallow flags` |
| Do the tests detect a code change? | [Mutation testing](docs/mutation-testing.md) with test selection from a coverage map (opt-in, runs the tests) | `cargo fallow mutation` |
| Which tests can a change affect? | [A map from each function to the tests that run it](docs/test-selection.md), and a nextest filter for the changes since the map (opt-in, runs the tests) | `cargo fallow tests select` |
| Which tests have empty bodies, missing assertions, discarded results, or zero production reach? | [Graph-decidable test-integrity rules](docs/test-integrity.md) (opt-in preview) | `cargo fallow --preview` |

Bare `cargo fallow` runs all the static analyses (`dead-code`, `duplication`,
`health` and `architecture`) and writes one combined report with a health
score. It reads `cargo metadata` one time and parses each file one time for all
the checks. It never runs `security` or `flags`. To see what a rule means and how to fix a finding, run
`cargo fallow explain <rule>`.

## Install

Install the crate from crates.io:

```bash
cargo install cargo-fallow --locked
```

Each [GitHub release](https://github.com/fallow-rs/cargo-fallow/releases)
also has prebuilt binaries for Linux, macOS and Windows, with a checksum and a
signature for each archive.

`--locked` uses the dependency versions in `Cargo.lock`, which are the
versions that CI tests. The package installs one binary, `cargo-fallow`, and
you run it as `cargo fallow`.

> [!WARNING]
> Do not run `cargo install fallow`. That command installs
> [fallow for TypeScript and JavaScript](https://github.com/fallow-rs/fallow).
> The cargo-fallow package does not install a binary named `fallow`.

`mutation` and `dead-code --precise` need more tools:

- `cargo fallow mutation` needs [`cargo-nextest`](https://nexte.st) and the
  `llvm-tools` component (`rustup component add llvm-tools`).
- `cargo fallow dead-code --precise` needs a build with the `precise` feature
  and the `rust-src` component. See [Precise mode](docs/visibility.md#precise-mode).

## In your terminal

```bash
cargo fallow                                          # each static analysis, one report
cargo fallow --changed-since origin/main              # only the findings in changed files
cargo fallow -p my-core --only-analyses dead-code     # one member, one analysis
cargo fallow dead-code --only-rules unused-deps       # only unused dependency rules
cargo fallow fix --dry-run                            # show the edits, then run `fix --yes`
cargo fallow explain unused-dependency                # the meaning and the fix of a rule
cargo fallow watch                                    # run again after each change
cargo fallow doctor                                   # check setup and sequential CI calls
```

The report shows the health score first, then the findings of each check, and
then the gates. Here is part of the report for the cargo-fallow repository:

```text
cargo fallow: 1 member, 19 targets
Checks: parse, deps, files, visibility, boundaries, size, complexity, duplication
Health (rust): 97.6 (A), formula version 2

== deps ==
cargo fallow deps: 1 member
No issues found

== visibility ==
cargo fallow visibility (fast mode)
  src/deps/report.rs:41:15 unnecessary-public associated_const `deps::report::Rule::ALL`: pub -> pub(crate) (only tests use it)
  src/mutation/coverage.rs:479:8 unnecessary-public function `mutation::coverage::parse_test_map`: pub -> pub(crate) (only tests use it)
5 findings: 0 dead-public, 5 unnecessary-public, 0 unnecessary-restricted-visibility

== complexity ==
cargo fallow complexity: 108 files, 3811 functions, limits cyclomatic 20 and cognitive 15
  src/deps/manifest.rs:70 entries cyclomatic 20 cognitive 35 (high, 60 lines)
  src/visibility/mod.rs:532 decide cyclomatic 28 cognitive 31 (high, 91 lines)

Gates:
  error-severity-findings: pass
  visibility-findings: fail (5 files)
  ...
```

Each report lists the gates. By default, error-severity findings fail the run
with exit code `1` in every output format. Use `--report-only` to report
findings and verdicts without failing, `--fail-on-findings` to promote
warning-severity findings to errors, or `--ci` for `--format sarif
--fail-on-findings --quiet`. All commands use the same exit codes:

| Exit code | Meaning |
|---|---|
| `0` | No enforced gate failed. |
| `1` | An enforced gate failed. |
| `2` | The input was not valid, or the run could not complete. With `--format json`, a JSON error document goes to stdout. |

In a script that reads the JSON output, treat `0` and `1` as a complete run.
Do not hide exit code `2` with `|| true`.

## In your editor

`cargo fallow lsp` is a language server. It shows the findings as diagnostics
and offers the edits of `cargo fallow fix` as quick fixes. The
[editor guide](docs/editors.md) has the setup for VS Code, Neovim, Zed and
JetBrains IDEs. `cargo fallow mcp` is an [MCP server](docs/mcp.md) with
read-only analysis tools, compile-time resources, and verified fix-plan
replay (`fix_apply`).

## In pull requests

This repository is also a GitHub Action. The action runs one `cargo fallow`
command and writes the result to the job summary. It adds an annotation for
each finding, and it can post a comment on the pull request.

```yaml
name: cargo-fallow
on: pull_request

permissions:
  contents: read

jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@<sha>
        with:
          fetch-depth: 0
          persist-credentials: false
      - uses: dtolnay/rust-toolchain@<sha>
        with:
          toolchain: stable
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          auto-changed-since: 'true'
```

With `auto-changed-since`, the report has only the findings in the files
that the pull request changed. Old findings then do not fail the job. Pin each
action to a full commit SHA.

| GitHub surface | Turn it on with | Job permission |
|---|---|---|
| Job summary and annotations | On by default | None |
| Sticky pull request comment | `comment: 'true'` | `pull-requests: write` |
| Code scanning | `sarif: 'true'` | `security-events: write` |

To get a starting workflow, run `cargo fallow setup ci-template github`. The
[action guide](action/README.md) lists all inputs and outputs. If you do not
use the action, `--format github-annotations` and `--format github-summary`
write the same annotations and summary. For GitLab, the
[CI template](docs/gitlab.md) writes the code quality report of the merge
request widget, and can post one merge request note.

### Save one run for several CI jobs

Use `--json-file` and `--sarif-file` to save both reports and keep the
terminal output. A later job can use `report --from` without a Rust workspace.

```bash
status=0
cargo fallow --json-file saved.json --sarif-file results.sarif || status=$?
if [ "$status" -gt 1 ]; then exit "$status"; fi
cargo fallow report --from saved.json --format pr-comment-github -o comment.md
cargo fallow report --from saved.json --format review-gitlab -o review.json
exit "$status"
```

[Output formats](docs/output.md#save-and-reuse-a-report) describes the
review files, mutation results, `--pretty` and `--lean`.
Use `cargo fallow viz -o map.html` to explore module imports and hotspots offline.

## Adopt cargo-fallow on an existing workspace

You do not have to fix each finding before you turn on the gates.

1. Run `cargo fallow init`. The command prints the configuration tables, with
   each limit set to the current maximum in the workspace. It does not change
   a file.
2. Run `cargo fallow init --write`. The command adds the tables to the root
   `Cargo.toml` and saves the current findings as a baseline. After this,
   `cargo fallow` passes, and only new findings fail it.
3. In pull requests, add `--changed-since <ref>`. The report then has only the
   findings in the changed files, and you do not need a baseline.
4. Lower the limits over time. To remove unused dependencies and narrow the
   visibility of `pub` items, run `cargo fallow fix`.

The configuration is in `Cargo.toml`. You do not need a separate
configuration file:

```toml
[workspace.metadata.fallow]
baseline = "fallow-baseline.json"

[workspace.metadata.fallow.health]
max-cyclomatic = 20
max-cognitive = 15

[workspace.metadata.fallow.deps]
ignored = ["getrandom"] # turns on a feature for a workspace build
```

To keep an intentional finding, add a suppression comment:

```rust
// fallow-ignore-next-line visibility -- kept for a plugin
pub fn hook() {}
```

To change the severity of a rule, set it to `error`, `warn` or `off` in
`[workspace.metadata.fallow.rules]`. The [adoption guide](docs/adoption.md)
describes rule severity, baselines, `--package`, `--changed-since` and all
suppression kinds.

## Mutation testing

`cargo fallow mutation` makes small changes (mutants) in the source of one
package and runs the tests against each mutant. The report lists each mutant
that no test detects.

```bash
cargo fallow mutation --package my-crate
cargo fallow mutation --in-diff origin/main
cargo fallow mutation --inspect 3f6c1d2a9b804e57
```

```text
cargo fallow mutation: my-crate 0.1.0
6 mutants, score 50.0%: 2 killed, 2 survived, 2 no coverage

Survived (2)
  src/a.rs
    :8:5 relational-operator `a == 2` -> `!=` [3f6c1d2a9b804e57]
```

- One build contains most of the mutants. At run time, a switch selects the
  active mutant, so these mutants do not need a compile of their own.
- A coverage map tells which tests execute the lines of a mutant. Only those
  tests run, and the fastest test runs first.
- With `--in-diff <ref>`, you test only the mutants on changed lines.
- All work happens in a copy of the workspace, so your checkout does not
  change. cargo-fallow kills a test process above 4096 MiB (`--memory-limit`
  sets another limit). If `cargo fallow` dies, a watchdog kills the tests.
- Each result goes to a journal. When a run stops early, the next run with the
  same source and options reads the journal and runs the package tests only for
  the other mutants.

[Mutation testing](docs/mutation-testing.md) describes the tiers, each status,
the test selection and the limits.

## What cargo-fallow guarantees

- If the source does not change, the report does not change. Finding ids do
  not use line numbers, so an edit above a finding keeps its id. See
  [Output formats](docs/output.md) for the changes that give a new id.
- When cargo-fallow cannot tell from the syntax if code uses an item, it
  counts the item as used. Examples are a method call on an unknown type, a
  name in macro tokens, and an `include!` from `OUT_DIR`.
- `cargo fallow` restores `Cargo.lock` after it resolves dependencies. If the file
  system prevents the restore, [the command reports an error](docs/dependencies.md).
- cargo-fallow parses each file on a thread with a stack sized for that file,
  so a deeply nested file cannot crash the run. A target root file that does
  not parse fails the `parse-error` gate.
- Each JSON document matches the [JSON Schema](docs/output-schema.json). A test
  in CI fails when a report and the schema differ.
- cargo-fallow computes finding ids and the health score the same way as
  fallow for JavaScript. Most gate names are also the same.

## With scripts and coding agents

In a script or a coding agent, add `--format json` (or `-f json`). The command
then writes one JSON document to stdout. Also add `--quiet` (`-q`) to hide
progress lines on stderr. `setup ci-template github` always prints YAML. In the
JSON document:

- `kind` is the name of the document, and `schema_version` is the version of
  the document shape. `explain` and the error document have no `kind`.
- `protocol_version`, `schema_version` and `type_aware` are in each report.
  `type_aware.enabled` is true only when `dead-code --precise` used
  rust-analyzer.
- Each finding of bare `cargo fallow`, `dead-code` and `health` has `id`,
  `check`, `rule`, `severity`, `location` and an `actions[]` array. Standalone
  commands (`architecture`, `duplication`, `mutation`, `api`) use their own
  finding fields. `cargo fallow fix` considers only actions with
  `auto_fixable: true`.
- With `--explain`, the document has a `_meta.rules` object. It gives the
  meaning and the fix of each rule that has a finding.
- `cargo fallow doctor` checks `[workspace.metadata.fallow]`, hook and agent
  setup, and CI workflows or scripts that run multiple `cargo fallow` analysis
  commands in sequence instead of one `cargo fallow` pass.
- `cargo fallow schema` prints the JSON Schema of each document.

For grep, use `--format compact`. It writes one `path:line:col: rule: message`
line for each finding. [Output formats](docs/output.md) describes all formats.

To set up a repository for coding agents in one step, run:

```bash
cargo fallow setup agent install --dry-run   # show the files first
cargo fallow setup agent install             # the same as `cargo fallow init --agents`
cargo fallow setup agent status
```

`setup agent install` configures detected coding agents: Claude Code, Codex,
OpenCode, and GitHub Copilot. It writes the `AGENTS.md` guide, the
`cargo-fallow` skill, and `"cargo-fallow"` MCP registration. Claude Code and
Codex also receive the commit gate. Pass `--user` to install user-level skills
and MCP entries under `$HOME`. To install only the gate, run
`cargo fallow setup hooks install --target agent`.

The gate runs before each `git commit` and `git push` of Claude Code or
Codex. It blocks when `cargo fallow` finds a new finding in the changed
files, and it lists each finding. A finding that the base commit already has
does not block. `--target git` installs the same check as a git pre-commit
hook. [Hooks](docs/hooks.md) has the details.

The skill in [`skills/cargo-fallow/SKILL.md`](skills/cargo-fallow/SKILL.md)
tells a coding agent how to run each command, read the JSON and act on a
block of the gate. Copy it to `.claude/skills/cargo-fallow/` or
`.agents/skills/cargo-fallow/`. A test checks each command and flag in the
skill against `cargo fallow --help`.

## Documentation

| Page | Contents |
|---|---|
| [Combined analysis](docs/check.md) | Flags of bare `cargo fallow`, and the health score |
| [Adoption](docs/adoption.md) | Changed files, packages, rule severity, baselines, `init` and suppressions |
| [Unused dependencies](docs/dependencies.md) | Dependency rules of `dead-code`, and the cases where it counts a dependency as used |
| [Fix](docs/fix.md) | What `cargo fallow fix` changes, and how it checks the result |
| [Unused files](docs/unused-files.md) | How `dead-code` finds `.rs` files that no target compiles |
| [Visibility](docs/visibility.md) | Visibility rules of `dead-code`, and precise mode |
| [Structure checks](docs/structure.md) | `architecture`, `health` and `duplication` |
| [Audit](docs/audit.md) | `audit`: the verdict on a change, the base ref, the review brief and the review formats |
| [Coverage gaps](docs/coverage-gaps.md) | `health --coverage-gaps`: files and public functions that no test runs |
| [Similar code](docs/similar-code.md) | `similar-code`: pairs of functions that do the same work in other words |
| [API changes](docs/api.md) | `api --base <REF>` |
| [Mutation testing](docs/mutation-testing.md) | `mutation`: tiers, status, test selection and safety |
| [Test selection](docs/test-selection.md) | `tests map` and `tests select`: run only the tests that a change can affect |
| [Inspect and guard](docs/lookup.md) | References, complexity, hotspots, findings and rules for proposed files |
| [Trace](docs/trace.md) | Shortest import paths and traces of symbols, dependencies and clone groups |
| [Output formats](docs/output.md) | Each format, the JSON Schema, `explain` and the exit codes |
| [Hooks](docs/hooks.md) | The agent gate of Claude Code and Codex, and the git pre-commit hook |
| [GitHub Action](action/README.md) | Inputs, outputs and install methods of the action |

## Contributing

To report a false positive or a missing case, [open an issue](https://github.com/fallow-rs/cargo-fallow/issues).
[CONTRIBUTING.md](CONTRIBUTING.md) describes the build, the quality gates and
the DCO sign-off. To report a vulnerability, follow [SECURITY.md](SECURITY.md).

## License

MIT. See [LICENSE](LICENSE).
