# Audit a change

`cargo fallow audit` judges a branch or a pull request. It gives one verdict,
`pass`, `warn` or `fail`, on the findings that the change introduces. A finding
that the base commit already has does not fail the run.

```bash
cargo fallow audit --base main
cargo fallow audit --base origin/main --format json --quiet
cargo fallow audit --brief
```

## How the command compares

1. The command finds the merge base of `HEAD` and the base ref. The change is
   each difference between that commit and the working tree. Uncommitted and
   untracked files count.
2. It runs the static checks on the working tree. When a finding can count, it
   also runs them on the merge base, in a temporary folder. The two runs use
   the configuration of their own version.
3. It compares the findings. The report has these findings:
   - each finding with a place in a changed file, with `introduced: true` or
     `introduced: false`;
   - each introduced dead-code finding in another file. When a change removes
     the last use of an item, the item becomes unused in a file that the diff
     does not show.

The match uses the parts of the stable finding id, without line numbers. An edit
above a finding does not make it new, and an item can move to another file of its
module in the same package. One finding of the base commit makes one finding
inherited. When there are more findings than before, one with an unchanged source
line is inherited first. When a change also edits the line of an old call, the
match compares the receiver, the arguments and the function of each call. This
choice changes which call has the mark, not the number of introduced findings.
These cases have their own rules:

- **Renamed file**: the match uses the old path. A visibility finding also
  stays inherited when the module of the file gets another name, but not when
  a module inside the file does. Its source line must stay the same.
  The result is the same before and after `git add`.
- **Renamed package**: an item with the same module path stays inherited, and so
  does each dependency finding of the package.
- **File that more than one target holds**: the match compares the item in each
  target, and one match is sufficient. So a visibility finding stays inherited when
  a target is added, removed or renamed. When targets get their own copies of the
  file, one finding of the base commit makes the finding in each copy inherited.
  But it makes only one finding of each module inherited.
- **Dependency**: the table and the key in `Cargo.toml` name the entry, the same
  as in a [baseline](adoption.md). An unused entry stays inherited when it gets
  another version, path or source. An entry with a new key is introduced.
- **Parse error**: a file with another reason than before is introduced.
- **Clone group**: a group matches after an edit of its copies, the same as
  with [`--baseline`](adoption.md). A group with one more copy is introduced.
  A group is inherited when the change adds no line of a copy.
  `attribution.duplication_demoted` counts the groups that only this last rule
  makes inherited.
- **File growth**: a file over the line limit that grows is always introduced.
  The rule compares the working tree with the merge base.
- **Worse function**: a function that was over a complexity limit before the
  change stays inherited when its complexity increases. When its metric grows
  strictly worse, `audit` marks it with `worsened: true`, `base_metric`, and
  `head_metric`, and applies `--worsened`.

An introduced boundary violation counts only when a changed file has it. When a
change adds a rule to `Cargo.toml`, run `cargo fallow architecture` to see each
violation.

## The base ref

The command uses the first ref that it finds:

1. `--base <REF>`, or its other name `--changed-since <REF>`.
2. The variable `FALLOW_AUDIT_BASE`.
3. The upstream of the branch, except when the upstream is the pushed copy of
   the same branch. That copy already has the commits of the change.
4. The default branch of `origin`, then `origin/main`, then `origin/master`.
5. On `main` or `master`, the upstream, when the repository has no such branch
   of `origin`.
6. The local `main` or `master`, only when the repository has no `origin`.

When git does not know the ref, or when there is no base, the run exits 2. This
is also true with `--report-only`: a run with no base has no verdict. In a CI
checkout, get the history first, for example with `fetch-depth: 0`.

The run also exits 2 when the checks cannot run on the base commit, for example
because its `Cargo.toml` is not valid. A run with no finding, and `--gate all`,
do not check that commit.
A base commit with no workspace gives no error, and each finding is then
introduced.

## Verdict and exit code

| Verdict | Meaning | Exit code |
| --- | --- | --- |
| `pass` | No finding counts. | `0` |
| `warn` | Each finding that counts has the `warn` severity, or a changed target root file does not parse. | `0` |
| `fail` | A finding that counts has the `error` severity. | `1` |

The parse check reads the root file of each target. A syntax error in another
module file gives no finding, the same as in `cargo fallow`.

The severity of a rule comes from [`[workspace.metadata.fallow.rules]`](adoption.md).
The verdict is the `audit-verdict` gate in `gate_outcomes`.

| Flag | Effect |
| --- | --- |
| `--gate new-only` | Only the introduced findings count. This is the default. |
| `--gate all` | Each finding in a changed file counts. A finding in a `Cargo.toml` counts only when the change edits that file. The findings have no `introduced` member. |
| `--fail-on-findings` | A `warn` finding that counts gives the verdict `fail`. An inherited finding still does not count. |
| `--ci` | The same as `--format sarif --fail-on-findings --quiet`. |
| `--fail-on-parse-error` | A changed target root file that does not parse gives the verdict `fail`, unless the base commit has the same error. |
| `--no-findings-gate` | The verdict does not change the exit code. `--fail-on-parse-error` still does. |
| `--report-only` | The run exits 0 with each verdict. The verdict stays the same. |
| `--no-cache` | Bypass the base-commit cache for this run. Setting `FALLOW_NO_CACHE=1` has the same effect. |
| `--fail-on-weakening [KINDS]` | Fail when weakening signals match the armed kinds (`all`, `test-weakened`, `threshold-lowered`, `suppression-added`, `policy-relaxed`, `security-check-removed`). Bare `--fail-on-weakening` arms all kinds. |
| `--worsened <POLICY>` | Control how worsened inherited findings affect the verdict: `warn` (default), `error`, or `off`. |
| `--staged` | Audit the staged git index instead of the working tree. Defaults to comparing against `HEAD` when `--base` is omitted. |

The `duplication-threshold` gate judges the whole workspace, so an audit does
not have it.

## Select the analyses

The command runs `dead-code`, `architecture`, `duplication` and `health`.
`--only-analyses <LIST>` runs only the named ones, and `--skip-analyses <LIST>`
leaves the named ones out. `dead-code` in a list also names `architecture`, the
same as in fallow for JavaScript, where one analysis holds both.
`-p <PACKAGE>` keeps only the findings with a place in a changed file of the
package, and the dead code of the package in other files. This also applies to
parse errors.

## Baselines

The command leaves out the findings of the `baseline` file in
`[workspace.metadata.fallow]`. `--no-baseline` ignores the file. `--baseline`,
`--save-baseline` and `--fail-on-stale-baseline` exit 2, because the base commit
takes the place of a baseline.

## Base-commit cache

`audit` caches the base-commit analysis under `<target_dir>/fallow/audit/`.
The cache key hashes the tool version, base commit SHA, selected analyses, and
package filters. It also hashes the production override, baseline mode, and base
`Cargo.toml` and `Cargo.lock`. Pass `--no-cache` or set `FALLOW_NO_CACHE=1` to
bypass the cache.

## Cleared complexity and security suppressions

When a function drops below the cognitive complexity limit, `audit` reports
`cleared_complexity`. Each entry gives `expanded_cognitive`, which adds the
cognitive complexity of single-use private helpers in the same file. When
`expanded_cognitive` still exceeds the limit, `exceeds_limit` is `true`. Human
and markdown output then include a warning note.

When changed files contain a `security` suppression comment without
`-- <reason>`, `audit` lists it in `security_suppressions_without_reason`.

## Anti-gaming weakening detection

During every base-comparing `audit` (`--gate new-only`), `cargo fallow` compares
base blobs with head files and reports `weakening_signals` in the JSON report
and in `--brief`:

- `test-weakened`: a test function was removed, marked `#[ignore]` or
  `#[cfg_attr(..., ignore)]`, or lost assertions, or a test file containing
  tests was deleted or renamed out of scope.
- `threshold-lowered`: a numeric limit under `[workspace.metadata.fallow]` was
  raised or deleted back to a higher default, or a rule severity was relaxed.
- `suppression-added`: a net new `fallow-ignore` comment or config ignore/allow
  entry (`deps.ignored`, `package.metadata.fallow.deps.ignored`,
  `files.exclude`, `visibility.exclude-crates`, `visibility.public-crates`,
  `health.exclude`, `duplication.exclude`, or boundary allowlists) was added.
- `policy-relaxed`: a config change added `baseline`, enabled
  `duplication.production` or `duplication.skip-local`, relaxed
  `health.cyclomatic-policy`, narrowed `visibility.kinds`, or removed boundary
  rules.
- `security-check-removed`: a CI workflow under `.github/workflows/` or
  `.gitlab-ci.yml` removed `cargo fallow`, `cargo audit`, `cargo deny`, or
  `codeql`.

Pass `--fail-on-weakening` (or `--fail-on-weakening <KINDS>`) to fail the
`weakening-signals` gate with exit code 1 when any armed signal is detected.
With `--report-only`, the gate is reported as unenforced and exits 0.
`--fail-on-weakening` exits 2 with `--gate all`, because `--gate all` does not
compare against a base commit.

## Staged index isolation

Pass `--staged` to audit only the staged git index. The command writes the
staged tree with `git write-tree`, respects `GIT_INDEX_FILE`, exports the tree
into a temporary folder, and compares it against `HEAD` (or `--base <REF>`).
Unstaged edits and untracked files do not affect the verdict.

## Review brief

`--brief` prints facts for the reviewer and exits 0 with each verdict. Two runs
on the same commits and the same working tree give the same text. An untracked
file is part of the change, so write the brief outside the repository or to a path
that git ignores.

- `triage`: the number of files, with a renamed file as one file, hunks and net lines, with a risk class. The
  class is `high` from 20 files or 500 net lines, and `medium` from 5 files or
  100 net lines.
- `partition`: the changed files by folder, and an order for the review. A
  folder comes after the folders that it imports from. In a cycle of folders,
  the first name comes first.
- `impact_closure`: the files outside the diff that import a changed file,
  directly or through other files. `coordination_gap` lists the direct uses
  with their lines.
- `deltas`: the new boundary violations, the changes of the
  [public API](api.md), the new dependencies and the new members.
  `public_api_skipped` lists each library that the run cannot compare, with the
  reason. `--decisions` has this list too.
- `decisions`: the structural decisions of the change, as questions.

`--decisions` prints only the decisions. A decision is a new external package,
a change of the API of a published library, a new dependency between members, or
a new boundary violation. A new dev-dependency is no decision. A decision does
not use the resolved dependencies: a registry package with the name of a member
and a version that fits counts as that member. The first decision has the largest
`consequence`: the number of affected files outside the diff, times a weight for
how hard the decision is to undo. `--max-decisions <N>` sets the limit, from 3 to 5. The
default is 4. `truncated` counts the decisions over the limit.

Both flags have only `human`, `json` and `markdown` output. They choose their
own analyses and compare with the base commit, so `--only-analyses`,
`--skip-analyses` and `--gate all` exit 2 with them.

## Output

The command has each [output format](output.md#output-formats) except `badge`.
An inherited finding stays visible, but does not look like a new one:

| Format | Inherited finding |
| --- | --- |
| `human`, `markdown` | In its own `Inherited` list |
| `json` | `introduced: false` |
| `sarif` | `baselineState: "unchanged"` and the level `note`. An introduced finding has `baselineState: "new"`. |
| `codeclimate` | The severity `info` |
| `compact` | `[inherited]` at the end of the line |
| `github-annotations` | A notice |
| `github-summary` | `(inherited)` at the end of the message, after the findings that count |

The [comment and review formats](output.md#comments-and-reviews) name
the base commit:

| Format | Output |
| --- | --- |
| `pr-comment-github`, `pr-comment-gitlab` | One markdown comment with the verdict. Its first line is a hidden marker, so a script can find the comment and update it. |
| `review-github` | JSON for a GitHub review, with `event`, `body` and `comments`. `meta.check_conclusion` gives the verdict as `success`, `neutral` or `failure`. |
| `review-gitlab` | JSON with one `position` for each merge request discussion. The commits come from `CI_MERGE_REQUEST_DIFF_BASE_SHA` and `CI_COMMIT_SHA` when they are set. It has no verdict. Add `--json-file` to get the verdict from the same run. |

A review has a comment only for a finding that counts, on a line that the
change adds. `omitted_findings` counts the other ones, and the review has at most
50 comments. Each comment ends with a hidden fingerprint, and `marker_regex`
finds it, so a script does not post the same comment two times. cargo-fallow
does not post a comment itself.

```bash
cargo fallow audit --format pr-comment-github --quiet > comment.md
cargo fallow audit --format review-github --quiet > review.json
```

The [GitHub Action](../action/README.md#audit-a-change) runs this command with
`command: audit`. On a pull request, it writes both files and gives their paths as outputs.

The [file options](output.md#save-and-reuse-a-report) `--output-file`,
`--json-file`, `--sarif-file` and `--pretty` also work here. The run exits 2 with
`--lean`, and with `--sarif-file` next to `--brief` or `--decisions`.
`report --from` does not read an `audit` report.

## Differences from fallow for JavaScript

The names, the flags and the exit codes are the same as in `fallow audit`. These
parts do not exist here: the `audit` configuration table, the owners of a
decision, and the focus map of the brief.
