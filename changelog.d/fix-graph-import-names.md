### Fixed

- `cargo fallow visibility` and `cargo fallow boundaries` now follow the alias of
  an `extern crate` item, as in `extern crate self as name;`, in each module of
  the crate.
- For `cargo fallow visibility`, a `use` in a function no longer hides a glob
  import, a crate or an item of the module around it.
- A tuple struct that macro tokens name, as in `vec![Id(1)]`, no longer gives a
  finding for its fields. `cargo fallow visibility` puts them in `undecided`.
- `cargo fallow boundaries` no longer reports an import through a module that a
  macro makes.
- An import that `cargo fallow visibility` cannot follow, such as
  `use sys::Socket as SysSocket;` through a re-export in `cfg_if!`, now counts
  as a use of `Socket`.
