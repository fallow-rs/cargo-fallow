### Fixed

- `cargo fallow visibility` now reads a `use` in the tokens of a macro call as an
  import, as in `cfg_if! { if #[cfg(unix)] { pub(crate) use unix::*; } }`. It no
  longer reports an item that the code reaches only through such an import.
- `cargo fallow visibility` no longer reports an item that only the body of an
  exported `macro_rules!` macro names, when the crate of the macro cannot see the
  item.
- `cargo fallow boundaries` follows the same imports. An item rule or a glob
  re-export rule can thus report a use that it did not find before.
