# Adopt cargo-fallow on an existing workspace

If your workspace already has findings, use these flags and comments to turn
on the gates before you fix the old findings.

## Changed files

`--changed-since <REF>` limits the report to the files that a branch changed.
These commands have the flag: `check`, `deps`, `files`, `visibility`,
`boundaries`, `size`, `complexity` and `dupes`. Use it for a pull request gate
that checks only the changed code.

```bash
cargo fallow check --changed-since origin/main --fail-on-issues
```

- cargo-fallow still analyzes the whole workspace. The scope changes only which findings go into the report.
- The base is the fork point of `REF` and `HEAD`. `mutants --in-diff` uses the
  same rule. Committed, staged, unstaged and untracked changes all count.
- The report has a finding only when the file of the finding changed.
- `size --staged` and `check --staged` report the growth of each staged file,
  even when its working file is equal to the base. With `--base`, `size` and
  `check` do the same for each file that `HEAD` changed since the fork point.
- A finding in a `Cargo.toml`, for example a `deps` finding, stays in the
  report when a file of its package changed. A file of the package is the
  manifest, or a file in the package folder that is not in a nested member.
- A clone group of `dupes` stays in the report when one of its copies is in a
  changed file.
- Only the findings in the report count for the gates. The
  `duplication-threshold` gate is a measure of the whole workspace, so a
  scoped run does not have this gate.
- The `parse-error` gate includes each target root file, also outside the
  scope. When a file does not parse, each check is incomplete.
- The JSON report has a `changed_since` field with `ref`, `base` (the fork
  point) and `changed_files`. The human output has a `Scope:` line. For a
  single command, this line is the first line. For `check`, it is under the
  header.
- In the `dupes` summary, the counts of groups and families include only the
  groups in the report. The line, token and file counts are still for the
  whole workspace.
- With `visibility --precise --fail-on-issues`, the run exits 2 when the worker
  fails or stops at a limit. This is also true when each candidate without a
  decision is outside the scope.
- A `check` run with the flag has no health score. Its `health` object has
  `scope: "changed"` and no penalties.
- The run exits 2 for an unknown ref, a ref that starts with `-`, a shallow
  clone without the fork point, or a run outside a git work tree. The command
  does not report the whole workspace in these cases.

## Packages

`--package <NAME>` (`-p`) limits the report to part of a workspace. You can
repeat the flag. The commands that have `--changed-since` also have this flag.

```bash
cargo fallow check -p my-core -p my-cli --fail-on-issues
```

- cargo-fallow still analyzes the whole workspace. The scope changes only which findings go into the report.
- A finding stays in the report when its file is in a named member. A file is
  in the member with the deepest folder that contains the file.
- A finding in a `Cargo.toml` is in the member of that manifest. A finding in
  the root `Cargo.toml` of a virtual workspace is in no member.
- A clone group of `dupes` stays in the report when one of its copies is in a
  named member. When the run also has `--changed-since`, one copy must be in a
  changed file of a named member.
- Only the findings in the report count for the gates, the same as for
  `--changed-since`. The JSON report has a `packages` field with the sorted
  names, and the human output has a `Scope:` line.
- A `check` run with the flag has no health score. `health.scope` is
  `package`, or `changed` when the run also has `--changed-since`.
- The run does not look for stale baseline entries. You cannot use
  `--save-baseline` with `--package`.
- When a name is not a workspace member, the run exits 2. The help text of the
  error lists the members.

## Rule severity

`[workspace.metadata.fallow.rules]` sets the level of each rule to `error`,
`warn` or `off`. `warning` is an alias of `warn`. A rule that is not in the
table has its default severity and gate.

A finding that counts for a gate has the default severity `error`: the
`error` rules of `deps`, and each rule of `files`, `visibility`,
`boundaries`, `size`, `complexity`, `dupes`, and the surviving mutants of
`mutants`. The finding counts for the gate of its own check, for example
`duplication-findings` of `dupes`. `error-severity-findings` is the gate of
`deps` only. The rules table cannot change `surviving-mutant`. A finding that
counts for no gate is a warning, for example `unused-optional-dependency` or
`stale-suppression`. `cargo fallow explain <rule>` shows the default of each
rule. A gate fails the run only with its flag, for example
`--fail-on-issues`. In SARIF, the level of a result follows the severity of
its finding: `error` gives `error`, and `warn` gives `warning`. A gate flag
does not change the level.

```toml
[workspace.metadata.fallow.rules]
unused-optional-dependency = "error"
dead-public = "warn"
code-duplication = "off"
```

- `off`: the rule gives no finding, so a baseline has no entry for it either.
- `error`: the finding has the `error` severity, and its SARIF result has the
  level `error`. The finding counts for the gate of its check, for example
  `error-severity-findings` of `deps`.
- `warn`: the finding has the `warn` severity, and its SARIF result has the
  level `warning`. The finding does not count for the gate of its check. The
  `duplication-threshold` gate of `dupes` measures the duplicated lines, not
  the findings, so `code-duplication = "warn"` does not change that gate.
- A rule name is one of the names of `cargo fallow explain`. `_` and `-` are
  equal, so `dead_public` and `dead-public` are one rule.
- For a boundary rule, you can use three names. The first name is the `rule`
  name of its table. The second is the kind (`crate-dependency`,
  `source-pattern`, `module-path`, `item-path`, `glob-reexport`, `cfg-path`
  or `allow-entry`), which
  sets each rule of that kind. The
  third is `boundaries`, which sets each boundary rule. When the table has
  more than one of these names, the first name in this order wins.
- `code-duplication = "off"` hides each clone group, but the
  `duplication-threshold` gate still judges the percentage. Use it to gate
  the percentage only, without a warning for each group. To remove the gate,
  remove `threshold` from `[workspace.metadata.fallow.dupes]`.
- `parse-error`, `surviving-mutant` and `stale-suppression` have a fixed
  level. For an unknown rule, a fixed rule or an unknown level, the run exits
  2 with `CARGO_FALLOW_INVALID_CONFIG`.

## Baselines

With a baseline, you can turn on the gates in a workspace that already has
findings. A run then fails only on new findings. The commands that have
`--changed-since` also have the baseline flags.

```bash
cargo fallow check --save-baseline fallow-baseline.json
cargo fallow check --baseline fallow-baseline.json --fail-on-issues
```

- `--save-baseline <PATH>` writes the `id`, the `check` and the `rule` of
  each finding to a JSON file. The run then exits 0. Commit the file. The file
  has no `parse-error` and no `stale-suppression` finding.
- `--baseline <PATH>` removes each finding whose id is in the file. A removed
  finding does not count for a gate. A clone group of `dupes` has one entry,
  which is the `fingerprint` of the group and the place of each copy. After
  an edit inside a saved clone, the group still matches its entry. See
  [Clone groups in a baseline](structure.md#clone-groups-in-a-baseline).
- The entries match by id or by fingerprint, not by line number. Thus an edit
  above a finding does not make its entry stale. One exception is an edited
  clone outside each function, which matches by its lines.
- The JSON report has a `baseline` field with `path`, `matched` and `stale`.
  `matched` is the number of entries that match a finding. `stale` lists the entries
  of the checks that ran that match no finding in the run. The human output
  has a `Baseline:` line.
- The `stale-baseline` gate fails when an entry is stale. To enforce this
  gate, use `--fail-on-stale-baseline`. To remove the stale entries, save the
  baseline again.
- With `--changed-since`, the command skips the stale entry check and reports
  `skipped`. Each `size` run also skips this check. These options have the
  same effect.
  - `dupes` with `--mode`, `--min-tokens`, `--min-lines`, `--production` or
    `--no-production`
  - `complexity` with a limit flag
  - `check` with `--base` or `--staged`
- A run judges a baseline entry only when it looks for the rule of that entry.
  These entries are not stale:
  - Entries of a check that did not run.
  - `visibility` entries of a kind outside `--kind` or
    `[workspace.metadata.fallow.visibility].kinds`.
  - `size` entries in a `check` run without `--base` or `--staged`.
  - `complexity-crap` entries in a run without `--coverage`.
- You cannot use `--save-baseline` with `--changed-since` or with
  `--baseline`.
- The run exits 2 when the file is missing, when it is not a baseline, or
  when it has another version.
- A `check` run with `--baseline` has no health score. Its `health` object has
  `scope: "baseline"` and no penalties.
- A run with `--save-baseline` does not enforce a gate. Each gate has
  `enforced: false`.

The baseline file has `schema_version` 1, the `kind` of the command that
saved it, `language: "rust"`, the key scheme in `identity` and the sorted
`findings`.

Use a regular UTF-8 file of at most 64 MiB for the baseline.

`baseline = "<PATH>"` in `[workspace.metadata.fallow]` sets the baseline for
each run without `--baseline`. The path is relative to the workspace root.
Each symbolic link in the path must resolve inside that root. The check exits
2 if the file is missing or a link leaves the workspace. `init --write`
also checks the path before it changes the manifest.
Use `--baseline <PATH>` for a file outside the workspace.

A run with `--save-baseline` does not read this key. `--fail-on-stale-baseline`
also works with the key. The path of the `--baseline` flag is relative to the
current folder.

## Init

`cargo fallow init` makes a starting configuration for a workspace.

```bash
cargo fallow init            # print the tables
cargo fallow init --write    # add them to Cargo.toml and write the baseline
cargo fallow init --ci github > .github/workflows/cargo-fallow.yml
```

`init` accepts `--locked`, `--offline` and `--frozen` for its `cargo metadata`
calls.

- The command runs the static checks and prints the tables of
  `[workspace.metadata.fallow]` that `--write` gives. The tables are those of
  the root `Cargo.toml` after the edit, in the order of the file: the keys
  that the file has, and the keys that the command adds. Each limit is set to
  the current maximum of the workspace: `max-cyclomatic` and
  `max-cognitive` of `complexity`, and `threshold` of `dupes`. A limit is
  never lower than its default.
  `threshold = 0.0` means that there is no threshold gate.
- `init` does not set `max-file-lines` of `size`. A large file fails only
  when it grows, so the default limit passes on the first run. A larger
  limit only turns off the growth rule.
- Because each limit is at the current maximum, a new function under the
  maximum passes. Lower the limits over time.
- With `--write`, the command saves the findings of a run with the new limits
  as a baseline, and the tables set `baseline = "fallow-baseline.json"`. As a
  result, the first `cargo fallow check --fail-on-issues` passes, and a new
  finding makes it fail. With the new limits, no baseline entry is stale.
- `--write` adds the tables to the root `Cargo.toml`, and keeps the comments
  and the format of the file. When the manifest already has a key, the
  command does not change its value. A second `--write` changes nothing.
- When the baseline file exists, the command does not change it and writes a
  warning. When the root manifest has no `[workspace]` table, the command adds
  one. When a table uses the inline form, for example `metadata = { ... }`,
  the command stops with exit code 2.
- A file that does not parse still counts for the `parse-error` gate after
  `--write`, because this gate includes each target root file.
- `--ci github` prints a GitHub Actions workflow that runs one single-pass
  `check` step with `auto-changed-since: 'true'`. Pull requests check only
  changed files, and pushes to `main` check the whole workspace. Before you use
  the workflow, pin each action to a commit.
- Run `cargo fallow doctor` to validate `[workspace.metadata.fallow]`, hook and
  agent files, and to catch CI jobs or scripts that run multiple `cargo fallow`
  analysis commands in sequence instead of one `cargo fallow check` pass.
- With `--format json`, the output has `kind`, `version`, `tables`,
  `baseline`, `baseline_findings` and `written`. `tables` is the TOML text of
  the tables after `--write`, also in a run without `--write`.
  `baseline_findings` is the number of entries in the baseline file that the
  run wrote, or `null` when the run wrote no baseline. A clone group of
  `dupes` has one entry for all its copies, so the number can be lower than
  the number of findings of `check`.

## Suppressions

To hide a finding that you accept, add a comment. All checks use the same
comments:

- `// fallow-ignore-next-line <kind>` hides the findings of the next code
  line. Attribute lines, doc comments and blank lines between the comment and
  the code do not count, so you can put the comment above `#[derive(...)]`.
- `// fallow-ignore-file <kind>` hides the findings of the file. Put it in the
  first ten lines of the file.
- In a `Cargo.toml`, start the comment with `#`, for example
  `# fallow-ignore-next-line unused-dependency` above an entry.
- A block comment also works, for example `/* fallow-ignore-next-line size */`.
- To give more than one kind, separate the kinds with commas or spaces. Text
  after ` -- ` is a reason, for example
  `// fallow-ignore-next-line visibility -- kept for a plugin`.
- A comment with no kind hides all findings of its line or file.

| Check | Kinds | Place of the comment |
| --- | --- | --- |
| `deps` | `deps` or a rule, for example `unused-dependency` | Above the entry in `Cargo.toml`, or a file comment in the manifest |
| `files` | `files` or `unused-file` | A file comment in the unused file |
| `visibility` | `visibility`, `dead-public`, `unnecessary-public` or `unnecessary-restricted-visibility` | Above the item |
| `boundaries` | `boundaries` or the `rule` name of the configuration | Above the line of the violation. For a `use` item, above its attributes |
| `size` | `size`, `grown-file` or `new-large-file` | A file comment in the file |
| `complexity` | `complexity` or `complexity-crap` | Above the function |
| `dupes` | `dupes` or `code-duplication` | Above the copy |

With `--staged`, the `size` comment must be in the staged version of the file.

A rule name can use `-` or `_`. Each command, and each section of `check`,
has a `suppressed` field with the number of hidden findings.

A comment is stale when its kind names a check that ran and the comment hides
no finding. For each stale comment, the check reports a `stale-suppression`
warning with a `remove-suppression` action. The JSON report lists the stale
comments in `stale_suppressions`. A `stale-suppression` warning does not count
for a gate.

A run does not report a comment as stale in these cases:

- The run has a flag that limits the findings. These are the same flags as
  for stale baseline entries.
- The comment names a rule that the run does not look for:
  - A `visibility` comment when `--kind` or
    `[workspace.metadata.fallow.visibility].kinds` leaves out a kind.
  - A comment for a kind that `--kind` or
    `[workspace.metadata.fallow.visibility].kinds` leaves out.
  - A `size` comment.
  - A `complexity-crap` comment in a run without `--coverage`.
- The comment is in a package that `deps` or `files` skipped, and the comment
  is for that check.
- The run has `--changed-since` or `--package`, and the comment is outside
  the files of the scope.

When a kind names no check and no rule, the run writes a warning to stderr.
