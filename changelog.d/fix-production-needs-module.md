### Fixed

- `cargo fallow dead-code` no longer tells you to put `#[cfg(test)]` on a module, an enum or a trait when it sees only tests that use it. Other code can need one of its items, and the attribute then broke the build. The step is now the smaller keyword, and `#[cfg(test)]` is a second choice with its condition. An item that an example, a documentation test or a test of another crate needs no longer gets the `#[cfg(test)]` step either. An enum keeps its keyword when a `pub(crate) use` gives its variants to other modules.
