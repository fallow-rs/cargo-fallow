### Fixed

- `cargo fallow dead-code` no longer calls a module `test_only` when a production `use` goes through it. `#[cfg(test)]` on that module broke the `use`.
- The visibility rules now find the paths in an attribute string when `where` has a space before it or a tab after it, and `dyn` types in edition 2015.
