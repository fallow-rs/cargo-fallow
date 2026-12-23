### Fixed

- `cargo fallow dupes --baseline` reports a clone group again when a function of
  the saved group gets a new copy. Before, the baseline hid the group when each
  copy was in a function of the saved group.
