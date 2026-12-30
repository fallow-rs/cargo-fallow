---
paths:
  - "src/graph/**"
  - "src/modules.rs"
  - "src/parse.rs"
  - "src/deps/**"
  - "src/visibility/**"
  - "src/files/**"
  - "src/structure/**"
  - "src/api/**"
  - "src/test_integrity/**"
  - "src/coverage_gaps/**"
  - "src/security/**"
  - "src/flags/**"
---

# Analysis and graph invariants

- False positives are not acceptable. When syntax cannot decide, credit the
  item and do not report it.
- Fix the earliest incorrect pipeline layer (`workspace -> modules -> parse ->
  graph -> check -> scope/baseline/suppress -> render`).
- Preserve parity across `--changed-since`, `--baseline`, inline
  suppressions, `audit --base`, `watch`, `lsp`, `mcp`, and all output formats.
- Keep opt-in checks (`security`, `flags`, `test-integrity` preview) isolated
  so default commands do not run them unless configured or requested.
- When touching `src/visibility/precise/`, keep every `ra_ap_*` crate pinned
  to the exact same release version.
- Validate analysis changes against cargo-fallow itself and the corpus in
  `tests/corpus/README.md`.
