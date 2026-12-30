### Fixed

- `cargo fallow dead-code` no longer gives a visibility step that breaks the build in three rare cases. An enum stays `pub` when a `pub use` re-exports one of its variants. An item that only tests use gets no finding when the header of an `impl` names it, for example `S` in `impl P<S> for R`. An item in a file that a library and an example share gets the smaller keyword as its step when the example needs the item, with `#[cfg(test)]` as a second choice.
