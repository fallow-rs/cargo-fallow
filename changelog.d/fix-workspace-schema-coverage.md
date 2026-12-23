### Fixed

- With `--test-workspace`, `cargo fallow mutants` runs the workspace tests for a
  schema mutant when only a workspace member enables the feature of its code.
  Before, the mutant got `no_coverage`, and `--fail-on-survivors` could pass on
  a mutant that survives. A mutant that breaks only the workspace build now runs
  as a rebuild.
- With `--test-workspace`, a mutant also runs the workspace tests when the
  package has no test, or when only its doctests run. Before, the mutant got
  `no_coverage`.
- With `--test-workspace`, `doctests_run` and `duration_ms` of a mutant also
  count the package tests, and `schema.moved_to_rebuild` also counts the
  mutants that moved in the workspace build.
