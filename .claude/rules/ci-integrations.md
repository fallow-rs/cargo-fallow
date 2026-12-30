---
paths:
  - "action.yml"
  - "action/**"
  - "ci/**"
---

# CI integration constraints

- Quote every shell variable expansion (`"$VAR"`) and start scripts with
  `set -euo pipefail`.
- Guard jq filters against empty arrays, null values, and missing optional
  fields.
- Never log, echo, or embed tokens in URLs or error messages.
- Keep checksum and signature verification intact in
  `action/scripts/install.sh` and `action/scripts/verify-signature.mjs`.
- Keep PR and MR comments idempotent via the cargo-fallow marker and within
  platform character limits.
- Update `action/README.md` or `docs/gitlab.md` when inputs, variables, or
  artifacts change, and run the integration tests under `action/` or `ci/tests/`.
