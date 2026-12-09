---
name: review
description: Review a cargo-fallow branch, pull request or diff before the merge. Use after implement, or when asked to review a change.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Review

1. Read the complete diff against `origin/main`.
2. When the change touches analysis results, a public output contract,
   `action/`, `ci/` or the release workflow, get one independent reviewer
   that sees the diff and the code, not your conclusions. Otherwise apply
   the lenses yourself. Use the lenses that the diff touches:
   - Rust correctness, the parse layer and the `mutants` safety rules in
     `CONTRIBUTING.md`;
   - the CLI contract of `AGENTS.md`: exit codes, the JSON error document,
     sorted output and the SARIF and CodeClimate formats;
   - the GitHub Action under `action/` and the GitLab template under `ci/`;
   - the release workflow and `docs/release-procedure.md`.
3. Reproduce each finding before you act on it:
   - trace the call site before you accept a bug claim;
   - drop style preferences and "a different design also works";
   - read the diff or the output that the reviewer cites.
4. Mark each finding `APPROVE`, `CONCERN` or `BLOCK`. Fix each block and
   each confirmed defect. Prove each fix, and commit a permanent test only when
   it clears the keep bar in `CONTRIBUTING.md#test-evidence`.
5. When the analysis changed, run the corpus check of
   `tests/corpus/README.md`. Explain each new or lost finding.
6. Run the tests that each fix touches.
