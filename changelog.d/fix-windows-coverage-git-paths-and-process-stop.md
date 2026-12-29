### Fixed

- On Windows, `cargo fallow mutants` now reads the coverage data of the tests. Before, no line had data, so each mutant ran each test, and a mutant on a line that no test executes did not get `no_coverage`.
- On Windows, `cargo fallow mutants` now stops the whole process tree of a run that is over the time limit. Before, a child process of a test could continue.
- On Windows, `killed_by` and the other doctest names in the `cargo fallow mutants` report now have `/` separators.
- On Windows, `cargo fallow size --staged` and `cargo fallow check --staged` now ignore the index of another repository in `GIT_INDEX_FILE`. Before, the growth gate could read that index and pass.
- On Windows, the agent gate now checks a workspace below the git top level when the session starts at the top level.
