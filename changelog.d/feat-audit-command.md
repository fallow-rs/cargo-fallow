### Added

- `cargo fallow audit` gives a `pass`, `warn` or `fail` verdict on a change. It
  compares the working tree with the merge base of `--base <REF>` and marks each
  finding with `introduced`. Only introduced findings fail the run, and an item
  that the change makes unused counts also in a file that the diff does not
  show. `--gate all` counts each finding in the changed files.
- `cargo fallow audit --brief` prints a review brief with the size, the review
  order, the affected files, the API and dependency changes, and the decisions.
  `--decisions` prints only the decisions.
- `cargo fallow audit` has the comment and review formats. Its review has a
  comment only on a line that the change adds.

### Fixed

- `cargo fallow fix` and the `deps` check find a dependency in a table whose
  `cfg` has a trailing comma, for example `cfg(any(unix, windows,))`.
