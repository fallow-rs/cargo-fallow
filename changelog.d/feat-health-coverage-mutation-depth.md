### Added

- `health --coverage-gaps` reports the source files (`untested-file`) and the
  public library functions (`untested-export`) that no test runs. With
  `--coverage`, the LCOV data decides. Without it, the module graph decides, and
  the check compiles nothing. The gate is `health-coverage-gaps`.
- `mutation --list` also has the name `--plan`. With `--skipped`, the list has
  each mutant that a run leaves out because it cannot change a result. The JSON
  report gives its id, operator, reason, location and change in `skipped`, and
  the count of each reason in `summary.skipped_by_reason`.
- `mutation --typecheck` compiles mutants alone with `cargo check`. A survivor
  that does not compile gets the status `compile_error` and leaves the score.
  `--typecheck=all` checks each mutant before its tests.
- `similar-code` finds pairs of functions that do the same work with other names
  or another structure. The search is local and has no gate.
