### Fixed

- `cargo fallow dead-code` no longer calls a module or an enum `test_only` when production code outside it imports one of its items and names the item in a path. `#[cfg(test)]` on it removed that item too.
- The visibility rules now find the paths in an attribute string when `where` has a space before it or a tab after it, and `dyn` types in edition 2015.
