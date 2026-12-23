### Fixed

- `cargo fallow tests select` selects the package when an edit in a function
  and a new function below it are in one git hunk. Before, it did not select a
  new test in such a hunk.
- `cargo fallow tests select` selects the dependent packages for a change in a
  proc-macro crate, in a build dependency, or in a workspace package that one of
  these uses.
- `cargo fallow tests select` writes a correct filter for a test name with `<`
  or `>`. Before, the filter did not match the test.
