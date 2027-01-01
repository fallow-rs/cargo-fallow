# Configuration and baseline pruning

`cargo fallow config` inspects effective workspace configuration and removes
stale baseline entries safely.

```bash
cargo fallow config show
cargo fallow config show --resolved --format json --quiet
cargo fallow config baselines prune --dry-run --format json --quiet
cargo fallow config baselines prune --yes --format json --quiet
cargo fallow config baselines prune --baseline fallow-baseline.json --dry-run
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
