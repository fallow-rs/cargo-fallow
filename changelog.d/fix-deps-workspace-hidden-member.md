### Fixed

- `cargo fallow deps` and `cargo fallow fix` keep a `[workspace.dependencies]`
  entry when a comment, a rule set to `"off"`, or `--package` hides an
  inheriting member finding. Remove any old baseline entry or root suppression
  comment that worked around this bug.
