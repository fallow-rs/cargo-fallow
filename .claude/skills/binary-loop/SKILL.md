---
name: binary-loop
description: Iteratively reduce cargo-fallow release binary size using cargo-bloat and release-build measurements while preserving features, performance, and compatibility. Use when asked to shrink or optimize cargo-fallow binary size.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Binary size loop

1. Measure the stripped release binary (`cargo build --release --locked`) and
   capture `cargo bloat --release` evidence.
2. Select one dependency, monomorphization, Cargo feature, or codegen
   contributor.
3. Implement one bounded change.
4. Rebuild with identical release profile settings and compare binary size
   and runtime behavior.
5. Keep the change only when binary size improves and `cargo nextest run --locked`
   plus `cargo clippy --all-targets --locked -- -D warnings` pass.
6. Repeat until the target is met or remaining candidates have poor
   tradeoffs.
7. Run `review` with `rust-reviewer`.

Do not drop supported targets, `--precise` feature integrity, or public
behavior without explicit scope.
