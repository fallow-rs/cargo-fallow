### Added

- `cargo fallow tests map` runs each test of the workspace one time with
  coverage and writes a map from each function to the tests that run it.
  `cargo fallow tests select` reads the map and prints the tests that the
  changes since the map commit can affect, also as a nextest filter
  expression. See `docs/test-selection.md`.
