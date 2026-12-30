---
name: rust-review
description: Review Rust code changes in cargo-fallow for correctness, performance, safety, and project conventions. Use when changes touch Rust source files under src/ or tests/.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Rust review

Apply the lens in `.agents/agents/rust-reviewer.md` and the rules in
`.claude/rules/code-quality.md`.

Read the path-scoped rule file for each touched area:

- `.claude/rules/analysis-and-graph.md`
- `.claude/rules/cli-and-output.md`
- `.claude/rules/mutation.md`
- `.claude/rules/lsp-and-mcp.md`
- `.claude/rules/testing.md`

[Subsystem checks](references/subsystem-checks.md) lists targeted checks for
bounded parsing, module walks, attribution surfaces of a new rule, mutation
process safety, `--precise` worker invariants, and cross-platform path
handling. Apply every check whose condition the diff meets.

Report only high-confidence findings in the output format of the lens.
