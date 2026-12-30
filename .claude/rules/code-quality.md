---
paths:
  - "**/*.rs"
  - "Cargo.toml"
  - ".clippy.toml"
  - ".rustfmt.toml"
---

# Rust code quality

- Follow the module layer order in `Cargo.toml` and "Module layers" in
  `CONTRIBUTING.md`.
- Every syntax parse goes through `src/parse.rs`. Never call `syn::parse_file`
  directly.
- Module traversal uses `src/modules.rs`. Never add a second `mod` walk.
- Git reads go through `src/diff.rs` (or `src/hooks/base.rs` for hooks).
- File replacements use atomic writes in `src/fsio.rs`.
- Shared wire types come from `fallow-report-protocol`. Never define a second
  copy in this crate.
- Use `FxHashMap` and `FxHashSet` on hot paths where `.clippy.toml` or
  performance calls for them.
- Keep lint suppressions narrow with `#[expect(clippy::..., reason = "...")]`.
- Do not grow any source file over 2000 lines (`scripts/check-file-size.mjs`).
- Normalize paths to workspace-relative `/` separators in output and tests.
