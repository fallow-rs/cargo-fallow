# cargo-fallow agent guide

This file is the router for agents and contributors. Keep it short.

## Start here

1. `README.md` has the CLI contract. `docs/README.md` lists the page of each
   command. `CONTRIBUTING.md` has the build, the gates and the DCO. Read the
   part that the task needs.
2. Load the workflow from `.agents/skills/<name>/SKILL.md`. Each objective
   goes through `implement`, `panel-review` (when the change has user-facing
   or design decisions), `review`, `ship`, and `sweep`. The objective is done
   only when the definition of done in `implement` is true. `.agents/README.md`
   indexes the skills and reviewer agents.

The pull request, the hooks, green CI on the merged commit and a clean
worktree always apply. They protect `main` and other sessions. The
independent reviewer and the corpus check catch analysis and contract errors.
Use them when the change touches `src/`, the JSON, SARIF or CodeClimate
output, `action/`, `ci/` or a workflow. For a docs, comment or config change,
skip them and say so in the report.

Before you edit, check the branch and the worktree. Other agents can work in
the same checkout. When an edit fails or a file looks different, another
session changed it. Read it again and keep that change. `.plans/` is ignored
task state. Do not commit it.

## Architecture

```text
cargo metadata -> workspace model -> gates -> report -> render
```

See "Module layers" in `CONTRIBUTING.md` for the nine-layer import order and its rules in `Cargo.toml`.

- `src/lib.rs` holds the modules and the one public function, `run`.
- `src/main.rs` is a thin binary that calls `run`.
- `src/console.rs` writes stdout, stderr, warnings, progress lines and printable text.
- `src/workspace.rs` runs `cargo metadata` and builds the model. It also holds
  `CargoArgs`, `parse_edition`, `Diagnostic` and `diagnostics`, and runs
  `cargo check` and `rustfmt` for `fix`, and `cargo tree` for `deps`.
  It refuses an output file that is an input of the workspace.
- `src/check/` holds the `check` command: the static checks in one run, the
  combined report and the hotspots attachment.
- `src/gates.rs` computes the parse gate and holds `count_gate` and gate file
  messages.
- `src/runner/` runs the checks of each static command from one `RunSpec`.
- `src/finding.rs` holds the shared finding shape and the CodeClimate output.
- `src/section.rs` holds the output of one check in each format.
- `src/health.rs` computes the health score of the Rust code.
- `src/report.rs` holds the report versions and `RustGateName`.
- `src/render/` writes CLI errors, the human and SARIF output of `deps`,
  `mutants` and the parse gate, and the compact, markdown, GitHub and badge
  formats. `output.rs` writes artifacts. `saved.rs` reads full JSON reports
  for `report --from`. `review.rs` writes comments and inline reviews.
- `src/check/viz.rs` combines the import graph of `trace/path.rs` with file
  hotspots in a self-contained HTML page.
- `src/error.rs` holds the CLI errors and their codes.
- `src/parse.rs` holds the bounded parse. Each parse goes through this module.
- `src/modules.rs` holds the module walk from `mod` declarations, target file
  listing and path prefix matching. The `mutants` command and the module graph
  use the walk. Do not add a second walk.
- `src/source_set.rs` holds the shared source file cache and generated-file
  checks.
- `src/attrs.rs` reads attributes and names from the syntax tree.
- `src/call.rs` reads the call at the place of a finding, for the finding id.
- `src/graph/` holds the workspace module graph: crates, modules, items,
  imports and references, build-script name scans and the name resolution in
  `resolve/`. `folder_macros.rs` finds the files that a proc macro declares from
  a folder. The graph reads them only for their references.
- `src/deps/` holds the `deps` command: the unused dependency rules on top of
  the module graph and `cargo metadata` with the resolve.
- `src/visibility/` holds the `visibility` command. `precise/` holds
  `--precise` mode: a worker process on the `ra_ap_*` crates, behind the
  `precise` Cargo feature. Keep each `ra_ap_*` crate on one version, because
  the crates release together and the API can change in each release.
- `src/structure/` holds the `boundaries`, `size`, `complexity` and `dupes`
  commands, and `similar-code` in `similar/`. `src/structure/mod.rs` lists its
  parts. Their configuration is
  under `[workspace.metadata.fallow]`. `src/structure/git.rs` holds the git
  reads of the size check.
- `src/mutation/` holds the `mutants` command. `src/mutation/mod.rs` lists its
  parts. A mutated binary runs only through `process::run_to_files`, under a time
  limit and the memory guard.
- `src/cli/` holds the command-line interface.
- `src/diff.rs` is the git layer: the one way to run `git`, and only for a
  read. `src/hooks/base.rs` has the one other `git` call, with its own index.
- `src/files/` holds the `files` check: the `.rs` files that no target
  compiles.
- `src/fsio.rs` replaces a file through a temporary file in the same folder
  and a rename.
- `src/macro_modules.rs` reads the module files that a macro call declares:
  `mod name;` in the tokens of the call, and `automod::dir!`.
- `src/audit/` holds the `audit` command: the base ref, the match between the
  findings of the change and of the base commit, the verdict, the review brief
  and the review formats.
- `src/api/`, `src/fix/`, `src/init.rs`, `src/doctor/`, `src/hooks/` and `src/agent/` each
  hold the command with that name. `src/affected/` holds the `tests` command.
- `src/watch/` holds the `watch` command: the list of inputs, the ignore
  patterns and the poll loop. `lsp` uses the same list.
- `src/mcp/` and `src/lsp/` hold the servers with those names, and `src/rpc.rs`
  their JSON-RPC messages. They hold no rule logic. An MCP tool is one entry in
  `src/mcp/tools.rs` that maps its parameters to the flags of a command. A
  quick fix comes from the planner of `src/fix/`.
- `src/runner/retained.rs` keeps the parse of unchanged files between the runs
  of `watch` and `lsp`.
- `src/scope.rs`, `src/baseline.rs` and `src/suppress.rs` remove findings from
  a report: `--changed-since`, `--baseline` and the suppression comments.
- `src/rules.rs` holds the severity of each rule, `src/rule_texts.rs` its prose
  and `_meta` builder, `src/explain.rs` the `explain` command, and
  `src/schema/` the JSON Schema of each JSON document.
- `src/hotspots/` holds the file scores, the hotspots, the snapshots and the
  trend of `check`. `src/trace/` holds the shared parts of `--trace`.
- `src/coverage_gaps/` holds the `coverage-gaps` check of `health`: the code
  that no test runs, from LCOV data or from the module graph.
- `src/security/` holds the opt-in `security` command and `src/flags/` the opt-in
  `flags` command. No other command runs them. `src/structure/visit.rs` gives
  them one value for each source file.
- `src/test_integrity/` holds the preview `test-integrity` rules on the syntax
  trees and the workspace module graph.

Internal parts are modules, not crates. Shared wire types come from
`fallow-report-protocol`. Do not define a second copy of them here.

## CLI contract

- Use `--format json` for machine output and `--quiet` to hide progress.
- Exit `0` when no enforced gate failed.
- Exit `1` when an enforced gate failed.
- Exit `2` for invalid input or an execution error.
- `report` exits `0` after a successful render. Its summary gives the original gate result.
- With `--format json`, an error is a JSON error document on stdout.
- Output paths are relative to the workspace root, with `/` separators.
- The package never installs a binary named `fallow`. That name belongs to
  fallow for TypeScript and JavaScript.

## Running cargo-fallow in this repository

- Run the local build (`cargo run --bin cargo-fallow --`), not an installed
  `cargo fallow` or `cargo-fallow`. `.claude/hooks/pre-bash-guard.py` refuses
  an installed binary on this checkout, while permitting `./target/...`, a
  saved binary under `.plans/`, `--version`, or runs targeting another
  workspace.
- Pass `--format json --quiet` and inspect flags with
  `cargo run --bin cargo-fallow -- <command> --help`.
- Use `--report-only` to inspect findings without enforcing gates.
- Apply fixes only after `fix --dry-run --format json --quiet` and explicit
  approval of the planned edits (`fix --yes`).
- `skills/cargo-fallow/SKILL.md` holds the full end-user CLI contract.

## Validation

The Quality gates section in `CONTRIBUTING.md` lists every gate.
`hk run pre-commit --all` and `hk run pre-push --all < /dev/null` run the
hook gates. The pre-push hook reads git ref lines from stdin. Without the
redirect, it waits with no output.

Proof of a fix is not automatically a permanent CI test. Commit a new test
only when it clears the keep bar in
[`CONTRIBUTING.md`](CONTRIBUTING.md#test-evidence). Zero new tests is valid
(`Tests kept: none`) when ephemeral proof covers a narrow fix and existing
tests keep coverage intact.

## Write for the reader

Write code comments, docs, commit messages, PR text, and changelog entries
for a reader who did not see the session. Do not put the conversation, the
prompt, discarded attempts, or the edit history into them. Describe the code
as it is now. For a regression, state what breaks without the code, and link
the issue. `scripts/check-comment-quality.mjs` blocks narration and history
comments in the pre-commit hook, the JS Lint CI job, and Claude edits.

## Skills and reviewer agents

- `.agents/skills/` holds the canonical maintainer workflows. Codex and other
  Agent Skills clients read it directly.
- `skills/cargo-fallow/` holds the released end-user skill. The generator
  mirrors it into `.agents/skills/cargo-fallow/` and
  `.claude/skills/cargo-fallow/`.
- `.agents/agents/` holds the canonical reviewer lenses.
- `scripts/generate-agent-adapters.mjs` generates `.claude/skills/`,
  `.claude/agents/`, and `.codex/agents/*.toml`. Edit only the canonical
  source (`skills/` or `.agents/`), then run
  `npm run generate:agent-adapters`. CI and `hk` run
  `npm run check:agent-adapters`.
- `.claude/rules/` holds path-scoped constraints for Claude sessions.
- `.claude/settings.json` wires the Bash guard, pre-commit format and typo
  check, comment-quality guards, and `SessionStart` hidden-unicode scan.

## Git

- Sign commits with `git commit -S -s`. The `-s` flag adds the DCO sign-off.
- Use conventional commit prefixes: `feat:`, `fix:`, `chore:`, `docs:`,
  `refactor:`, `test:`, `ci:`.
- Do not add AI attribution or `Co-Authored-By` trailers.
- Before you commit, check `git status` and the staged paths.
