---
paths:
  - "src/mutation/**"
---

# Mutation engine safety

- Run every mutated binary only through `src/mutation/process.rs`
  (`run_to_files`) under the configured time limit and memory guard. Never
  spawn a mutated test binary directly.
- Never mutate files in the user's real checkout in place without the copy
  and cleanup boundary of `src/mutation/`.
- Ensure spawned process trees and orphan test workers are cleaned up on
  timeout, cancellation, and test drop.
- Keep mutation runs opt-in: no default static command invokes `mutation`.
