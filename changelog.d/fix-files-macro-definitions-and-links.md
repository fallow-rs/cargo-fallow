### Fixed

- `cargo fallow files` no longer reports a file that a macro of another file
  declares, as in `macro_rules! modules { () => { mod imp; } }`.
- `cargo fallow files` no longer reports a file that another package compiles
  through a symbolic link.
- `cargo fallow files` no longer reports a file that the code of a doc comment
  includes.
- `cargo fallow files` parses the file of an `include!` call with the edition of its
  crate. Before, it skipped a package of an older edition when the file has a name
  that is a keyword in edition 2024, for example `gen`.

### Changed

- `cargo fallow files` reads more packages. A macro with no `#[macro_export]` that
  declares a module with a name from its input now skips only its own package. An
  `include!` of the `OUT_DIR` folder skips no package, also with macro input. So the
  command can report files that it did not read before.
