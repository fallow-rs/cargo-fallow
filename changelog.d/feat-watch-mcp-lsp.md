### Added

- `cargo fallow watch` runs the combined analysis again after each change. It
  skips the files that git ignores and the `ignore` patterns of
  `[workspace.metadata.fallow.watch]`. Use `--no-clear` to keep the earlier
  output.
- `cargo fallow lsp` shows the findings as diagnostics in an editor and offers
  quick fixes. The editor guide has the setup for VS Code, Neovim, Zed and
  JetBrains IDEs.
- `cargo fallow mcp` serves `analyze`, `inspect`, `guard`, `trace` and
  `explain` as tools of the Model Context Protocol.

### Fixed

- An analysis no longer undoes a `cargo update` that runs at the same moment,
  when Cargo can resolve with `--locked`. A resolve without `--locked` can still
  undo the update.
