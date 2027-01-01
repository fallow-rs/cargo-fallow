# Doctor

`cargo fallow doctor` validates `[workspace.metadata.fallow]` and checks the
configured baseline file. It also inspects installed hooks and coding-agent
files, and scans CI workflows, scripts, Makefiles, justfiles, `hk.pkl`, and
git hooks for sequential `cargo fallow` invocations.

```bash
cargo fallow doctor
cargo fallow doctor --format json --quiet
cargo fallow doctor --fail-on-warnings
```

| Flag | Meaning |
| --- | --- |
| `--fail-on-warnings` | Exit 1 when `doctor` reports at least one warning. |
| `--format <FORMAT>` | `human` or `json`. |
| `--manifest-path <PATH>` | Path to the workspace `Cargo.toml`. |

## Structured remediation

In JSON output (`--format json`), actionable entries in `checks` and `warnings`
include an optional `remediation` object:

- `command`: the suggested `cargo fallow` command to inspect or resolve the issue.
- `mutating`: `false` for read-only or preview commands, and `true` for commands that write files on disk.
