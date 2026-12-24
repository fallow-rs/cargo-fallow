### Fixed

- `cargo fallow deps` gives the warning `feature-only-dependency` for a
  dev-dependency that only a feature value such as `key/feature` names. Before,
  `cargo fallow fix` removed the entry and the feature value.
- `cargo fallow deps` counts each crate as used that the code of
  `tonic-prost-build`, `tonic-build`, `prost-build`, `grpc-protobuf-build` or
  `pbjson-build` names. Before, `cargo fallow fix` removed `prost`, for example.
- `cargo fallow deps` keeps a `[dependencies]` entry that only a compile test
  names, in a package with `trybuild`, `macrotest`, `ui_test` or
  `compiletest_rs`. Before, `cargo fallow fix` removed the entry.
- `cargo fallow deps` treats a call of a macro with an `include!`, for example
  `tonic::include_proto!`, as an `include!` call. Before, `cargo fallow fix`
  removed a dependency that only the generated code uses.
- `cargo fallow deps` counts a crate as used when the output of a workspace
  proc-macro names it, in each package that uses the macro. Before,
  `cargo fallow fix` removed the entry.
- `cargo fallow deps` counts a crate as used when an exported `macro_rules!` macro
  of the workspace names it with no `$crate`, in each package that calls the
  macro. Before, `cargo fallow fix` removed the entry.
