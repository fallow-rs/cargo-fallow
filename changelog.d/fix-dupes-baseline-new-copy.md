### Fixed

- `cargo fallow dupes --baseline` reports a clone group again when a function of
  the saved group gets a new copy. Before, the baseline hid the group when each
  copy was in a function of the saved group.
- A baseline file now has the `tokens` of each copy of a clone group. A change
  of the line breaks then does not make a saved group new. Save the baseline
  again to add the field.
