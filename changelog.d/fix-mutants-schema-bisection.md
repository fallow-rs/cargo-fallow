### Fixed

- `cargo fallow mutants` keeps valid mutants in the schema when repeated
  bisections need more builds than the limit for full rounds.

### Performance

- `cargo fallow mutants` skips a second probe after a removal when the
  compiler already found every mutant that the schema keeps.
