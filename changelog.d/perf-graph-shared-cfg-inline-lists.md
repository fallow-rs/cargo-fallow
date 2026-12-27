### Performance

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. The references of one module share one list of
  `cfg` conditions and one list of inline modules.
