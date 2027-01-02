# Configuration, baselines, and audit cache

`cargo fallow config` inspects effective workspace configuration, prunes stale
baseline entries, and manages the `audit` base-commit cache.

```bash
cargo fallow config show
cargo fallow config show --resolved --format json --quiet
cargo fallow config baselines prune --dry-run --format json --quiet
cargo fallow config baselines prune --yes --format json --quiet
cargo fallow config baselines prune --baseline fallow-baseline.json --dry-run
cargo fallow config cache status --format json --quiet
cargo fallow config cache prune --dry-run --format json --quiet
cargo fallow config cache prune --yes --max-entries 8 --max-age-days 14 --format json --quiet
cargo fallow config cache clear --dry-run --format json --quiet
cargo fallow config cache clear --yes --format json --quiet
```

## `config show`

`cargo fallow config show` reads `[workspace.metadata.fallow]` from the root
`Cargo.toml` and validates all configured sections. It exits 0 even when the
workspace has no `[workspace.metadata.fallow]` table.

| Flag | Meaning |
| --- | --- |
| `--resolved` | Include the effective severity (`error`, `warn`, or `off`) of every rule and resolved defaults for each section. |
| `--format <FORMAT>` | `human` or `json`. |
| `--manifest-path <PATH>` | Path to the workspace `Cargo.toml`. |
| `--offline`, `--locked`, `--frozen` | Flags forwarded to `cargo metadata`. |

## `config baselines prune`

`cargo fallow config baselines prune` runs a full workspace static analysis using
the configured workspace defaults. It finds baseline entries that no longer
match an active finding and fails closed if any workspace file fails to parse or
any check skips a package.

It refuses narrowing flags (`--changed-since`, `--base`, `--package`,
`--no-baseline`, `--save-baseline`, `--production`, `--no-production`) with
exit code 2 because a narrowed run would remove valid baseline entries. It also
refuses symbolic links and paths outside the workspace root.

Without `--yes` (or with `--dry-run`), the command writes nothing to disk and
prints the entries that would be removed. With `--yes`, it writes the pruned
baseline atomically.

| Flag | Meaning |
| --- | --- |
| `--baseline <PATH>` | Baseline file to prune. Defaults to `[workspace.metadata.fallow].baseline`. |
| `--dry-run` | Preview stale entries without modifying the baseline file. |
| `--yes` | Write the pruned baseline file atomically. Conflicts with `--dry-run`. |
| `--format <FORMAT>` | `human` or `json`. |
| `--manifest-path <PATH>` | Path to the workspace `Cargo.toml`. |
| `--offline`, `--locked`, `--frozen` | Flags forwarded to `cargo metadata`. |

## `config cache`

`cargo fallow config cache` inspects and manages the `audit` base-commit cache
under `<target_dir>/fallow/audit/`. It refuses narrowing flags
(`--changed-since`, `--base`, `--package`, `--baseline`, `--save-baseline`,
`--no-baseline`, `--production`, `--no-production`) with exit code 2. It checks
`fallow/`, `audit/`, and cache entries inside Cargo's target directory (not
`target/` itself) and refuses symbolic links.

### `config cache status`

`cargo fallow config cache status` is read-only and exits 0. It reports the
cache directory, entry count, total bytes, entry limit (16), oldest and newest
modification times, and per-entry status (`valid`, `stale`, `corrupt`,
`oversized`, or `symlink`). Entries from another tool or cache version and
non-hex leftover files are classified as `stale`.

### `config cache prune`

`cargo fallow config cache prune` removes corrupt, oversized, and stale entries
(including entries from other versions and non-hex leftover files), entries
older than `--max-age-days`, and least-recently-modified valid entries above
`--max-entries` (default 16). Without `--yes` (or with `--dry-run`), it writes
nothing to disk and reports planned removals. Pass `--yes` to delete the
selected files. It fails with exit code 2 if `fallow/`, `audit/`, or any entry
inside the cache directory is a symbolic link.

| Flag | Meaning |
| --- | --- |
| `--dry-run` | Preview cache entries that would be removed without deleting files. |
| `--yes` | Delete selected cache entries from disk. Conflicts with `--dry-run`. |
| `--max-entries <N>` | Maximum number of valid cache entries to keep (default 16). |
| `--max-age-days <DAYS>` | Remove valid entries older than this many days. |
| `--format <FORMAT>` | `human` or `json`. |
| `--manifest-path <PATH>` | Path to the workspace `Cargo.toml`. |
| `--offline`, `--locked`, `--frozen` | Flags forwarded to `cargo metadata`. |

### `config cache clear`

`cargo fallow config cache clear` removes all cache files in
`<target_dir>/fallow/audit/` while leaving `.gitignore` and parent directories
intact. Without `--yes` (or with `--dry-run`), it deletes nothing. Pass `--yes`
to delete all cache files. It fails with exit code 2 if the cache directory or
any entry is a symbolic link.

| Flag | Meaning |
| --- | --- |
| `--dry-run` | Preview cache entries that would be removed without deleting files. |
| `--yes` | Delete all cache files from disk. Conflicts with `--dry-run`. |
| `--format <FORMAT>` | `human` or `json`. |
| `--manifest-path <PATH>` | Path to the workspace `Cargo.toml`. |
| `--offline`, `--locked`, `--frozen` | Flags forwarded to `cargo metadata`. |
