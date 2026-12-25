### Fixed

- `cargo fallow hooks` now deletes the temporary base-commit export when it
  cannot write the cache in `.git/`. Previously, a cache write failure left
  the exported repository in the system temporary folder after each hook run.
