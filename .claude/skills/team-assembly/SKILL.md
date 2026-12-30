---
name: team-assembly
description: Select the minimum complete reviewer team for a cargo-fallow change based on touched paths, contracts, integrations, and risk. Use when assembling reviewers for a pre-merge review.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Assemble reviewers

Each file under `.agents/agents/` is a review lens: a checklist with its key
files. Pick the lenses that the change reaches. This table is a menu, not a
required set.

| Lens | Use when the change touches |
|---|---|
| `rust-reviewer` | Rust code under `src/` or `Cargo.toml` |
| `cli-output-reviewer` | Human CLI output, `src/console.rs`, colors, or terminal layout |
| `json-output-reviewer` | JSON output, `actions`, `fallow-report-protocol`, `src/schema/`, or `docs/output-schema.json` |
| `ci-formats-reviewer` | SARIF, CodeClimate, compact, Markdown, GitHub, or badge renderers |
| `ci-integration-reviewer` | `action.yml`, `action/`, or `ci/` (GitHub Action, GitLab CI) |
| `lsp-reviewer` | `src/lsp/`, `src/rpc.rs`, or editor diagnostic and quick-fix behavior |
| `mcp-reviewer` | `src/mcp/`, `src/rpc.rs`, or MCP tool definitions and schemas |
| `user-panel` | A user-facing design decision (see `panel-review`) |

1. Read the current diff against `origin/main`.
2. Map touched paths and behavioral effects to lenses. Add a lens for each
   downstream consumer when a contract changes, not only for the changed
   files.
3. Apply the lenses yourself by default. Start a separate independent
   reviewer for the conditions in `review` step 3. Give that reviewer the
   diff, the goal, and the primary source files, not your conclusion.
4. A reviewer reports findings. The coordinator rules on each finding using
   `review` step 4. A majority of approvals does not outweigh a demonstrated
   defect.
