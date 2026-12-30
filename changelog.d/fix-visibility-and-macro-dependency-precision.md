### Fixed

- `cargo fallow dead-code` no longer reports a dependency as unused when an exported macro of the workspace names it and the caller uses the macro under a new name, for example through `pub use __make as make`.
- `cargo fallow dead-code` now treats a build script as production code. Before, an item that only a build script reached was `test_only`.
- `cargo fallow dead-code` no longer tells you to put `#[cfg(test)]` on an item that code outside `cfg(test)` names. The attribute broke the build of that code.
- The visibility rules now find the paths in the types, bounds and expressions of attribute strings, for example `#[schemars(with = "Vec<config::Listed>")]`.
- The visibility rules now count `write!` and `writeln!` as a use of an own `write_fmt` method.
