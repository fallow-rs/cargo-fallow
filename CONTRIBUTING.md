# Contributing to cargo-fallow

Thank you for your help. This guide covers the build, the checks and the
sign-off rule.

## Build and test

```bash
cargo build
cargo test
```

The tests copy each fixture under `tests/fixtures/` to a temporary directory.
A test never writes into the repository.

### Test evidence

Separate fix proof from permanent CI tests.

- Record fix proof in the pull request test plan: a repro command, a temporary
  test, a fixture run, or before and after output. Delete a temporary proof
  test before you commit unless it clears the keep bar below. Zero new tests is
  valid for a narrow fix (`Tests kept: none`).
- Commit a new permanent test (or table row) only when both conditions hold:
  1. It catches a realistic regression that the compiler, Clippy, JSON schemas,
     and existing tests miss.
  2. Normal users would hit the bug, or the test guards a high-consequence area:
     - analysis accuracy;
     - parser or graph invariants;
     - Cargo workspace or manifest resolution;
     - config or ignore rules;
     - public CLI, JSON, or SARIF output contracts;
     - autofix, path, or mutation engine safety.
- Do not add tests in these categories:
  - guarantees from types or derives (`Default`, `Clone`, `Debug`, `PartialEq`,
    or plain serde roundtrips);
  - trivial getters and smoke runs without behavioral assertions;
  - cosmetic prose wording and rare edge cases with harmless fallback behavior;
  - wall-clock sleep timers where deterministic synchronization works;
  - redundant twins that hit the same branch as a surviving test.
- Test at one layer: the lowest layer that catches the regression. Do not add a
  CLI subprocess test when a unit test in `src/` already covers the branch.
  Keep one representative CLI integration test per command contract, flag
  surface, or exit code.
- Before you add a test, search for a test that already covers the behavior and
  extend it. Do not add a duplicate test file with the same setup.
- Give each "no finding" assertion a positive control: a second input on which
  the same rule reports a finding.
- Keep workflow-selected test targets wired. `.github/scripts/workflow-test-targets.test.mjs`
  fails when a workflow or `.config/nextest.toml` filter names a missing module,
  binary, or test function.

## Lints and format

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo deny check
```

`Cargo.toml` enables the Clippy `pedantic`, `nursery` and `cargo` groups and a
set of restriction lints. Do not use `#[allow]` without a `reason`. Use
`writeln!` on a locked stdout or stderr, not `println!`. Do not call
`std::process::exit`. Only four files can spawn a process: `src/workspace.rs`
(cargo and `rustfmt`), `src/diff.rs` and `src/hooks/base.rs` (`git`), and
`src/mutation/process.rs` (each process of `mutants`, `tests map` and
`visibility --precise`). `.clippy.toml` holds that rule.

## Module layers

The top-level modules under `src/` form nine layers (`L0` to `L8`) with no
import cycle. A module uses only modules of its own layer or of a lower layer.
The `[[workspace.metadata.fallow.boundaries.modules]]` rules in `Cargo.toml`
enforce no upward imports across layers in the `boundaries` self-gate. They do
not check cycles inside one layer without an explicit order rule.

| Layer | Modules |
| --- | --- |
| `L8` | `cli`, `schema`, `explain` (and `lib.rs` as dispatch) |
| `L7` | `audit`, `check`, `fix`, `init`, `hooks`, `agent`, `doctor`, `rpc`, `watch`, `mcp`, `lsp` |
| `L6` | `render` |
| `L5` | `runner`, `part` |
| `L4` | `deps`, `files`, `visibility`, `structure`, `api`, `hotspots`, `health`, `trace`, `test_integrity`, `coverage_gaps`, `security`, `flags` |
| `L3` | `rules`, `suppress`, `baseline`, `gates`, `scope`, `policy`, `section`, `rule_texts` |
| `L2` | `source_set`, `graph` |
| `L1` | `parse`, `attrs`, `call`, `modules`, `macro_modules`, `workspace`, `diff` |
| `L0` | `error`, `finding`, `report`, `registry`, `fsio`, `work`, `format`, `console` |

`mutation` and `affected` are side trees. They use `L0` to `L2` (plus
`structure::complexity` and `structure::source` for `affected`). Only a module
of `L5` or higher uses a side tree, with one exception: `visibility::precise`
uses `mutation::guard` and `mutation::process`.

Two rules also guard order inside `L4`: `structure` does not use `api`, and
`visibility` does not use `deps`.

Add a new module to one layer rule in `Cargo.toml`, and to the rules above it.

## Mutants command

These rules keep the `mutants` command safe and its output stable:

- A mutated binary runs only through `process::run_to_files`, under a time limit and
  the memory guard. A test does not pass `--no-memory-guard`, except for a check of
  that flag. On Windows, the guard has no memory probe, so `guard_flags` in
  `tests/support/memory_guard.rs` adds the flag there.
- `tests/mutation.rs` and `tests/mutation_schema.rs` test the engine. `tests/mutants_cli.rs`
  tests the product surface: each exit code and each format, on a fixture with a known
  killed mutant and a known surviving mutant. `tests/mutation_typecheck.rs` tests
  `--typecheck`.
- These tests use `git`, `cargo-nextest` and the `llvm-tools` component.
  `.config/nextest.toml` reserves every test thread for timing-sensitive,
  worker-overlap, and memory-guard tests so they run alone. Other isolated
  `mutants` tests run in pairs in the `mutation` group. A lock in each test
  file serializes runs under `cargo test`.
- A new member of the report goes into `src/mutation/report.rs`. A change that removes a
  member or changes its type increments `SCHEMA_VERSION`. The human and SARIF forms are
  in `src/render/mutants.rs`.
- The order of `mutants` must not depend on the order of the workers. The engine writes
  each row at a fixed index and sorts the rows at the end.
- An action is a read-only command. The tool does not propose a code change.

## Quality gates

The gates are the same as in the fallow repository, where they apply.
`hk.pkl` runs the local gates. Run `hk install` once per clone to enable
the hooks. Run `npm ci` once to install commitlint, oxlint and oxfmt for the
hooks.

| Gate | Command | Hook | CI |
| --- | --- | --- | --- |
| Format | `cargo fmt --all -- --check` | pre-commit, pre-push | `ci.yml` |
| Clippy | `cargo clippy --all-targets --locked -- -D warnings` | pre-commit, pre-push | `ci.yml`, Linux and Windows |
| Tests | `cargo nextest run --locked` or `cargo test --locked` | none | `ci.yml`, Linux x86_64 and arm64, macOS and Windows |
| Documentation | `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | pre-push | `ci.yml` |
| Typos | `typos` | pre-commit | `ci.yml` |
| Hidden unicode | `python3 scripts/scan-hidden-unicode.py --mode committed` | pre-commit | `ci.yml` |
| Conflict markers | `sh scripts/check-conflict-markers.sh` | pre-commit | `ci.yml` |
| Narration and history comments | `node scripts/check-comment-quality.mjs --all` | pre-commit, Claude hooks | `ci.yml` |
| File size | `node scripts/check-file-size.mjs --staged` | pre-commit | `ci.yml`, with `--base origin/main` |
| JS lint | `npm run lint:js` | pre-commit | `ci.yml` |
| JS format | `npm run fmt:js:check` | pre-commit | `ci.yml` |
| Script tests | `npm run test:scripts` | none | `ci.yml` |
| Agent adapters | `npm run check:agent-adapters` | pre-commit | `ci.yml` |
| Dependency policy | `cargo deny check` | none | `ci.yml` |
| Security advisories | `cargo audit` | none | `ci.yml` |
| Unused dependencies | `cargo shear` | pre-push | `ci.yml` |
| Dependency closure budget | `node scripts/check-budgets.mjs closure` | none | `ci.yml`, in the Linux musl build job |
| Binary size budget | `node scripts/check-budgets.mjs binary-size --binary <path> --key <key>` | none | `ci.yml`, in the Linux musl build job |
| Equal output of two runs | `node scripts/check-budgets.mjs equal-runs --binary <path>` | none | `ci.yml`, in the Linux musl build job |
| Workflow syntax | `actionlint` | none | none |
| Workflow security | `uvx zizmor@1.26.1 --config .github/zizmor.yml --min-confidence medium --format plain .github/ action.yml` | none | `ci.yml` |
| GitHub Action scripts | `shellcheck -x action/scripts/*.sh action/tests/run.sh` and `bash action/tests/run.sh` | none | `github-action.yml` |
| GitHub Action self-test | The action of the checkout on this repository | none | `github-action.yml`, Linux, macOS and Windows |
| Self-test gates (deps, boundaries, size, complexity, files, visibility, duplicated lines) | `sh scripts/self-gates.sh` | pre-push | `github-action.yml` |
| MSRV | `cargo +1.98.0 check --locked` and `cargo +1.98.0 check --locked --features precise` | none | `ci.yml` |
| Commit messages | `commitlint` | commit-msg | `commitlint.yml` |
| DCO sign-off | `node .github/scripts/check-dco.mjs` | commit-msg | `commitlint.yml` |
| Fuzz smoke | `cargo +nightly-2026-07-20 fuzz run fuzz_parse -- -max_total_time=30` | none | `fuzz-smoke.yml`, main and weekly |
| Visibility audit | `scripts/check-hawk.sh` | none | `hawk.yml`, weekly |
| GitLab template scripts | `shellcheck -x ci/scripts/*.sh ci/tests/run.sh` and `bash ci/tests/run.sh` | none | `gitlab-template.yml` |
| Line coverage | `cargo llvm-cov nextest`, see `coverage.yml` for the floor | none | `coverage.yml`, main only |
| Static analysis | CodeQL | none | `codeql.yml`, Rust on main only |
| Supply chain | OpenSSF Scorecard | none | `scorecard.yml`, main and weekly |
| Corpus regression | `scripts/corpus-run.sh` and `node scripts/corpus-check.mjs`, see `tests/corpus/README.md` | none | `corpus.yml`, weekly and on each release commit |
| Rule precision | `node scripts/rule-precision.mjs check --base origin/main`, see `docs/rule-precision.md` | none | `ci.yml`; `rule-precision.yml` measures |

A file over 2000 lines must not grow. Move new code to a new module.

`scripts/budgets.json` holds the budgets. The count of the crates in the
dependency closure must be equal to its budget, for the default features and
for `--features precise`. The Linux musl binary of the `ci-release` profile
must not be larger than its budget. To change a budget, edit that file in the
same pull request and give the reason in the description.

fallow runs `actionlint` by hand only, not in a hook or in CI. Do the same:
run `actionlint` after you change a workflow. `.github/actionlint.yaml` holds
its configuration.

`mise.toml` pins the version of each local tool. Run `mise install` to get
them, or install each tool by hand at the version in that file. The tools
are `typos`, `cargo-shear`, `cargo-deny`, `cargo-audit`,
`cargo-nextest`, the `llvm-tools` component, `actionlint`, `zizmor`, Node.js 26 and
Python 3. The Hawk audit needs `cargo hawk` 0.1.18 on the toolchain in `rust-toolchain.toml`.

### Gates that this repository does not have yet

These fallow gates do not apply now:

- Miri: the crate has no unsafe code, and `unsafe_code` is `forbid`.
- The napi, VS Code, Zed, Docker and npm jobs: the crate has no such
  surface.
- Benchmarks: no CI job runs benchmarks yet. Measure the combined run locally with
  `cargo build --profile ci-release --locked` and
  `perf stat -e instructions:u -- target/ci-release/cargo-fallow fallow --format json --offline --quiet`.
  Set `CARGO_FALLOW_WORK_COUNTERS=1` to write `_meta.work` counters into the
  JSON report.
- Mutation testing on this crate: `cargo fallow mutation` exists, but no CI job
  runs it on this crate. `github-action.yml` runs it on a fixture crate only.
  Surviving mutants fail the gate by default; pass `--report-only` to inspect
  without failing.

## Changelog

Do not edit `CHANGELOG.md` in a pull request. Add one fragment file to
`changelog.d/` instead. `changelog.d/README.md` describes the format. The
`Changelog fragments` CI step fails a pull request that edits the
`[Unreleased]` section. A change that a user cannot see needs no fragment.

## Releases

`docs/release-procedure.md` describes the release workflow, the package
checks and the steps of the owner. Only the owner releases.

## Developer Certificate of Origin

cargo-fallow uses the
[Developer Certificate of Origin](https://developercertificate.org/) (DCO).
With a sign-off, you confirm that you wrote the change or that you have the
right to submit it under the project license.

Add a `Signed-off-by` line to every commit with the `-s` flag:

```bash
git commit -s -m "fix: describe the change"
```

Git writes the line from your `user.name` and `user.email`:

```text
Signed-off-by: Your Name <you@example.com>
```

The email must match the commit author. The `-S` flag adds a cryptographic
signature. Use both: `git commit -S -s`.

## Commit messages

Use conventional commit prefixes, for example `feat:`, `fix:` and `chore:`.

## Prose rule

Write all prose in ASD-STE100 Simplified Technical English. This includes
comments, docs, commit messages and pull request text.

- Write short sentences: 20 words for an instruction, 25 for a description.
- Use the active voice and simple tenses.
- Use one word for one meaning.
- Do not use idioms or contractions.
