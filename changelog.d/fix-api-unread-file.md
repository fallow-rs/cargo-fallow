### Fixed

- `cargo fallow api` no longer reports the items of a file that it cannot read or parse as `removed` or `added`. The command now skips the item findings of a library when it cannot read a source file of that library, or of a workspace library that it uses. The new member `summary.skipped_packages` names each skipped library and gives the reason. The `crate-added`, `crate-removed` and `feature-removed` findings stay.
