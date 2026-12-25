### Performance

- `cargo fallow visibility` and `cargo fallow visibility --trace` now cache
  intermediate trait lookups, index public items per module for glob
  re-exports, skip per-module tracking for multi-crate name groups, and reuse
  resolved credits and surface state in `--trace`.
