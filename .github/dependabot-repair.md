# Dependabot repair notes for cargo-fallow

The org-wide Dependabot workflow in `fallow-rs/.github` reads the `main` copy
of this file when it repairs a failed Dependabot pull request in this
repository. Its generic rules are in `dependabot/instructions.md` there.

## Rules

1. Add no sign-off or co-author lines. The App is the author of the commit,
   and the DCO check does not run on Dependabot pull requests.
2. The commit subject must pass commitlint: a conventional prefix and at most
   100 characters.
3. Add no file to `changelog.d/`.

## Install command

`npm ci --no-audit --no-fund --ignore-scripts` in the root. To change the
lockfile, use `npm install --package-lock-only --ignore-scripts`.

## Known causes and fixes

| Failed job | Cause | Fix |
| --- | --- | --- |
| `JS Lint`, step `oxfmt --check` | A new oxfmt version formats the scripts in another way. | Run `npm run fmt:js`. Commit only the formatted files. |
| `JS Lint`, step `oxlint` | A new oxlint version has a new rule in an enabled category. | Fix the reported code. Do not turn the rule off. |
| `Linux musl build`, step `Budgets` | The update changes the count of crates or the size of the binary. A maintainer must review a new budget in `scripts/budgets.json`. | Report "not fixed" with the old and the new value. |
| `Clippy` with a removed or renamed API | A compatible update deprecated or changed an API. | Change the call sites. Run `cargo clippy --all-targets --locked -- -D warnings`. |
| `Cargo Deny` or `Security Audit` | A new advisory affects `main` too. | Report "not fixed" and name the advisory. |
| `MSRV (1.98)` | The new version needs a newer Rust version. | Report "not fixed". |
| `Analyze (*)` with "must use the same version" | The `github/codeql-action` sub-actions differ. `action.yml` also pins `upload-sarif`. | Report "not fixed". |

## Local checks by job

- `JS Lint`: the install command, then `npm run lint:js`,
  `npm run fmt:js:check` and `npm run test:scripts`.
- `Clippy`: `cargo clippy --all-targets --locked -- -D warnings`.
- `Test`: run only the failed test with `cargo test --locked <test name>`.
