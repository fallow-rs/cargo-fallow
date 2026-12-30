---
name: panel-review
description: Review a cargo-fallow design, plan, workflow, CLI surface, documentation architecture, or user experience with representative Rust end-user and specialist perspectives. Use before implementing a user-facing or design-heavy change.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Panel review

1. Read the controlling plan, issue, or specification first.
2. Build one concise evidence package from current source, live CLI output,
   and relevant public contracts (`README.md`, `docs/`,
   `docs/output-schema.json`).
3. Apply `.agents/agents/user-panel.md` for representative Rust users, plus
   domain lenses from `team-assembly` (CLI, JSON, CI formats, LSP, MCP,
   security, or agent ergonomics) as applicable.
4. Collect concrete blockers, concerns, follow-ups, and no-action decisions.
5. Verify every load-bearing claim against source or a live command before
   accepting it.
6. Filter findings: drop style preferences and "a different design also
   works" unless a concrete user cost or failure is shown. Put each dropped
   item under No action with one reason.
7. Synthesize decisions under:
   - Fix before change
   - Fix now
   - Follow-up
   - No action
8. Record approved decisions in `.plans/<task>.md` (untracked) or in the PR
   description.

Never expose private source text or internal review labels in public output.
Panel feedback is evidence, not authority over tested contracts.
