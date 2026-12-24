### Fixed

- `cargo fallow visibility` no longer reports a field that only a struct base
  needs, as in `vec![Config { size: 1, ..Default::default() }]`. This also holds
  for a documentation example and for the output of a proc-macro. Before,
  `cargo fallow fix` stopped with an error or broke the documentation test.
