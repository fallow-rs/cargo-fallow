### Added

- The JSON report of `cargo fallow visibility` lists in `graph.gaps` the code
  that the command cannot read. `summary.held` counts the candidates that this
  code can use.

### Changed

- `cargo fallow visibility --trace` writes `graph-gap` in place of
  `opaque-include` in `holds`.

### Fixed

- `cargo fallow visibility` puts an item in `undecided` when a file that does
  not parse can use it. Before, the item got a finding.
- `cargo fallow visibility` puts an item in `undecided` when the code behind a
  macro such as `tonic::include_proto!` can use it. Before, the item got a
  finding.
- `cargo fallow deps` skips the package that declares a file that does not
  parse. Before, it skipped the package whose folder holds the file. It also
  skips a package when an `include!` file, a macro or a function declares it.
