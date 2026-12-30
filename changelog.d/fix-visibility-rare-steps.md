### Fixed

- `cargo fallow dead-code` no longer gives a visibility step that breaks the build in three rare cases. An enum stays `pub` when a `pub use` re-exports one of its variants. An item that the header of an `impl` names, for example `S` in `impl P<S> for R`, gets the smaller keyword as its step, with `#[cfg(test)]` as a second choice. An item in a file that a library and an example share gets that step too when the example needs the item.
