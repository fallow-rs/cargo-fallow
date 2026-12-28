### Fixed

- `cargo fallow size --staged` and `cargo fallow check --staged` now report the growth of each staged file when you add `--changed-since`. Before, the growth gate passed when the working file was equal to the ref.
