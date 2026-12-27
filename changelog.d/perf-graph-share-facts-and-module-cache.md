### Performance

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. The graph takes the cached facts of most
  source files and does not copy them.
- The assembly of the module graph looks up a module one time for a sequence of
  items, imports or references in the same module.
- `check` parses each file one time when it runs `test-integrity`,
  `visibility` and a boundary rule on the module graph in a workspace with
  consumers. Before, it parsed each file two times.
