### Added

- Add `cargo fallow config show [--resolved]` to inspect workspace configuration and effective rule severities in JSON or human format.
- Add `cargo fallow config baselines prune [--dry-run | --yes]` to preview and atomically prune stale baseline entries after full workspace analysis.
- Add structured `remediation` objects (`command` and `mutating`) to actionable checks and warnings in `cargo fallow doctor`.
- Add snapshot digests and file hashes to `cargo fallow similar-code` reports and add fail-closed `cargo fallow similar-code inspect --candidates <FILE> [--id <ID>]`.
