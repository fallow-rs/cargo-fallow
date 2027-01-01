# Fix

`cargo fallow fix` applies the actions with `auto_fixable: true` from the
`deps` and `visibility` checks.

```bash
cargo fallow fix --dry-run                      # show the edits, write nothing
cargo fallow fix --dry-run --format json        # the edits and sealed plan as JSON
cargo fallow fix --plan plan.json               # apply a verified preview plan
cargo fallow fix --yes                          # apply the edits
cargo fallow fix --dry-run -p my-crate          # only the edits in one member
cargo fallow fix --yes --only-rules visibility  # only the visibility edits
```

- `--package <NAME>` (`-p`) keeps only the edits in the files of the named
  workspace members. The flag can repeat. The analysis still reads the whole
  workspace. A name that is not a member exits 2. An edit of the root
  `Cargo.toml` of a virtual workspace, for example an unused
  `[workspace.dependencies]` entry, belongs to no member, so `--package` leaves
  it out.
- `--only-rules <RULE>` applies only the edits of the named checks or rules.
  `--skip-rules <RULE>` applies no edits of the named checks or rules. The
  check groups are `deps` and `visibility`. Each flag takes a list with commas
  and can repeat. You cannot give both flags, and skipping both groups exits 2.
  The command does not run a check that the flags leave out, or read its table.
  The findings of that check do not count in `skipped`, and without `deps` the
  report has no `skipped_packages`. With `--only-rules deps`, no visibility
  edit exists, so the command runs `cargo check` only for a guarded dependency
  edit.
- A rule at `off` in `[workspace.metadata.fallow.rules]` gets no edit. A
  suppression comment keeps its finding out of the edits. A baseline does not
  hide an edit, because `fix` changes the old findings too.

- The command removes each `unused-dependency`, `unused-dev-dependency`,
  `unused-build-dependency` and `unused-workspace-dependency` entry. This
  includes entries in `[target.<platform>.*]` and `[dependencies.<key>]`
  tables, and dotted keys such as `dependencies.beta` under `[target.<platform>]`.
- It moves each `misplaced-dependency` entry to the `[dev-dependencies]` table
  of the same platform. When that `[dev-dependencies]` table already has the
  entry, the command only removes the misplaced entry.
- When no dependency table of the package has the key after the edit, the
  command also removes `dep:<key>`, `<key>/<feature>` and `<key>?/<feature>`
  from each feature.
- For each `visibility` finding (fast mode) with an `auto_fixable` action,
  the command changes the visibility keyword at the `range` of its action. `pub` becomes
  `pub(crate)`, and the command removes a restricted keyword. The edit counts
  characters, not bytes, so a wide character before the keyword on the same
  line does not put the edit at the wrong place.
- The command does not change a `pub use` with a `{...}` group, because the
  keyword applies to each name of the group. Such a finding has
  `auto_fixable: false` and counts in `skipped`. To fix an
  `unnecessary-public` finding with `test_only: false` by hand, move the name
  to its own `pub(crate) use`.
- When a `pub use` has a finding, the analysis does not report the target of
  that `pub use` in the same run. Each change is then valid together with the
  other changes. The next run reports the target.
- A dependency edit is guarded when a target that the table of the entry
  serves uses a macro of a crate outside the workspace, and that crate and
  the entry do not depend on each other. An entry in a
  `[target.<platform>.*]` table is never guarded: `cargo check` builds for
  the host only, so such an entry stays for a person. The code of the macro can still name
  the entry, so the command checks the build (see
  [External macros](dependencies.md#external-macros)). A guarded edit has
  `guarded: true` in the report.
- With a visibility edit or a guarded dependency edit, the command runs
  `cargo check --workspace --all-targets --all-features` before the edits. When that build fails, the
  command runs it again without `--all-features`. When neither build passes,
  the command changes nothing and exits 2. Make the build pass, or use
  `--dry-run` and make the edits by hand. After the edits, the command runs
  the same check again.
- When the plan has no visibility edit and the build before the edits fails,
  the command does not exit 2. It leaves out each guarded edit with the
  `skip_reason` `build_fails_before`, and gives a warning. The other
  dependency edits apply without a check, the same as in a plan without a
  guarded edit.
- When the build before the edits passes only without `--all-features`, the
  check does not compile the code under a feature. That code can call the
  macro, so the command leaves out each guarded edit with the `skip_reason`
  `all_features_fail_before`.
- When `cargo metadata` fails after the edits, the command leaves out each
  guarded edit with the `skip_reason` `load_error` and the error in
  `diagnostic`, and tries again.
- Before each new round, the command also writes back the old
  `Cargo.lock`. A kept entry then keeps its locked version.
- The command also checks each consumer workspace of the visibility table,
  for example `fuzz/` (see [Consumer workspaces](visibility.md#consumer-workspaces)).
  The consumer check has no `--locked`, because a consumer often has no
  committed lock file. A consumer that does not build before the edits gets
  a warning and no check. A failed run writes back the `Cargo.lock` of each
  consumer too.
- The command compares the compiler warnings before and after the edits. An
  edit that adds a warning breaks a workspace that builds with `-D warnings`,
  so a new warning fails the check, the same as an error. A new `dead_code`
  warning counts too. The check runs `cargo check`, so a new clippy lint does
  not show.
- A `dead-public` finding and a finding with `test_only: true` get no edit.
  A smaller keyword on such an item makes the compiler report dead code. The
  finding counts in `skipped`, and its actions stay for a person.
- When the check after the edits fails, the command writes back the old bytes
  of each file and of `Cargo.lock`. Then it leaves out the edits that the
  compiler errors and the new warnings name, and tries again. A message names
  an edit by the item name in backticks, or by a span at the line of the
  edit. A message names a guarded dependency edit by the crate name in the
  code, for example ``unresolved import `my_dep` `` for the entry `my-dep`, and
  the file of the message must be in the package of the entry. A workspace
  entry that a left-out entry inherits stays too. When no message names an
  edit, the command leaves out each visibility edit in a file of a message,
  and each guarded edit of the package of such a file. When that leaves out
  nothing, the command leaves out each guarded edit. An edit without the
  guard never goes this way. The command does at most five rounds of edits
  and checks. When the messages leave out each edit, the command changes no file
  and exits 0.
- In the report, each left-out edit has `applied: false`, a `skip_reason`
  (`compiler_error`, `compiler_warning`, `load_error`, `build_fails_before`
  or `all_features_fail_before`) and the message in `diagnostic`. When the check fails and no message names a file of an edit,
  the command exits 2 with the compiler errors.
- When another process changes an edited file during the check, for example an
  editor that saves it, the command leaves that file as it is. After a failed
  check, it writes back the other files, names the changed file in `help` and
  exits 2. Undo the edits of the command in that file by hand. After a check
  that passes, the command does not format a changed file. When a file changes
  before its edit, the command stops with no edit in that file.
- `cargo check` builds for one platform. It does not build code under a `cfg`
  for another platform, and it does not build doc tests. An edit can break
  such code. After `fix`, run the tests on each platform, or use `--dry-run`
  and review the edits.
- When `rustfmt` formats a changed file to the same text before the edits,
  the command formats the file again after the edits. A shorter keyword can
  let a signature fit on one line, and `cargo fmt --check` then still passes.
  The command does not format a file that was not formatted before. Without
  `rustfmt`, the command skips this step. Set `RUSTFMT` to use another
  `rustfmt` binary.
- One run does not always reach a fixed point. After `pub` becomes
  `pub(crate)`, the next run can report that the item can be private. Run
  `fix` again until it has no edit.
- When the process stops during the check, the edits stay on disk. To undo
  them, use the version control of the workspace.
- `fix` does not change these findings, and they have `auto_fixable: false`.
  A person must fix them:
  - a warning: `unused-optional-dependency`, `feature-only-dependency`,
    `unused-feature` and `redundant-ignore`,
  - an entry that turns on features (`features = [...]`), because Cargo
    unifies the features of a package and another dependency can need them,
  - a misplaced entry that a feature of the package names,
  - an unused entry with an exact version (`=`) or an upper bound (`<`,
    `<=`, `~`) on a crate that another package in the resolve also uses.
    Cargo picks one version for each compatible range, so the entry can pin
    the version for the other package. When another entry that `fix` keeps
    has the same requirement, the pin stays and `fix` removes the entry. An
    upper bound on the first version of the next compatible range, for
    example `<0.2` for a `0.1` crate, does not pin,
  - an unused `[dependencies]` entry when the library or a binary uses an
    attribute macro or calls a macro in the place of an item, from a crate
    outside the workspace that depends on the entry or that the entry
    depends on. For an entry in a `[target.<platform>.*]` table, any such
    macro keeps the entry, by a path such as `#[krate::name]` or
    `krate::name!(..);`, or by one name that an import brings into scope,
    such as `#[name]` after `use krate::prelude::*;`. The same applies to a
    `[dev-dependencies]` entry and test code, a bench or an example. The
    command cannot read the code that such a macro writes, and that code can
    name the entry. See
    [External macros](dependencies.md#external-macros).

  A workspace entry that one of these member entries inherits has no finding.
- The command keeps the comments and the format of each `Cargo.toml`. When the
  command removes or moves an entry, the comment above the entry is removed
  or moved with it.
- After a dependency edit, the command loads the workspace again with
  `cargo metadata`. If the load fails and no guarded edit remains, the
  command restores the original bytes of each file. It then exits 2 with
  the code `CARGO_FALLOW_FIX_FAILED`.
- `--plan <PATH>` applies a sealed fix plan from `cargo fallow fix --dry-run --format json`.
  It accepts either the full `--dry-run` JSON report or a bare `plan` object.
  The command verifies the plan digest, rejects paths outside the workspace root, and checks every target file hash before writing.
  If a target file changed since preview, the command exits 2 and writes nothing.
  Passing `--plan <PATH>` confirms the edits without `--yes`.
  The command rejects `--plan` together with `--dry-run`, `--only-rules`,
  `--skip-rules` or `--package`.
- When stdin is not a terminal, the command needs `--yes`. Without `--yes`,
  the command changes nothing and exits 2. A run with `--dry-run` or `--plan`
  does not need `--yes`. In a terminal, the command applies the edits also
  without `--yes`, the same as the JavaScript CLI.
- The command writes each file to a new file, and then renames the new file
  to the old name. When the process stops, the disk has the old file or the
  new file, and never a partly written file.
- The command does not write `Cargo.lock` itself. The `cargo metadata` and
  `cargo check` calls after the edits can update it. When the command fails,
  it writes back the old `Cargo.lock`.

The JSON report has `dry_run`, `fixes`, `total_fixed` and `skipped` (the
findings that `fix` does not change). A `--dry-run` report also includes
`plan_digest` and `plan` (with `schema_version`, `digest`, `files` and `edits`)
for replay with `--plan <PATH>`. A dependency entry of `fixes` has
`type` (`remove-dependency` or `move-to-dev-dependencies`), `rule`,
`package`, `manifest_path`, `section`, `platform`, `dependency`, `line`,
`applied`, and for a guarded edit `guarded`, `skip_reason` and `diagnostic`. A `change-visibility` entry has `type`, `rule` (the finding kind),
`package`, `item`, `path`, `line`, `column`, `from`, `to`, `item_kind` and
`applied`. A left-out entry also has `skip_reason` and `diagnostic`. A
dependency entry has no `package`, `platform` or `line` when the value does not
exist. `skipped_packages` names the packages that `deps` did not check.
