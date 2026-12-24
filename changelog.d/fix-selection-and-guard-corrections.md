### Added

- `cargo fallow tests map` records its feature flags in the map. `tests select`
  gives them in `feature_flags` of the JSON output and in the `run:` line. A map
  of an older version still loads.

### Fixed

- `cargo fallow mutants --in-diff` finds the changed lines of a file with a
  space in its path. Before, it listed no mutant for such a file.
- The `run:` line of `cargo fallow tests select` repeats `--map` and
  `--manifest-path`. Before, the printed command stopped or read another map.
- The git calls of `cargo fallow tests` ignore the git variables that a hook
  sets, such as `GIT_DIR` and `GIT_INDEX_FILE`. Before, `tests select` in a hook
  of a linked worktree could select each test.
- The memory guard of `cargo fallow mutants` no longer leaves a process stopped
  when the resume comes at the same time as the stop, or when the run ends
  directly after the stop.
