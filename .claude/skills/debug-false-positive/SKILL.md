---
name: debug-false-positive
description: Diagnose and fix a cargo-fallow false positive or false negative through workspace loading, module walking, parsing, graph resolution, rule analysis, filtering, and corpus verification. Use when investigating a reported false positive or false negative.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Debug a false result

A false positive on valid Rust code is not acceptable. When syntax cannot
decide, credit the item and do not report it.

1. Reproduce on current `main` using the local build with
   `cargo run --bin cargo-fallow -- ... --format json --quiet`. Save one
   minimal command that shows the wrong result before editing any code.
2. Reduce the reproduction to a minimal workspace fixture without losing the
   wrong behavior.
3. State the suspected cause before each probe, and choose a probe that can
   disprove it. Use `--trace <CRATE::PATH>` or `--trace-dependency <DEP>`
   when applicable.
4. Trace the finding through the pipeline layers:
   `workspace -> modules -> parse -> graph/resolve -> rule -> scope/baseline/suppress -> render`.
5. Fix the earliest incorrect layer. Fix the underlying pattern, not a single
   fixture name. After 3 failed attempts, stop, write down the shared
   assumption, and verify it from source before a fourth attempt.
6. Prove the fix with a test that fails on the old code and passes with the
   fix. Commit a permanent test only when it clears the keep bar in
   `CONTRIBUTING.md#test-evidence`.
7. Validate against real workspaces: run the fixed debug build on
   cargo-fallow itself and run the corpus check in `tests/corpus/README.md`,
   explaining every new or lost finding.
8. Run `review` with the affected lenses from `team-assembly`.

Do not tune expected output around one fixture when the semantic model needs
a general fix.
