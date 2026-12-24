### Fixed

- `cargo fallow mutants` now refuses a `--work-dir` inside the workspace, and a
  temporary folder (`TMPDIR`) inside the workspace. Before, the copy of the
  workspace held itself, and the run failed with `File name too long`. A path
  under the `target` folder is valid.
- `cargo fallow mutants` now resolves a `..` after a missing folder in the path of
  `--target-cache`. Before, it could accept a path under the `target` folder of the
  workspace, and it could refuse a valid path.
- `cargo fallow mutants` now builds a new coverage map and starts a new journal
  after a change of the config in the Cargo home, of a `CARGO_BUILD_*`,
  `CARGO_PROFILE_*` or `CARGO_TARGET_*` variable, of `RUSTDOCFLAGS` or of
  `NEXTEST_PROFILE`. Before, it used the map and the results of the old setting.
- The first build of `cargo fallow mutants` now has a time limit of 1 hour, as
  each other build. Before, the command stopped after 10 minutes, and the error
  said that the package does not build.
