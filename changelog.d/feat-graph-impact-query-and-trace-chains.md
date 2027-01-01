### Added

- `cargo fallow inspect --impact-closure <PATH>` computes direct and transitive reverse importers across the workspace module graph (`kind: "impact-closure"`).
- `cargo fallow inspect --query <JSON>` runs read-only graph queries (`graph.packages`, `graph.modules`, `graph.edges`, `graph.importers`, `graph.imports`, `graph.items`) and emits `kind: "graph-query"`.
- `cargo fallow trace --symbol <SYMBOL> --callers --callees --depth <N>` traces multi-hop callers, resolved callees, and unresolved calls (`kind: "trace-chain"`).
- `cargo fallow trace --error <PATH|->` resolves Rust panic backtraces and rustc diagnostics against workspace files, modules, enclosing functions, and direct importers (`kind: "trace-error"`).
