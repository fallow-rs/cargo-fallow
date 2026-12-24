### Fixed

- `cargo fallow visibility` now reads a `use` in the tokens of a macro call as an
  import, as in `cfg_if! { if #[cfg(unix)] { pub(crate) use unix::*; } }`. It no
  longer reports an item that the code reaches only through such an import.
- `cargo fallow visibility` now resolves an external path in the body of an
  exported `macro_rules!` macro in each crate that can call the macro. It no
  longer reports an item that only such a path names.
- `cargo fallow boundaries` follows the same imports. An item rule or a glob
  re-export rule can thus report a use that it did not find before.
