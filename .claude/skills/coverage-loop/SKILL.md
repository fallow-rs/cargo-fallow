---
name: coverage-loop
description: Iteratively improve cargo-fallow Rust test coverage with cargo-llvm-cov, prioritizing meaningful untested behavior and preserving runtime correctness. Use when asked to raise Rust test coverage.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Coverage loop

1. Capture a coverage baseline with `cargo llvm-cov` matching the CI Coverage
   workflow settings.
2. Select uncovered behavior by defect risk and user impact, not by easiest
   line count.
3. Add behavior-focused tests that clear the keep bar in
   `CONTRIBUTING.md#test-evidence` and survive internal refactors.
4. Re-run targeted tests and the same coverage command to verify the gap
   closed.
5. Keep only tests that lock a real invariant or prevent a real regression.
6. Repeat until the selected risk area is covered or remaining gaps require a
   separate design change.
7. Run `review` and `hk run pre-commit --all`.

Do not add assertions that only execute lines without verifying behavior.
