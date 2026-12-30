# Skills

This directory holds the maintainer workflows of cargo-fallow. Codex and
other Agent Skills clients read it directly. Each objective goes through the
lifecycle:

1. `implement`: prove the change, write it, validate it, and open a pull
   request.
2. `panel-review`: review user-facing or design-heavy changes with simulated
   user personas (when applicable).
3. `review`: assemble affected lenses via `team-assembly`, get an independent
   review when required, and fix each confirmed finding.
4. `ship`: merge with pinned auto-merge (or by hand in T3 Code), watch the CI
   of the merged commit, and clean up.
5. `sweep`: verify each acceptance criterion, each follow-up, and each
   worktree.

Additional workflow skills cover focused tasks: `rust-review`, `open-pr`,
`address-pr-comments`, `triage-issue`, `debug-false-positive`,
`fix-gh-actions`, `perf-loop`, `coverage-loop`, `slop-audit`, `binary-loop`,
and `cargo-fallow-release`.

`skills/cargo-fallow/` is the canonical end-user skill. The generator mirrors
it into `.agents/skills/cargo-fallow/` and `.claude/skills/cargo-fallow/`.

`.claude/skills/` holds the Claude adapter of each skill. Do not edit it.
Edit the source here (or under `skills/`), then run
`npm run generate:agent-adapters`. CI runs `npm run check:agent-adapters` and
fails on drift.
