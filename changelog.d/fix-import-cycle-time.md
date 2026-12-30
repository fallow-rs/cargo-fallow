### Fixed

- `cargo fallow` no longer runs without end on modules that import each other
  through a glob re-export, as in `pub use child::*` in a module and `use
  super::Name` in its children. Helix has such modules. Its analysis now takes
  about one second.
