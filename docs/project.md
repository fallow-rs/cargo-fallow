# Project inspection

`cargo fallow project` prints read-only metadata about a workspace. Every
subcommand exits `0` on success and exits `2` on invalid input or an invalid
manifest.

```bash
cargo fallow project info
cargo fallow project info --format json --quiet
cargo fallow project boundaries --format json --quiet
cargo fallow project suppressions --format json --quiet
cargo fallow project suppressions --missing-reason --format json --quiet
```

## Subcommands

### `project info`

Lists the workspace root manifest, each member package (name, version, edition,
publish status, targets, and direct workspace dependencies), configured
`[workspace.metadata.fallow]` sections, and the configured `baseline` path.
The JSON document has `kind` `project-info`.

### `project boundaries`

Lists every rule configured under `[workspace.metadata.fallow.boundaries]`:
package groups, crate rules, module rules, source rules, item rules, glob
re-export rules, and `cfg` build rules. The JSON document has `kind`
`project-boundaries`.

### `project suppressions`

Lists every active `fallow-ignore-next-line` and `fallow-ignore-file` comment
across workspace Rust files and manifests. Each entry records `path`, `line`,
`scope` (`line` or `file`), `kinds`, `reason`, `reason_present`, and
`security_without_reason`.

Pass `--missing-reason` to list only suppression comments without a
`-- <reason>` explanation. The JSON document has `kind` `project-suppressions`.
