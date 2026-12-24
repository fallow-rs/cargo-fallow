### Fixed

- `cargo fallow visibility` no longer reports a constant, unit struct or unit
  variant that code matches only as a bare identifier pattern through a glob
  import.
