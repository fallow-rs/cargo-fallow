### Performance

- `cargo fallow tests select` checks the `HEAD` test map first, resolves
  ancestor maps in one `git rev-list` pass, batches base blob reads through
  `git cat-file --batch` after workspace and map filtering, and short-circuits
  `--print-filter` when a workspace-wide trigger file changes.
- `cargo fallow tests map` keeps at most 16 cached test maps per workspace and
  removes older map files.
