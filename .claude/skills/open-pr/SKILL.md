---
name: open-pr
description: Prepare local changes for review with an intentional signed commit, push, and ready pull request for cargo-fallow. Use when asked to publish work, open a PR, or turn local changes into a reviewable branch.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Open a pull request

cargo-fallow pull requests are ready for review. Open a draft only when the
owner asks for a draft.

1. Review the changed files and confirm the scope matches the task.
2. Run the smallest relevant validation for the touched area, plus the hooks
   (`hk run pre-commit --all`). Note every check that you skipped and why.
3. Use a branch name with a conventional prefix (`feat/<slug>`, `fix/<slug>`,
   `perf/<slug>`, `refactor/<slug>`, `docs/<slug>`, `chore/<slug>`,
   `test/<slug>`, `ci/<slug>`).
4. Add a changelog fragment under `changelog.d/<slug>.md` for any
   user-visible change. Do not edit `CHANGELOG.md`.
5. Commit with a conventional subject and `git commit -S -s` (GPG signature
   and DCO sign-off). Add no AI attribution or `Co-Authored-By` trailers.
6. Push the branch with plain `git push` (never `--signed`).
7. Write a concise PR body in plain ASD-STE100 English with no em-dashes:
   - `Closes #<N>` or `Closes: N/A`;
   - behavior before and after;
   - door (one-way or two-way) and blast radius;
   - test plan and `Tests kept:` line (per `CONTRIBUTING.md#test-evidence`);
   - links to issues for any needed follow-ups that do not fit in this PR,
     and "Known limits" for accepted limits.
8. Open a ready PR with a conventional title. After a title edit, wait for
   the new `edited` Commitlint run instead of rerunning the old job.
