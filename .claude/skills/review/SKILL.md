---
name: review
description: Review a cargo-fallow branch, pull request or diff before the merge. Use after implement, or when asked to review a change.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Review

1. Read the complete diff against `origin/main`.
2. Use `team-assembly` to map the touched paths and behavioral effects to
   reviewer lenses under `.agents/agents/`.
3. When the change touches analysis results, a public output contract,
   `src/lsp/`, `src/mcp/`, `action/`, `ci/`, or the release workflow, get one
   independent reviewer of another model family that sees the diff and the
   primary source files, not your conclusions. Otherwise apply the selected
   lenses yourself.
4. Reproduce each finding before you act on it:
   - trace the call site before you accept a bug claim;
   - drop style preferences and "a different design also works" unless the
     reviewer demonstrates a concrete failure or cost;
   - read the diff or the command output that the reviewer cites.
5. Mark each finding `APPROVE`, `CONCERN`, or `BLOCK`. Fix every `BLOCK` and
   every confirmed defect. Prove each fix, and commit a permanent test only
   when it clears the keep bar in `CONTRIBUTING.md#test-evidence`.
6. When the analysis changed, run the corpus check of
   `tests/corpus/README.md` and explain each new or lost finding.
7. Run the tests and gates that each fix touches.
