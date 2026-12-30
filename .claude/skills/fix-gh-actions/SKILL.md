---
name: fix-gh-actions
description: Investigate and fix failing GitHub Actions checks for cargo-fallow or its pull requests. Use when asked to debug CI failures, broken workflows, failed release jobs, or failing GitHub checks.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Fix GitHub Actions

Use GitHub run logs together with local repository inspection and local
reproduction when the failing job can run locally.

1. Identify the failing workflow, job, and exact step (`gh run view <ID> --log-failed`).
2. Classify the failure as flake, infrastructure, or real defect before
   acting. When multiple unrelated jobs fail at once, check
   https://www.githubstatus.com first.
3. Before retrying, check whether the branch base is stale with
   `git merge-base --is-ancestor origin/main HEAD`. Rebase or merge
   `origin/main` instead of retrying on a stale base.
4. Retry a suspected transient flake at most once. A second identical failure
   is a defect.
5. Inspect the relevant workflow files under `.github/workflows/`, helper
   scripts under `scripts/` and `.github/scripts/`, and `action/` or `ci/`
   scripts.
6. Reproduce locally whenever feasible (`hk run pre-commit --all`,
   `npm run test:scripts`, `cargo clippy --all-targets --locked -- -D warnings`,
   or targeted `cargo nextest run --locked`).
7. Fix the smallest root cause rather than loosening a check, adding a
   suppression, or weakening a test.
8. Re-run targeted validation and report any residual risk.

When the failure is in `action/` or `action.yml`, apply the
`ci-integration-reviewer` lens. When it is in release workflows, read
`.claude/rules/release-workflow.md` and `docs/release-procedure.md`.
