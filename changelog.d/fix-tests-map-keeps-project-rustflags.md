### Fixed

- `cargo fallow tests map` now keeps the compiler flags of the project.
  Before, the map build set `RUSTFLAGS`, so Cargo did not read a `rustflags`
  key of a Cargo config file. A project that needs such a key, for example
  for `--cfg tokio_unstable`, did not build its map. With
  `CARGO_ENCODED_RUSTFLAGS` in the environment, the map had no data. The
  `cargo-fallow` binary is now the compiler wrapper of the map build. A
  wrapper from `RUSTC_WRAPPER` or `build.rustc-wrapper` still runs.
