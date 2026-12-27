### Fixed

- `cargo fallow api` no longer skips a library when a macro in an unrelated
  library declares a module file that does not parse.

### Performance

- `cargo fallow api` now parses only the selected libraries and the
  libraries that they depend on.
