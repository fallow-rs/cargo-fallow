### Fixed

- `cargo fallow dead-code` no longer reports a `[workspace.dependencies]` entry as unused when a member entry inherits it and `cargo fallow fix` leaves that member entry for a person. Without the workspace entry, Cargo could not load the member.
