---
name: perf-loop
description: Iteratively optimize cargo-fallow performance with interleaved before-and-after benchmarks and output-parity checks. Use when asked to profile or speed up cargo-fallow analysis.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Performance loop

1. Select a real-world workspace workload and verify the bottleneck exists on
   current `origin/main` before changing code.
2. Build release binaries (`cargo build --release --locked`) for both the
   base commit (saved under `.plans/<task>/cargo-fallow-base`) and the
   candidate (`./target/release/cargo-fallow`).
3. Profile the hot path before editing so the change targets a measured
   bottleneck, not a guess.
4. Implement one bounded optimization at a time.
5. Verify byte-identical JSON output (`--format json --quiet --report-only`)
   between the base binary and the candidate on the benchmark workload and on
   cargo-fallow itself.
6. Measure with at least 5 interleaved pairs (base, candidate, base,
   candidate, ...) and record run count, median, spread, and host load. Under
   shared host load, compare CPU time as well as wall time.
7. Keep the change only when the speedup is reproducible, output is
   identical, and all tests and Clippy checks pass. Drop any change with no
   measurable gain.
8. Run `review` with `rust-reviewer` (and any affected output lens).

Never report performance gains from debug builds or non-interleaved runs.
