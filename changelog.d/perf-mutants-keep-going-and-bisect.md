### Performance

- `cargo fallow mutation` finds the mutants that break the schema build in fewer
  builds when the errors are in more than one target. One build now collects the
  errors of all independent unit test and integration test targets.
- When a compiler error points to no mutant, `cargo fallow mutation` usually
  needs fewer builds to find the cause. It searches in all functions with an
  error at the same time, and it tries mutants that are next to a broken mutant
  first. The total limit of builds for one schema is now 80. It was 64.

### Fixed

- `cargo fallow mutation` stops this search early when the schema does not compile
  with any mutant. The search no longer blames valid mutants for that error.
