### Fixed

- `cargo fallow size --base` and `cargo fallow check --base` now report the growth of each file that `HEAD` changed since the fork point of the `--changed-since` ref. Before, the growth gate passed when the working file was equal to the ref.
- `cargo fallow size --staged` and `cargo fallow check --staged` now read the `fallow-ignore-file size` comment from the index, not from the working file. Before, the growth gate gave an incorrect result when the two versions had different comments.
