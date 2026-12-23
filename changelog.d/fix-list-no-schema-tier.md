### Fixed

- `cargo fallow mutants --list --no-schema` gives each mutant the tier
  `rebuild`, as a run does. `schema.candidates` is then 0.
- With `--no-schema`, `rebuild.candidates` of a run also counts the mutants of
  the schema operators.
