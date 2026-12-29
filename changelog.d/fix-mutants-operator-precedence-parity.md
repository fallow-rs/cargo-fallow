### Fixed

- `cargo fallow mutants` groups the operands of a mutant in the same way in the
  schema build and in a rebuild. In `a && b && c`, a rebuild of the inner `&&`
  mutant ran `a || (b && c)`, and the schema build ran `(a || b) && c`. The `&`
  to `|` mutant had the same difference next to `&`, `^` or `|`. Now both builds
  run `(a || b) && c`. The id of each mutant stays the same.
