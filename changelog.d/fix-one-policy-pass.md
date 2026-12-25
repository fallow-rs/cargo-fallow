### Changed

- Single-command markdown output now includes `Scope:` and `Baseline:` notes,
  matching `cargo fallow check`.
- Runs with `--save-baseline` and a gate flag such as `--fail-on-issues` now
  report gates as not enforced in human and SARIF output.
- `cargo fallow visibility --kind` now judges baseline entries and suppression
  comments for the selected kinds instead of skipping the stale-baseline check.

### Fixed

- Single commands with `--explain` now include `stale-suppression` in
  `_meta.rules` when a stale suppression comment exists.
- Runs now judge baseline entries and suppression comments as stale only for
  rules they look for: active `visibility` kinds and `complexity-crap` only
  with `--coverage`. Entries and comments of `size` are never stale.
