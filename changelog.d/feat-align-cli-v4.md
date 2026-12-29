### Breaking

- Bare `cargo fallow` now runs the combined analysis (`dead-code`, `duplication`, `health`, and `architecture`) and emits JSON with `"kind": "combined"`. The old `check` subcommand returns an error with a replacement hint.
- Replace `deps`, `files`, and `visibility` with `cargo fallow dead-code` and `--only-rules` or `--skip-rules`.
- Replace `boundaries` with `cargo fallow architecture`, `dupes` with `cargo fallow duplication`, `size` and `complexity` with `cargo fallow health`, and `mutants` with `cargo fallow mutation`.
- Replace `hooks`, `agent`, and `ci-template` top-level commands with `cargo fallow setup hooks`, `cargo fallow setup agent`, and `cargo fallow setup ci-template`.
- Rename `--only` and `--skip` to `--only-analyses` and `--skip-analyses` on combined runs.
- Rename duplication modes to `exact`, `structural`, and `loose`. Legacy v3 mode names (`strict`, `mild`, `weak`, `semantic`) return an error with replacement hints.
- Enforce error-severity findings by default on every output format. Use `--report-only` to report findings without failing the exit code, `--fail-on-findings` to promote warnings to failures, and `--ci` for `--format sarif --fail-on-findings --quiet`.
- Move `[workspace.metadata.fallow.dupes]` to `[workspace.metadata.fallow.duplication]`, and move `[workspace.metadata.fallow.size]` and `[workspace.metadata.fallow.complexity]` under `[workspace.metadata.fallow.health]`.

### Added

- Add `--only-rules` and `--skip-rules` for rule-level selection across `dead-code`, `architecture`, `health`, and `duplication` runs.
- Add `--base <REF>` as an alias for `--changed-since <REF>`, and add `--no-baseline` to ignore configured baseline files.
- Add `--report-only`, `--fail-on-findings`, `--no-findings-gate`, and `--ci` gate flags, aligned with `fallow` v4.1.0.
- Add short flags `-f` (`--format`), `-q` (`--quiet`), and `-v` (`--version`).

### Changed

- Align the GitHub Action (`action.yml`) and GitLab CI template (`ci/gitlab-ci.yml`) inputs, commands, and gate flags with the `fallow` v4.1.0 CLI contract.
- Default `cargo fallow hotspots --since` to `12m` to match `fallow` v4.1.0.
