### Performance

- `cargo fallow boundaries` builds one module-graph resolver for item, re-export and `cfg` rules, indexes enum glob variants once, and resolves credits only for anchored imports and paths.
