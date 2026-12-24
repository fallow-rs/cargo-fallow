### Fixed

- `cargo fallow files` no longer reports a `.rs` template because
  `include_str!` reads a text file in the same folder.
- The advice of `feature-unification-drift` no longer gives a registry
  version. It now names the features to add to the entry, which is also right
  for a path crate and for a git crate.
- `cargo fallow visibility --precise` keeps `test_only: true` from the fast
  check instead of dropping it. Before, the JSON report gave its action
  `auto_fixable: true`.
- A usage error with `--format github-annotations` or `--format github-summary`
  now writes its `::error` command or its summary to stdout.
- A report shows the `baseline` key of `[workspace.metadata.fallow]` as
  written. Before, it showed an absolute path.
- The job summary of the GitHub Action escapes markdown and HTML in the
  message and in the path of a finding.
- The action of a `misplaced-dependency` finding gives the right reason when a
  feature of the package names the dependency. Before, it said that a feature
  cannot name a dev-dependency, but Cargo accepts that.
