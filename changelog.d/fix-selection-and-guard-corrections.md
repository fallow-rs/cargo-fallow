### Fixed

- `cargo fallow mutants --in-diff` finds the changed lines of a file with a
  space in its path. Before, it listed no mutant for such a file.
