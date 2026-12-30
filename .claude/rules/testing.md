---
paths:
  - "tests/**"
  - "**/*_test.rs"
  - "**/tests.rs"
  - "scripts/*.test.mjs"
  - ".github/scripts/*.test.mjs"
---

# Testing conventions

- Follow the test keep bar in `CONTRIBUTING.md#test-evidence`. Proof of a fix
  is not automatically a permanent CI test. Commit a new test only when it
  clears the keep bar.
- Place unit tests next to the module in `src/`, CLI contract tests under
  `tests/`, and script tests at `scripts/<name>.test.mjs`.
- Test behavior through the narrowest stable public API or CLI surface that
  proves the contract.
- Keep integration tests fast: pass `--offline` where `cargo metadata` or
  `cargo tree` runs against local fixtures, and never introduce multi-second
  sleeps where a short timeout works.
- Normalize volatile values and platform-specific path separators in
  assertions and snapshots.
