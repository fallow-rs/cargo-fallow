### Added

- Save JSON and SARIF files in one run with `--json-file` and `--sarif-file`.
  Use `-o` for the primary output and `--lean` or `--pretty` for JSON.
- Use `cargo fallow report --from` to render a saved report or prepare a GitHub or GitLab review.
  Add `--mutation-report` to include mutation results in comments and summaries.
- Use `cargo fallow viz` to explore imports and hotspots in an offline HTML map.
