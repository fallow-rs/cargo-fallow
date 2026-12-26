### Fixed

- `cargo fallow` now restores a changed `Cargo.lock` by rename when possible.
  After a rename, other hard links still refer to the file that Cargo wrote.
- `cargo fallow tests map --out` now writes through a symbolic link and
  keeps the permissions of an existing file.
