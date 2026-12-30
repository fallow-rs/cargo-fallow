### Fixed

- The error of a failed `cargo metadata` run names the cause. The first line of
  progress or a warning no longer replaces it, as in `cargo metadata failed:
  info: syncing channel updates`.
