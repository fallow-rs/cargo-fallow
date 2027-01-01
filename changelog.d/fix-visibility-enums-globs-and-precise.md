### Fixed

- `visibility` now keeps items `pub` when a macro call passes them to a macro that writes `pub use`.
- `visibility` now treats visible `use` items in glob-imported modules as live and needed outside tests.
- `visibility` now ignores standard prelude fallback matches in import paths so local enums with the same name keep their findings.
- `visibility --precise` now preserves non-test uses from macro tokens and shared-file copies when choosing `#[cfg(test)]`.
