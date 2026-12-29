# Watch a workspace

`cargo fallow watch` runs the combined analysis, waits for a change, and runs
it again. Press Ctrl+C to stop.

```bash
cargo fallow watch
cargo fallow watch --only-analyses dead-code,health
cargo fallow watch --no-clear --format compact
```

Each run gives the same report as bare `cargo fallow`. A run after a change
parses only the changed files again. It resolves the workspace and runs the
checks again for the whole workspace, so a finding in another file also shows.

| Flag | Effect |
| --- | --- |
| `--only-analyses`, `--skip-analyses`, `--preview` | Select the analyses, the same as for [bare `cargo fallow`](check.md) |
| `--no-clear` | Keep the earlier output on the terminal |
| `--poll-interval <MS>` | The least time between two reads of the files. The default is 500 |

The global flags also work, for example `--format`, `--package`, `--baseline`
and `--offline`. `watch` cannot save a baseline, and it does not accept the
output flags `-o`, `--json-file`, `--sarif-file`, `--pretty` and `--lean`.

- For human output on a terminal, the command clears the screen before each
  new run. Other output never gets this escape sequence.
- With `--format json`, stdout gets one report for each run.
- Progress and the line `Changed: <path>` go to stderr. `--quiet` hides them.
- An error in the first run stops the command with exit code 2. After that,
  the command reports an error and waits for the next change in the files that
  it last watched.

## Files that start a run

The command reads the list of files and their contents at a fixed interval.
It does not use file system events. A save without a new content starts no run.

- In a git repository, each file counts that git does not ignore. This
  includes files that are not Rust code, because a manifest, a script or a
  baseline can also change the findings.
- Without git, or when the repository ignores the workspace folder itself, the
  rules of `.gitignore` do not apply. The command then reads each folder except
  the target folder, `node_modules` and hidden folders. It reads `.cargo`.
- The root `Cargo.toml`, `Cargo.lock` and the file of `--baseline` always count.
- A `Cargo.toml` in a folder above the workspace root counts, because it can
  make the workspace a part of another one. Other files outside the root do not
  count.
- A link inside the workspace counts with the text of its target, also when the
  target is outside. A link to a folder does not count, and neither do the files
  in it.
- On Linux and macOS, a file that gets the output of the command does not
  count. On Windows, redirect the output to a file that git ignores.
- On Windows, a change that keeps the length and the modification time of a
  file starts no run.
- With `--changed-since`, a commit without a file change starts no run.

To leave out more files, add patterns to the root `Cargo.toml`:

```toml
[workspace.metadata.fallow.watch]
ignore = ["generated/**", "**/*.snap"]
```

A pattern is relative to the workspace root. `*` matches characters in one
name, `?` matches one character, and `**` matches any number of folders. A
pattern that matches a folder covers each file in it. The patterns apply only
to the start of a run. The analysis still reads these files.
[`cargo fallow lsp`](editors.md) uses the same list.
