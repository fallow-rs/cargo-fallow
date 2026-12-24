### Fixed

- `cargo fallow deps` and `cargo fallow check` leave `Cargo.lock` as it was
  when the `feature-unification-drift` rule runs. Before, the `cargo tree`
  runs of the rule created a lock file or changed a stale one.
- Two runs at the same time in a workspace with no `Cargo.lock` no longer stop
  with "cannot remove". Before, the commit gate then let a commit pass with no
  check. Two overlapping runs can still leave a new lock file behind.

### Security

- The human output of `cargo fallow files`, the `parse-error` file list and
  each warning replace control characters and Unicode line separators with a
  space. Before, a line break in a file name started a new line in the
  output. GitHub Actions reads a line that starts with `::error` as a workflow
  command. Other human sections and error messages still write paths as they
  are.
