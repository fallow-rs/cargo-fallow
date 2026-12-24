### Fixed

- `cargo fallow deps` and `cargo fallow visibility` now read a module file that
  a macro of the workspace declares, as in
  `macro_rules! modules { () => { mod imp; } }`. The name can also come from the
  call, as in `mod $name;`. The commands no longer report a dependency or an
  item that only such a file uses.
- The commands also read a module file that a function declares, as in
  `fn f() { #[path = "imp.rs"] mod imp; }`.
