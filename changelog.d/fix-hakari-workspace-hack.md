### Fixed

- `cargo fallow dead-code` no longer reports the entries of the workspace-hack package of `cargo hakari`, or the entries of the other members that name this package. They exist only to give each build the same features.
