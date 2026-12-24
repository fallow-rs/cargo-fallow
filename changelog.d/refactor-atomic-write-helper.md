### Changed

- `--save-baseline`, `--save-snapshot <PATH>`, `cargo fallow init` and
  `cargo fallow hooks install` write a regular file through a temporary file
  and a rename. A stop during the write leaves the old file. The folder must
  permit a temporary file and a rename. On Unix, a read-only file is replaced
  when its folder permits the rename.
- The report of a blocked commit gets the mode of a plain create. Before, it
  got the mode `0600`.

### Fixed

- `cargo fallow agent install` and `cargo fallow hooks install` keep the file
  mode of `AGENTS.md`, `.claude/settings.json` and `.codex/hooks.json`.
  Before, each of these files got the mode `0600`.
- `cargo fallow agent install` writes a new `SKILL.md` without the executable
  bit.
