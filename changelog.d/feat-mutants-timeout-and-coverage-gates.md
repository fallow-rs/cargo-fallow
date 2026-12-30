### Added

- `cargo fallow mutation` has two more gates. `--fail-on-timeout` fails the run when a mutant times out, and `--fail-on-no-coverage` fails it when no test executes a mutant. `--allow-no-coverage <ID>` accepts one such mutant.
