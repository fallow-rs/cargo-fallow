### Fixed

- `cargo fallow dead-code` no longer reports a dependency as unused when an exported macro of the workspace names it and the caller uses the macro under a new name, for example through `pub use __make as make`.
- `cargo fallow dead-code` now treats a build script as production code. Before, an item that only a build script reached was `test_only`.
- `cargo fallow dead-code` now tells when code outside `cfg(test)` names an item that only tests reach. Before, the step was `#[cfg(test)]` on the item alone, which broke that code.
- The visibility rules now find the paths in the types, bounds and expressions of attribute strings, for example `#[schemars(with = "Vec<config::Listed>")]`.
- The visibility rules now count `write!` and `writeln!` as a use of an own `write_fmt` method.
- The error of a failed `cargo metadata` run is also right with `CARGO_TERM_COLOR=always`.
