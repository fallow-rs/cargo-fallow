### Performance

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. The graph takes the cached facts of most
  source files and does not copy them.
