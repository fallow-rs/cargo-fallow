# Rust review: subsystem checks

Each check below applies only when the diff meets its condition. Skip a check
whose condition does not apply.

## Bounded parsing

Use when: the diff parses Rust source code.

Every parse must go through `src/parse.rs`. Direct calls to `syn::parse_file`
or `syn::parse_str` bypass the byte and depth guards that protect against
pathological or generated files. Check that any new parser entry point enforces
the same bounds and never panics on invalid syntax.

## Single module walk

Use when: the diff discovers `.rs` files or follows `mod` declarations.

Every target and module walk must go through `src/modules.rs` (and
`src/macro_modules.rs` / `src/graph/folder_macros.rs` for macro-declared
modules). A second ad-hoc walk drifts on `#[path = "..."]`, `cfg_attr`,
build scripts, and generated files.

## Attribution surfaces of a new rule

Use when: the diff adds a check, rule, or finding kind.

Verify every consumer surface:

1. Severity default and rule registration in `src/rules.rs`.
2. Rule prose, fix guidance, and `_meta.rules` entry in `src/rule_texts.rs`
   so `cargo fallow explain <rule>` and `--explain` document it.
3. Filtering parity in `src/scope.rs` (`--changed-since`), `src/baseline.rs`
   (`--baseline`), and `src/suppress.rs` (`// fallow-ignore-*`).
4. Diff matching and `introduced` annotation in `src/audit/`.
5. Output formats in `src/finding.rs`, `src/section.rs`, `src/render/`
   (human, JSON, compact, markdown, SARIF, CodeClimate), and
   `src/render/saved.rs` (`report --from`).
6. Schema update in `src/schema/` and `docs/output-schema.json`.
7. Documentation in `README.md`, `docs/`, and `skills/cargo-fallow/SKILL.md`.

A missing attribution surface causes silent drops in `--changed-since`,
`audit`, `baseline`, or `report --from` and is a `BLOCK`.

## Mutation engine process boundary

Use when: the diff touches `src/mutation/`.

- Every mutated build or test binary executes only through
  `src/mutation/process.rs` (`run_to_files`) under the configured timeout and
  memory guard.
- Child process groups are terminated cleanly on timeout, error, or drop so
  orphan worker processes never leak.
- Mutated source files stay isolated from the user's real checkout.

## Precise mode worker invariants

Use when: the diff touches `src/visibility/precise/` or `ra_ap_*` entries in
`Cargo.toml`.

- Keep every `ra_ap_*` dependency on the exact same release version.
- Respect the configured memory limit and clean up child workers on exit or
  failure.
- Verify `--features precise` compiles and passes `cargo clippy --all-targets`.

## Git and filesystem boundaries

Use when: the diff runs `git` or writes files on disk.

- All read-only `git` commands go through `src/diff.rs` (hooks use
  `src/hooks/base.rs`). Never interpolate user paths or refs into a shell.
- File writes that replace an existing file use atomic temp-file rename in
  `src/fsio.rs`.
- Refuse any output file path that overlaps a workspace input file.

## Cross-platform paths and line endings

Use when: the diff matches user glob patterns, builds regexes, or formats
paths.

- Normalize output paths to workspace-relative `/` separators.
- Match relative glob patterns against workspace-relative paths, not absolute
  filesystem paths.
- Handle `\r?\n` in any line-oriented regex so Windows CRLF checkouts behave
  identically to Unix.
