### Fixed

- Edition 2015 `use` paths starting with `::` or with a name from a root glob import now resolve from the crate root (#498, #510).
- Glob lookups that reach the depth limit now record the truncation so visibility checks do not emit a breaking `pub(crate)` step (#510).
- Inline and file modules declared inside a function now keep their own module scope, imports, and items (#505, #508). `super` paths, public re-exports, and shared files now resolve accurately.
- Inline modules in `#[cfg(test)]` mock files no longer mark matching production inline modules as test code (#507). Imports in test files now keep their test-only flag for dependency and visibility checks.
