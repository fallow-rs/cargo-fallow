### Performance

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. Items, imports and references can share their
  lists of `cfg` conditions and inline modules.
