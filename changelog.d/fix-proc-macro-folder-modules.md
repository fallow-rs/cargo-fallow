### Fixed

- `cargo fallow dead-code` now counts the uses in the files that a proc macro of the workspace declares from a folder listing, for example `declare_group_from_fs!` in Biome. Before, a dependency or an item that only these files use could be reported.
