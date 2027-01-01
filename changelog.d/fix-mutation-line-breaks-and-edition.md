### Fixed

- `cargo fallow mutation` now keeps line breaks and comments between operands when
  rebuilding a comparison or shift mutant (#492).
- `cargo fallow mutation` now keeps source line numbers in schema builds for
  operators that span more than one line (#500).
- `cargo fallow mutation` now uses the oldest target edition for a file that
  targets with different editions share (#501).
