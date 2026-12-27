### Fixed

- `cargo fallow api` skips a library when it cannot access a module folder.
  It no longer reports the public items in that folder as removed.
  The module graph records an `unread-file` gap so other checks can hold affected findings.
- `cargo fallow files` skips a package when it cannot read a Rust file that `include!` names.
