### Fixed

- `cargo fallow mutants --no-schema` gives the status `no_coverage` to a mutant
  of a schema operator that no build compiles. Before, the mutant got the status
  `survived`, and `--fail-on-survivors` failed.
- With `--tier`, `kill_matrix.reasons` names the flag, for example
  ``the run held only the mutants of `--tier schema` ``. Before, the reason named
  the schema tier also when `--no-schema` ran each mutant as a rebuild.
