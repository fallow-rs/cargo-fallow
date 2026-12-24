### Fixed

- `cargo fallow mutants` now refuses a `--work-dir` inside the workspace, and a
  temporary folder (`TMPDIR`) inside the workspace. Before, the copy of the
  workspace held itself, and the run failed with `File name too long`. A path
  under the `target` folder is valid.
- `cargo fallow mutants` now resolves a `..` after a missing folder in the path of
  `--target-cache`. Before, it could accept a path under the `target` folder of the
  workspace, and it could refuse a valid path.
