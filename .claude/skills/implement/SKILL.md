---
name: implement
description: Research, test, implement, document and validate a cargo-fallow feature, fix or repository change. Use when asked to build or change cargo-fallow.
---
<!-- Generated from .agents/skills. Do not edit. -->

# Implement

Deliver the change through the lifecycle of this repository:
`implement`, then `review`, then `ship`, then `sweep`.

1. Read the page in `docs/` of each command that the change touches.
   `CONTRIBUTING.md` has the gates and the test keep bar.
2. Check the branch, the worktree, the open pull requests and `origin/main`.
   Other workers can use the same checkout. Make a worktree from the newest
   `origin/main` with a branch `<type>/<slug>`. The type is a conventional
   commit type.
3. For a new command, flag, JSON field or exit code, look at how fallow
   does the same thing for TypeScript. Keep its names,
   flags, JSON fields and exit codes where they make sense for Rust.
4. Prove the fix or feature first. For a bug, get a command or temporary test
   that fails before you change the code. Commit a permanent test only when it
   clears the keep bar in `CONTRIBUTING.md#test-evidence`. Otherwise record the
   proof in the pull request test plan (`Tests kept: none` is valid). Permanent
   Rust unit tests live in `src/`, CLI contract tests go under `tests/`, and
   script tests are `scripts/<name>.test.mjs`.
5. Write the code. Keep the module layout of `AGENTS.md`. A file over 2000
   lines must not grow, so move new code to a new module.
6. Validate a change to the analysis on real workspaces: the corpus in
   `tests/corpus/README.md` and cargo-fallow itself. A false positive is
   not acceptable. When the syntax cannot decide, give credit and do not
   report.
7. Update `README.md`, `docs/`, `docs/output-schema.json`,
   `action/README.md` and `docs/gitlab.md` where the behavior shows.
8. Add a changelog fragment `changelog.d/<slug>.md` for a change that a
   user can see. The check reads only the top level of `changelog.d/`, so
   the name has no `/`. Do not edit `CHANGELOG.md`. `changelog.d/README.md` gives
   the format.
9. Run `cargo nextest run --locked`, and `npm run test:scripts` when a
   script changed. The pre-commit and pre-push hooks run the other gates of
   the Quality gates table in `CONTRIBUTING.md`. When the hooks are not
   installed, run `hk run pre-commit --all`. Run a gate with no hook by hand
   only when the change touches it.
10. Commit signed with `git commit -S -s` and a conventional prefix. Push
    and open a pull request. Write each open item in the body.
11. Continue with `review`, `ship` and `sweep` in the same session. Do not
    stop at an open pull request. Stop only for a decision of the owner.

## Definition of done

- Each pull request of the objective is merged to `main`, and CI on the
  merged commit is green.
- Pinned auto-merge was armed before each CI wait. In a T3 Code thread,
  each merge was by hand at a wake (see `ship`).
- Each follow-up is fixed in a pull request or filed as an issue in
  `fallow-rs/cargo-fallow`. A note in an ignored file, in `/tmp` or in the
  chat does not track a follow-up.
