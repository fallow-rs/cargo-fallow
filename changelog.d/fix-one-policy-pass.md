### Changed

- Single-command markdown output now includes `Scope:` and `Baseline:` notes,
  matching `cargo fallow check`.
- Runs with `--save-baseline` and `--fail-on-issues` now report gates as not
  enforced in human and SARIF output.

### Fixed

- Single commands with `--explain` now include `stale-suppression` in
  `_meta.rules` when a stale suppression comment exists.
- Runs now judge baseline entries and suppression comments as stale only for
  rules they look for: active `visibility` kinds, `size` only with a growth
  comparison, and `complexity-crap` only with `--coverage`.
