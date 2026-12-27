### Fixed

- `cargo fallow api` no longer reports an item moved to a literal `include!` file as removed.
- `cargo fallow api` holds removals for an unresolvable `include!` call only when that call is new or changed.
- `cargo fallow api` resolves re-exports through `use` aliases declared in literal `include!` files.
