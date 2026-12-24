### Fixed

- `cargo fallow mutants` no longer makes the mutant `{ Default::default() }`
  for the `default` function of an `impl Default` block. That mutant called
  itself, and the report counted the stack overflow as a kill. The mutation
  score of a package with such a function can go down.
- The mutant of `a as u32 >> b` is now `(a as u32) << b`. Before, the mutant
  did not parse and got the status `compile_error`. The mutant now counts in
  the mutation score, and it can survive.
