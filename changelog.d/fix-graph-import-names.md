### Fixed

- `cargo fallow visibility` now follows the alias of an `extern crate` item,
  as in `extern crate self as name;`, in each module of the crate.
