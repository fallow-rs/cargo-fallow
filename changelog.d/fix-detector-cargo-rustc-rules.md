### Fixed

- `cargo fallow deps` no longer reports a `[workspace.dependencies]` entry as
  unused when the member entry has `workspace = true` after a multi-line
  value, or has the key in quotes. A path with that text in it no longer
  counts as inheritance.
- `cargo fallow deps` now reads the code blocks of a file that
  `#![doc = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))]`
  includes. Before, it reported the dev-dependencies that only those blocks
  use.
- `deps` and `visibility` now read the module files that a macro call
  declares, for example `cfg_if! { if #[cfg(unix)] { mod unix; } }`. Before,
  they reported the dependencies and the items that only those files use.
  They do not check the items of those files. They also read the modules that
  an `include!` file declares.
- `cargo fallow visibility` no longer reports a function that a glob import
  supplies when a module, or a type with no constructor, in the same scope has
  the same name.
- `cargo fallow visibility` no longer reports a trait when only a glob import
  brings it into scope for a method call.
- `cargo fallow visibility` now reads each attribute inside `cfg_attr(..)`,
  for example `#[cfg_attr(not(test), unsafe(no_mangle))]`. Before, it reported
  such an item as `dead-public`.
