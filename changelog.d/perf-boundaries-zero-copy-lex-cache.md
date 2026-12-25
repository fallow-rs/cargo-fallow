### Changed

- `cargo fallow boundaries` source rules now skip `.git` and workspace or package root `target` directories when walking `paths`.

### Performance

- `cargo fallow boundaries` runs faster through zero-copy token matching, indexed line lookups, parallel target scans, and cached item resolution.
