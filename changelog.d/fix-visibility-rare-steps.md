### Fixed

- `cargo fallow dead-code` no longer gives a visibility step that breaks the build in three rare cases. An enum stays `pub` when a `pub use` re-exports one of its variants. When only tests use an item that the header of an `impl` names, for example `S` in `impl P<S> for R`, a `pub` item gets the smaller keyword as its step, with `#[cfg(test)]` as a second choice. A `pub(crate)` or `pub(super)` item gets no finding. An item in a file that a library and an example share gets that step too when the example needs the item.
