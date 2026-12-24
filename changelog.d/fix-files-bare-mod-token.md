### Fixed

- `cargo fallow files` no longer skips packages for a bare `mod` token, a
  `mod $name:ident` matcher, or a `mod #name { ... }` block with no module
  file in macro tokens.
