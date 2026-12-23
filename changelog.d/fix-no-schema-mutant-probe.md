### Fixed

- `cargo fallow mutants --no-schema` gives the status `no_coverage` to a mutant
  of a schema operator that no build compiles. Before, the mutant got the status
  `survived`, and `--fail-on-survivors` failed.
- With `--tier`, `kill_matrix.reasons` names the flag, for example
  ``the run held only the mutants of `--tier schema` ``. Before, the reason named
  the schema tier also when `--no-schema` ran each mutant as a rebuild.
- A `match` arm with a block body and no comma no longer stops the check for
  uncompiled rebuild mutants. Before, one such arm in uncompiled code gave each
  uncompiled mutant of the package the status `survived`.
- With `--test-workspace`, a rebuild mutant runs the workspace tests when only a
  workspace member enables the feature of its code. Before, a mutant of a
  rebuild operator got `no_coverage`.
