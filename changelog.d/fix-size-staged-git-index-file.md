### Fixed

- `cargo fallow size --staged` and `cargo fallow check --staged` now read the index of the commit in a pre-commit hook. Before, the growth gate missed the changes of `git commit -a` and `git commit <path>`.
