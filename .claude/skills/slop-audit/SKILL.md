---
name: slop-audit
description: Audit cargo-fallow for unnecessary code, misleading tests, redundant abstractions, avoidable copying, and stale maintenance guidance. Use for a requested slop audit or deep cleanup pass.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Slop audit

Use the native `implement -> review -> ship -> sweep` lifecycle for accepted
changes. Read `AGENTS.md` and `CONTRIBUTING.md` to respect module layers and
invariants.

## Evidence before cleanup

Keep a temporary ledger under `.plans/` (ignored by git). Cover the touched
domains across the pipeline (`workspace`, `modules`, `parse`, `graph`,
analyzers, `render`, `lsp`, `mcp`, `action`/`ci`, and `scripts/`):

- **tests**: tautologies, shadow implementations, unreachable assertions,
  weak failure injection, and duplicate behavior coverage;
- **abstractions**: single-use forwarding wrappers, test-only seams,
  speculative flags, duplicated path normalization or derived state;
- **runtime cost**: avoidable owned copies, intermediate collections,
  repeated parses or walks;
- **failure behavior**: swallowed errors, silent fallbacks, leaked child
  processes or temp files;
- **ownership**: `fallow-report-protocol` duplication, public CLI/JSON
  contracts, mutation safety boundaries;
- **maintenance**: stale comments, dead docs routes, unused dependencies
  (`cargo shear`), and drifted adapters.

Record exact paths, real callers, the proposed simplification, retained
behavioral coverage, and validation evidence. A search hit is a hypothesis,
not a finding.

Before removing a test, show which remaining executed assertion preserves the
same contract. For misleading tests, inject a realistic fault and show that
the old test passes while the replacement fails. Apply
`CONTRIBUTING.md#test-evidence` to every kept or replacement test.

A comment that apologizes for or explains a surprise flags the code for a
cleanup: simplify the code, then remove the comment. Check all modified
comments with `node scripts/check-comment-quality.mjs --all`.

Trace private helpers through all callers before inlining. Preserve public
contracts, compatibility fallbacks, distinct regressions, and safety guards.

## Completion

Run `cargo nextest run --locked`, `npm run test:scripts`,
`hk run pre-commit --all`, and corpus verification when analysis code
changed. Stop when accepted findings are resolved, independent review has
no `BLOCK` findings, and merged-commit CI is green.
