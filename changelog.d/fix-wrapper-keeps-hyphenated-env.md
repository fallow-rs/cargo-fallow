### Fixed

- `cargo fallow mutants` now keeps each Cargo variable with a hyphen in its
  name, for example `CARGO_BIN_EXE_demo-cli`. The `cargo-fallow` binary is now
  the compiler wrapper, so a build no longer goes through `/bin/sh`. Before,
  the clean build failed on a host where `/bin/sh` is Dash.
- On Windows, `cargo fallow mutants` now uses the same compiler wrapper as on
  Unix. The coverage flags reach only the selected package. The `rustflags` of
  the project and the flags of the tool no longer replace each other.
