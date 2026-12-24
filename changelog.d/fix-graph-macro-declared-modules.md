### Fixed

- `cargo fallow deps`, `cargo fallow visibility`, and `cargo fallow boundaries`
  now read a module file that a macro of the workspace declares, as in
  `macro_rules! modules { () => { mod imp; } }`. The name can also come from the
  call, as in `mod $name;`.
- The commands also read a module file that a function declares, as in
  `fn f() { #[path = "imp.rs"] mod imp; }`.
