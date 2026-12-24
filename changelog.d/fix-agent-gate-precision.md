### Fixed

- The agent gate no longer starts a check for an expansion after a common
  built-in git subcommand such as `diff`, `log`, `show` or `status`, for
  example `git diff "$BASE"` or `git log $x`. Before, the gate blocked such
  commands while the changed files had a finding. An expansion still starts
  the check in the subcommand position (`git $SUB`), after a value option
  (`git -C "$DIR" status`) or after another subcommand.
- The agent gate checks `git commit -m "$MSG"` as a commit. Before, it also
  compared with the upstream branch, as for a push.
- `cargo fallow hooks install --target git` prints a hook manager command
  that names the manifest when the workspace is in a subfolder of the
  repository. Before, that command checked nothing there.
