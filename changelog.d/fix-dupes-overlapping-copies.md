### Fixed

- `cargo fallow dupes` reports copies that follow each other directly when the
  next item starts with the same tokens, for example a third `for` loop. Before,
  the report left out the group or its middle copy. A run can report new clone
  groups, and existing groups can change fingerprint or go away. Save the
  duplication baseline again so `--fail-on-stale-baseline` stays in sync.
