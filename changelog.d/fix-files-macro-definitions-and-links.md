### Fixed

- `cargo fallow files` no longer reports a file that a macro of another file
  declares, as in `macro_rules! modules { () => { mod imp; } }`.
- `cargo fallow files` no longer reports a file that another package compiles
  through a symbolic link.
