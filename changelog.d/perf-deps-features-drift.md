### Performance

- `cargo fallow deps` scans workspace files for `unused-feature` in parallel
  with reused 64 KiB read buffers, skips `canonicalize` on non-symlink files,
  avoids double-scanning binary files, and indexes member-enabled features in
  linear time.
- `cargo fallow deps` and `cargo fallow check` run `feature-unification-drift`
  `cargo tree` commands in parallel and overlap them with the other checks.
