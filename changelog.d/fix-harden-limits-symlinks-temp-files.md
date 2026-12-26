### Security

- The CLI checks the type and size of baselines, snapshots, coverage files, test maps and saved mutation reports before it reads them.
- Checks and `init` refuse a configured baseline that links outside the workspace. Use `--baseline` to select an external file.
- The mutation cache and test maps use unique temporary files. The cache refuses a symbolic link at its lock file.
- The gate refuses linked folders below the workspace root for absolute report paths.

### Fixed

- `doctor` recognizes the snapshot path after `--trend-from` when it checks commands.
