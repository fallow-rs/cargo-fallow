### Fixed

- `cargo fallow check --preview` no longer reports `test-no-assertions` or `test-no-production-reach` for a test that can use code which the module graph does not have. Examples are generated code, an `include!` file and a file that does not parse. The new member `summary.held` of the `test-integrity` section counts these findings.
