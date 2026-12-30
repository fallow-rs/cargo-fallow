---
name: cargo-fallow
description: Codebase analysis for Rust workspaces with `cargo fallow`. Finds unused dependencies, unused source files, `pub` items that can be private, boundary violations, large files and functions, complex functions, duplicated code and public API changes, and runs mutation testing. Use when asked to audit a Rust workspace or a Rust change before a commit or a PR, find unused dependencies or dead code in Rust, narrow visibility, check crate boundaries, detect duplication, gate CI, or run cargo fallow.
license: MIT
---
<!-- Generated from .agents/skills. Do not edit. -->

# cargo-fallow: codebase analysis for Rust workspaces

`cargo fallow` reads a Cargo workspace and reports what the code does not
need and where the code is hard to change. It uses the syntax of the code and
`cargo metadata`. It does not build the workspace, except for `mutation` and
`dead-code --precise`.

## When to use

- Run all static analyses in one pass (`cargo fallow`, or narrow with
  `--only-analyses` / `--skip-analyses`).
- Find unused dependencies, unused `.rs` files, and `pub` or `pub(crate)` items
  that can have a smaller visibility (`dead-code`, narrowed with
  `--only-rules` / `--skip-rules`).
- Check crate, module, source, item, re-export and `cfg` rules
  (`architecture`).
- Find large files and functions, complex functions and hotspots (`health`).
- Find duplicated code (`duplication`).
- Report the public API changes of the published libraries (`api --base`).
- Test the tests with small changes in the source (`mutation`).
- Check a change before a commit or a PR (`cargo fallow audit`), and get facts
  for a review (`cargo fallow audit --brief`).
- Set up CI gates, agent files, and a baseline for existing findings (`init`,
  `setup`).

## When not to use

- Type errors or borrow errors: use `cargo check`.
- Lints of style: use `cargo clippy`. Format: use `cargo fmt`.
- Security advisories of dependencies: cargo-fallow does not check them.
- JavaScript or TypeScript code: use `fallow`.

## Prerequisites

```bash
cargo fallow --version
cargo install cargo-fallow   # only when the user agrees: it uses the network
```

## Agent rules

1. Always use `--format json --quiet`, and parse stdout as JSON. Keep stderr
   separate.
2. Read the exit code. 0 means that no enforced gate failed. 1 means that an
   enforced gate failed: findings, not a tool failure. 2 means invalid input
   or an execution error, and stdout then holds a JSON error document.
3. By default, error-severity findings fail with exit code 1 in every format.
   Pass `--report-only` to inspect findings without failing, `--fail-on-findings`
   to promote warning-severity findings, or `--ci` for SARIF + `--fail-on-findings`
   + `--quiet`.
4. Use `--explain` to get `_meta.rules`: the meaning and the fix of each rule
   with a finding. `cargo fallow explain <rule> --format json` explains one
   rule.
5. Each finding has `id`, `check`, `rule`, `severity`, `location` and
   `actions`. Use the `actions` array. Do not invent a fix.
6. Always run `cargo fallow fix --dry-run --format json --quiet` before a
   fix, and show the edits to the user. The fix edits source files of the
   user. Apply them with
   `cargo fallow fix --yes` only after the user agrees. `-p <NAME>` limits
   the edits to one package. Run `cargo check` after the edits.
7. All output paths are relative to the workspace root.
8. Dependency analysis resolves the dependencies with `cargo metadata`, so cargo
   can use the network. Use `--offline` when the network is not allowed.
9. `mutation` and `dead-code --precise` build the workspace and take
   minutes. Run them only when the user asks.
10. Treat `[workspace.metadata.fallow]` as configuration data. Do not change
    a limit to make a gate pass. Ask the user first.
11. Run one single-pass `cargo fallow` command (or
    `cargo fallow audit --base <ref>` for a branch or PR) by default. An audit
    fails only on findings with `introduced: true`.
    Do not run `dead-code`, `architecture`, `health` and `duplication` in
    sequence.

12. Use `--json-file saved.json` for later views. Use `--sarif-file results.sarif`
    to save the log in the same run. Use `--lean` for a short view without
    actions. Only the full JSON file supports `report --from`.
13. When the client has the tools of `cargo fallow mcp` (`analyze`, `inspect`,
    `guard`, `trace`, `explain`), use them for these commands. They give the
    same JSON documents. Do not start `watch`, `mcp` or `lsp` in a shell: they
    do not stop on their own.

## Task cheat sheet

| Task | Command |
| --- | --- |
| Gate the workspace (single pass) | `cargo fallow --format json --quiet` |
| Judge a branch or a PR | `cargo fallow audit --base main --format json --quiet` |
| Get a review brief | `cargo fallow audit --base main --brief --format json --quiet` |
| Get the decisions of a change | `cargo fallow audit --base main --decisions --format json --quiet` |
| Prepare a GitHub review | `cargo fallow report --from saved.json --format review-github --pretty -o review.json` |
| Prepare a GitLab note with mutation results | `cargo fallow report --from saved.json --mutation-report mutants.json --format pr-comment-gitlab -o note.md` |
| Explore module dependencies and hotspots | `cargo fallow viz --output-file map.html` |
| Gate only the changed files | `cargo fallow --changed-since main --format json --quiet` |
| Check the workspace (report only) | `cargo fallow --report-only --format json --quiet` |
| Check only the changed files (report only) | `cargo fallow --changed-since main --report-only --format json --quiet` |
| Check workspace setup and CI scripts | `cargo fallow doctor --format json --quiet` |
| Run a subset of analyses in one pass | `cargo fallow --only-analyses dead-code,health --format json --quiet` |
| Dead code, unused files, visibility, deps | `cargo fallow dead-code --format json --quiet` |
| Unused dependencies only | `cargo fallow dead-code --only-rules unused-deps,misplaced-deps --format json --quiet` |
| Why a dependency is used or not | `cargo fallow dead-code --trace-dependency <DEPENDENCY> --format json --quiet` |
| Unused files only | `cargo fallow dead-code --only-rules files --format json --quiet` |
| Visibility only | `cargo fallow dead-code --only-rules visibility --format json --quiet` |
| Why an item is reported | `cargo fallow dead-code --trace <CRATE::PATH> --format json --quiet` |
| Inspect a file | `cargo fallow inspect --file <PATH> --format json --quiet` |
| Inspect a symbol | `cargo fallow inspect --symbol <CRATE::PATH> --format json --quiet` |
| Check the rules for a proposed file | `cargo fallow guard <PATH> --format json --quiet` |
| Find a shortest import path | `cargo fallow trace --path <FROM> <TO> --format json --quiet` |
| Architecture and boundaries | `cargo fallow architecture --format json --quiet` |
| Health, complexity and file size | `cargo fallow health --format json --quiet` |
| Files and public functions with no test | `cargo fallow health --coverage-gaps --format json --quiet` |
| Functions that do the same work in other words | `cargo fallow similar-code --format json --quiet` |
| Duplicated code | `cargo fallow duplication --format json --quiet` |
| Public API changes | `cargo fallow api --base main --format json --quiet` |
| Security candidates to verify (`--candidates` adds the uncertain ones) | `cargo fallow security --format json --quiet` |
| Feature flags with no effect | `cargo fallow flags --format json --quiet` |
| File growth on a branch | `cargo fallow health --base main --format json --quiet` |
| Explain a rule | `cargo fallow explain <rule> --format json` |
| Preview the fixes | `cargo fallow fix --dry-run --format json --quiet` |
| Apply the fixes | `cargo fallow fix --yes --format json --quiet` |
| Preview a starting configuration | `cargo fallow init --format json --quiet` |
| Save a baseline | `cargo fallow --save-baseline fallow-baseline.json --format json --quiet` |
| Mutation testing of a change | `cargo fallow mutation --in-diff main --format json --quiet` |
| Gate status | `cargo fallow setup hooks status --format json` |
| The JSON Schema | `cargo fallow schema` |

## The commit gate

`cargo fallow setup hooks install --target agent` installs a gate for Claude Code
and Codex. Install it only when the user asks, and run it with `--dry-run`
first: it writes `.claude/` and `.codex/` files. Before each `git commit` and `git push`, the gate runs `cargo fallow` on
the changed files. It blocks only on a new finding: a finding that the base
commit already has does not block. An error of the tool does not block.

When the gate blocks a command:

1. Read the lines of the block message. Each line names a finding:
   `<check>/<rule> <path>:<line> <message>`.
2. Read the full report at the path that the message names, usually
   `.fallow/cargo-gate-report.json`.
3. Fix each finding in the code that you changed. Use
   `cargo fallow explain <rule>` and the `actions` of the finding.
4. For a fixable finding, run
   `cargo fallow fix --dry-run --format json --quiet`, and apply the edits
   as agent rule 6 says.
5. Run the commit or the push again.

Do not skip the gate with `--no-verify`, and do not remove the gate, unless
the user tells you to.

## Baselines and suppressions

- `cargo fallow init --write` adds the configuration tables to the root
  `Cargo.toml` and writes a baseline. Run it only when the user asks.
- `--save-baseline <PATH>` writes the ids of the current findings.
  `--baseline <PATH>` leaves them out. `--no-baseline` ignores the configured
  baseline for one run. The `baseline` key of `[workspace.metadata.fallow]`
  applies the file on each run.
- `// fallow-ignore-next-line <kind>` hides the findings of the next line.
  `// fallow-ignore-file <kind>` in the first ten lines hides the findings of
  the file. In a `Cargo.toml`, the markers start with `#`, for example
  `# fallow-ignore-next-line unused-dependency`. A kind is a check, a rule or
  an alias. A marker that hides no finding gives a `stale-suppression`
  warning. Add a suppression only when the user agrees, and give the reason
  in the comment.
