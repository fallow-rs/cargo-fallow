### Fixed

- `cargo fallow deps` and `fix` keep workspace dependencies that a member uses through a dotted key in a target table.
- `cargo fallow check --hotspots` rejects invalid calendar dates in `--since`.
- The CLI separates the first two colons when a multiline message starts with a GitHub Actions command.
- The GitHub Action removes the temporary download folder after a release install, even if the install fails.
- The GitLab template reuses a cached binary only when its version matches the full version that you specify.
