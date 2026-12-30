---
paths:
  - ".github/workflows/release.yml"
  - ".github/workflows/release-published.yml"
  - ".github/workflows/scorecard.yml"
  - ".github/zizmor.yml"
  - "docs/release-procedure.md"
  - "scripts/verify-release-*.mjs"
  - "scripts/publish-github-release.mjs"
---

# Release workflow security boundary

- `docs/release-procedure.md` is the canonical release contract.
- Preserve the separation between preparation jobs and credential-bearing
  publication jobs (`attest`, `sign`, `publish-crate`).
- Keep signed Git tag creation (`git tag -s`), rolling tag updates (`v0`),
  and GitHub Release publication in the maintainer workflow via
  `scripts/publish-github-release.mjs`.
- When any release contract file changes, update
  `.agents/skills/cargo-fallow-release/SKILL.md`, refresh its
  `release-contract` SHA-256 pin verified by
  `.github/scripts/release-skill.test.mjs`, and run
  `npm run generate:agent-adapters`.
