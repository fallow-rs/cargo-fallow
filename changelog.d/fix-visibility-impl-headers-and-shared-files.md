### Fixed

- `cargo fallow visibility` now reports `unnecessary-public` instead of
  `dead-public` when an `impl` header or a shared-file example uses the item
  (#487).
- `cargo fallow visibility` now keeps a shared-file item `pub` when a
  non-library target exposes it in a public signature or trait `impl` (#490).
- `cargo fallow visibility` now resolves `use` and `type` aliases on `impl`
  blocks so header bounds stay `pub`, and ignores alias bounds and doc links
  (#497).
- `cargo fallow visibility` now preserves restricted items, constant-held
  `impl` blocks, primitive-type trait `impl` headers, and trait generic
  arguments in `impl` headers (#499).
- `cargo fallow visibility` now holds signature and doc-link targets of manual
  public findings so automatic `pub(crate)` edits stay valid (#504).
