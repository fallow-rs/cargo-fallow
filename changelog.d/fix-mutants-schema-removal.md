### Fixed

- `cargo fallow mutation` reports `never_compiled` without any removals when
  the crate defines its own `__fallow_schema` module.
- `cargo fallow mutation` keeps a valid mutant when another switch in the
  same function causes a compiler error in its code.
  The `schema.round_log` field lists the extra builds as `bisection`.
