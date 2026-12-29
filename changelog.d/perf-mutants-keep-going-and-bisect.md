### Performance

- `cargo fallow mutants` finds the mutants that break the schema build in fewer
  builds. One build now collects the errors of all independent targets, also
  after a target with an error.
- When a borrow checker error points to no mutant, `cargo fallow mutants`
  searches in all functions with an error at the same time. It searched for one
  mutant at a time before.

### Fixed

- `cargo fallow mutants` stops the search early when the schema does not compile
  with any mutant. It no longer blames valid mutants for that error.
