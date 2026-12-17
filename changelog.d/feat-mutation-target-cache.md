### Performance

- `cargo fallow mutants` shares one Cargo target folder across the clean,
  coverage, and schema builds of a run so external dependencies compile once.

### Added

- `cargo fallow mutants --target-cache <PATH>` reuses compiled dependency
  artifacts across consecutive single-package runs in a workspace. An
  exclusive file lock and per-package cleanup keep the cache isolated.
