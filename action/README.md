# cargo-fallow GitHub Action

The action runs one `cargo fallow` command in a GitHub Actions job, and reports
the result in these ways:

- It writes the gates and the findings to the job summary.
- Each finding shows as an annotation on its line.
- With `sarif: true`, it uploads the SARIF log to code scanning.
- The job fails when an enforced gate fails, or when the run has an execution
  error.

The action is defined in `action.yml` at the root of this repository.

## Requirements

- Install a Rust toolchain before the action step, because each command runs
  `cargo metadata`.
- `mutation` also needs `cargo-nextest` and the `llvm-tools` component.
- When you use `audit`, or `base` with `health`, `api` or `mutation`, the checkout needs the
  history of the base ref. Set `fetch-depth: 0` on the checkout step.
- `api` needs `base`. When `base: auto` finds no commit, for example on the
  first push of a branch, the `api` step fails. The comment shows the
  `api-removals` gate, one count line and at most 20 rows of
  `crate | change | path | before -> after`, also with a larger
  `max-annotations`. An added item has no row.
- `sarif: true` needs `permissions: security-events: write`. A private or an
  internal repository also needs GitHub Advanced Security.

## Examples

This example runs `dead-code` (dependency rules only) as a check on each pull request:

```yaml
jobs:
  cargo-fallow:
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@<sha>
        with:
          persist-credentials: false
      - uses: dtolnay/rust-toolchain@<sha>
        with:
          toolchain: stable
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          command: dead-code
          args: --only-rules deps
```

This example runs the mutation tests on the changed lines of a pull request:

```yaml
      - uses: actions/checkout@<sha>
        with:
          persist-credentials: false
          fetch-depth: 0
      - uses: dtolnay/rust-toolchain@<sha>
        with:
          toolchain: stable
          components: llvm-tools
      - uses: taiki-e/install-action@<sha>
        with:
          tool: cargo-nextest
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          command: mutation
          base: auto
          mutation-package: my-crate
          mutation-time-budget: '1800'
```

This example fails a pull request only for the findings that it introduces. See
[Audit a change](#audit-a-change).

```yaml
      - uses: actions/checkout@<sha>
        with:
          persist-credentials: false
          fetch-depth: 0
          # The lines of the annotations are then lines of the pull request.
          ref: ${{ github.event.pull_request.head.sha }}
      # toolchain as above
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          command: audit
```

With this configuration, the health findings go to code scanning, and the job
does not fail on them:

```yaml
    permissions:
      contents: read
      security-events: write
    steps:
      # checkout and toolchain as above
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          command: health
          report-only: 'true'
          sarif: 'true'
```

## Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `command` | empty | Empty or `combined` for all static analyses, or `dead-code`, `duplication`, `architecture`, `health`, `mutation`, `api` or `audit`. |
| `working-directory` | `.` | The folder in which the command runs. |
| `manifest-path` | empty | The `Cargo.toml` of the workspace, relative to `working-directory`. |
| `format` | `human` | The format of the report in the log and in the `report` output: `human`, `json` or `sarif`. |
| `sarif-output` | `always` | `when-needed` can omit the SARIF log for a clean combined run with no SARIF consumer. See [How the action runs a command](#how-the-action-runs-a-command). |
| `report-only` | `false` | Pass `--report-only`: report findings and gate verdicts without failing the job. |
| `findings-gate` | `true` | Enforce error-severity findings gates by default. Set `false` to pass `--no-findings-gate`. |
| `fail-on-findings` | `false` | Pass `--fail-on-findings`: promote warning-severity findings to gate failures. |
| `args` | empty | More arguments, separated by spaces. The action does not expand them in a shell. The action rejects `--format` and `--quiet`, because it sets them itself. For example, `--changed-since origin/main` reports only the findings in the changed files. |
| `base` | empty | The ref to compare with. The action passes it as `--base` to combined, `health`, `api` and `audit`, and as `--in-diff` to `mutation`. `auto` uses the base commit of the pull request, or on a push, the commit before the push. For `audit`, empty means `auto`, unless the variable `FALLOW_AUDIT_BASE` is set. See [Base](#base). |
| `install` | `auto` | See [Install](#install). |
| `version` | empty | The version for `install: release` and `install: cargo`. When empty, the action uses the version of its own ref. |
| `sarif` | `false` | Upload the SARIF log to code scanning. The action does not upload for a pull request from a fork, because the token of that run is read-only. |
| `sarif-category` | empty | The code scanning category. When empty, the action uses `cargo-fallow-<command>`. Give each call its own category when two calls run the same command on other workspaces. Else the second upload replaces the alerts of the first. |
| `annotations` | `true` | Show each finding as an annotation. |
| `max-annotations` | `50` | The maximum number of annotations, and of findings in the job summary. Errors come first. GitHub shows at most 10 annotations of each level for a step. |
| `summary` | `true` | Write the job summary. |
| `changed-since` | empty | Report only the findings in the files that changed since this ref. The action passes it as `--changed-since`. Only the static commands use it. |
| `auto-changed-since` | `false` | On a pull request, pass the base commit of the pull request as `--changed-since` when `changed-since` is empty. |
| `baseline` | empty | A baseline file from `--save-baseline`, relative to `working-directory`. Use a regular UTF-8 file of at most 64 MiB. The action passes it as `--baseline`. |
| `save-baseline` | empty | Write the findings of the run to this file (`--save-baseline`). The run then exits 0. |
| `comment` | `false` | Post one sticky comment on the pull request, or update it. A clean run posts no first comment. See [Pull request comment](#pull-request-comment). |
| `comment-key` | empty | The key of the sticky comment. Use letters, digits, `.`, `-` and `_`. When empty, the action uses the command name. Give each call its own key when two calls run the same command. |
| `artifacts-dir` | empty | The folder for the report files. When empty, the action makes a new folder in `RUNNER_TEMP` for each call. |
| `github-token` | `github.token` | The token for the code scanning check, the SARIF upload and the pull request comment. |
| `mutation-package` | empty | `--package` |
| `mutation-max-mutants` | empty | `--max-mutants` |
| `mutation-time-budget` | empty | `--time-budget`, in seconds |
| `mutation-jobs` | empty | `--jobs` |
| `mutation-timeout` | empty | `--timeout`, in seconds |

The `mutation-*` inputs apply only to `command: mutation`. For other flags, use
`args`. The `changed-since`, `auto-changed-since`, `baseline` and `save-baseline`
inputs apply only to the static commands. A `mutation` run ignores them and
writes a warning. An `audit` run fails with `baseline` or `save-baseline`,
because the base commit takes the place of a baseline.

### Base

`base: auto` selects the commit to compare with in this way:

- On a pull request, it uses the base commit of the pull request.
- On a push, it uses the commit before the push (`github.event.before`).
- The push of a new branch or tag has no commit before it. The run then compares
  with no base and writes a notice. Combined and `health` runs then have no
  growth gate, and `mutation` runs each mutant.
- On another event, for example `workflow_dispatch`, `schedule` or
  `merge_group`, there is no commit to use, so the run also compares with no base.
- For `audit`, a push to another branch than the default branch, or a push of a tag, compares with the
  default branch. The commit before the push already has the findings of earlier
  pushes, so a second push would pass with them.
- With no commit to use, `audit` [finds a base itself](../docs/audit.md#the-base-ref),
  for example `origin/main`. On the default branch, that audit has no change to judge.

A shallow checkout can miss the commit. In that case, the action fetches only that
commit with `--depth=1`, and the clone gets it as a shallow commit. After a force
push, the old commit can be missing from the remote. Use `fetch-depth: 0` for a
full comparison. `audit` always needs `fetch-depth: 0`, because it compares with the
merge base of `HEAD` and the base ref.

When the action cannot read the commit, or the event gives a value that is not a
commit SHA, the result depends on the command:

- Combined, `health`, `mutation` and `audit` need the base for a gate. Without it,
  the growth gate or the in-diff selection passes without a check, and an audit
  has no verdict. So the step fails with an error that tells you to use
  `fetch-depth: 0`. After a force push the old commit is gone, so set `base` to a
  ref, for example `origin/main`.
- Each other command ignores the base, so the run writes a notice and goes on.

The cases with no commit to read (no pull request base and no push, or the push
of a new branch) stay a notice for each command.

### Audit a change

`command: audit` runs [`cargo fallow audit`](../docs/audit.md). Its verdict counts
only the findings that the change introduces. The exit code, the summary, the
annotations and the SARIF log work as for the other commands:

- The verdict `fail` fails the job. `gates-failed`, `gates-warned` or
  `gates-passed` has `audit-verdict`.
- On a pull request, `actions/checkout` gives the merge commit by default, but GitHub
  shows an annotation at the same line number in the head commit of the pull request.
  When the base branch changed the same file, the annotation can be on a wrong line.
  To prevent this for each command, set
  `ref: ${{ github.event.pull_request.head.sha }}` on the checkout step.
- Use the `pull_request` event. The default checkout of `pull_request_target` does not
  have the change. The step fails when the head commit of the pull request is not in
  the history of the checkout. Do not check out the head of the pull request
  in a `pull_request_target` job, because that job has a write token and secrets.
- An inherited finding stays visible. It has the mark `(inherited)` in the
  summary, and its annotation is a notice. The `issues` output counts it too.
- The SARIF log has only the findings of the change. An upload on the default
  branch closes the alerts of the other files in its category, so use `sarif: true`
  with `audit` only on pull requests.
- The command needs a cargo-fallow release after 0.8.0. With an older binary the step
  fails, and the error names the version.
- Do not put `artifacts-dir` in the repository, unless git ignores that folder. An
  audit counts an untracked file as part of the change.

On a pull request, the action also writes a comment and a review to files, and
gives their paths in the outputs `pr-comment` and `review`. The action does not
post these files, so the default needs no write permission. Each file takes one
more run of the command. For a sticky comment with the job summary,
use [`comment: true`](#pull-request-comment).

This example posts the review. It leaves out each comment that the workflow posted
before. The lines of a review must be lines of the head commit, so the checkout step
needs that commit, and `commit_id` names it:

```yaml
    permissions:
      contents: read
      pull-requests: write
    steps:
      - uses: actions/checkout@<sha>
        with:
          persist-credentials: false
          fetch-depth: 0
          ref: ${{ github.event.pull_request.head.sha }}
      # toolchain as above
      - uses: fallow-rs/cargo-fallow@<sha>
        id: audit
        with:
          command: audit
      - name: Post the review
        if: ${{ !cancelled() && steps.audit.outputs.review != '' && !github.event.pull_request.head.repo.fork }}
        shell: bash
        env:
          GH_TOKEN: ${{ github.token }}
          PULL: repos/${{ github.repository }}/pulls/${{ github.event.pull_request.number }}
          HEAD_SHA: ${{ github.event.pull_request.head.sha }}
          REVIEW: ${{ steps.audit.outputs.review }}
        run: |
          warn() { echo "::warning::The step cannot $1 the review. It needs 'pull-requests: write'."; exit 0; }
          gh api --paginate "$PULL/comments" \
            --jq '.[] | select(.user.login == "github-actions[bot]") | .body' > "$RUNNER_TEMP/posted.txt" \
            || warn "read the comments for"
          jq --rawfile posted "$RUNNER_TEMP/posted.txt" --arg head "$HEAD_SHA" \
            '{commit_id: $head, event, body, comments: [.comments[] | .fingerprint as $id
              | select($posted | contains($id) | not) | {path, line, side, body}]}' \
            "$REVIEW" > "$RUNNER_TEMP/review.json"
          if jq -e '.comments != []' "$RUNNER_TEMP/review.json" > /dev/null; then
            gh api -X POST "$PULL/reviews" --input "$RUNNER_TEMP/review.json" > /dev/null || warn post
          fi
```

A pull request from a fork has a read-only token, so the step does not run for it. The
token of a Dependabot pull request is also read-only, so the step then writes a warning. The
audit itself needs no token, and still gives its verdict. To post the comment file instead,
find an earlier comment from the marker in its first line,
`<!-- fallow-id: cargo-fallow-audit -->`.

### Pull request comment

With `comment: true`, the action posts one comment on the pull request. The
comment has the same text as the job summary, with the gates and the findings.
The comment starts with a hidden marker that contains the `comment-key`. On the
next run of the job, the action finds the comment from this marker and updates
it. The action does not add a second comment.

A clean run has no issue, exit code `0` and no gate that fails or warns. In an
`audit`, an inherited finding is not an issue here. A
clean run posts no first comment, so a clean pull request gets no comment and
no notification. When a comment of an earlier run exists, a clean run updates
it, so the comment does not keep old findings. When the text of the comment
does not change, the action does not update it.

```yaml
    permissions:
      contents: read
      pull-requests: write
    steps:
      - uses: actions/checkout@<sha>
        with:
          persist-credentials: false
          fetch-depth: 0
      - uses: fallow-rs/cargo-fallow@<sha>
        with:
          auto-changed-since: 'true'
          comment: 'true'
```

- The step needs `pull-requests: write`. Without that permission, for example with
  the token of a Dependabot pull request, the action writes a warning and posts no
  comment. The job still passes or fails on its gates.
- A pull request from a fork has a read-only token, so the action posts no comment
  and writes a notice. In a `pull_request_target` run from a fork, the action also
  posts no comment.
- On an event with no pull request, the action posts no comment.
- The action updates a comment only when the author of that comment is the login
  of the token. For the default token, the author is `github-actions[bot]`.
- When the summary is longer than 60000 bytes, the action cuts the comment and
  adds a line that points to the job summary.
- `auto-changed-since` and `changed-since` need the history of the base commit, so
  set `fetch-depth: 0`.

### Gate flags

Every command enforces error-severity findings gates by default. Set
`report-only: 'true'` to pass `--report-only`, `findings-gate: 'false'` to pass
`--no-findings-gate`, or `fail-on-findings: 'true'` to pass `--fail-on-findings`.
When `args` already passes one of those flags, the action keeps it and does not
add a second gate flag.

Combined and `health` runs check file growth only with `--changed-since` (or
`--base`) or `--staged`. To enable the gate, set the `base` input.

An execution error (exit code 2) fails the job, also with `report-only: 'true'`.

### Without the action

`cargo fallow` can write the same annotations as the action, and a job summary
that looks the same in GitHub:

```yaml
- run: cargo fallow --format github-annotations --quiet --json-file saved.json
- if: always()
  run: cargo fallow report --from saved.json --format github-summary >> "$GITHUB_STEP_SUMMARY"
```

The action does not use these two formats. It builds the annotations and the
summary with jq, from the JSON report and the SARIF log. A second run of
`cargo fallow mutation` takes minutes, so the action does not run the binary
again for each format.

## Outputs

| Output | Meaning |
| --- | --- |
| `exit-code` | The exit code of the JSON run: `0`, `1` or `2`. |
| `results` | The path of the JSON report, or of the JSON error document. |
| `sarif` | The path of the SARIF log. The paths in the log are relative to the repository root. Empty when the run has no SARIF log. |
| `report` | The path of the report in the `format` input. After an execution error, or for `mutation` with `format: human`, this is the path of the JSON report. |
| `issues` | The `total_issues` value of the report. |
| `gates-failed`, `gates-warned`, `gates-passed`, `gates-skipped` | The names of the gates with each status, separated by commas. |
| `mutation-score` | For `mutation` only, the mutation score in percent, with one decimal. |
| `pr-comment` | For `audit` on a pull request only, the path of a Markdown comment. See [Audit a change](#audit-a-change). |
| `review` | For `audit` on a pull request only, the path of a JSON review with inline comments. |
| `error-code` | The `code` of the JSON error document, else empty. |
| `install-method` | `path`, `release`, `cargo` or `source`. |

## Install

| Method | What it does |
| --- | --- |
| `auto` | Uses `cargo-fallow` on the PATH when no `version` is set, or when its version is the `version` input. Else, it downloads the release binary of the version. When no release binary is available for the runner, it builds the source of the action ref. |
| `path` | Uses `cargo-fallow` on the PATH. |
| `release` | Downloads `cargo-fallow-<version>-<target>.tar.gz` (`.zip` on Windows) from the GitHub release `v<version>`. It checks the Ed25519 signature in the `.sig` file, then the SHA-256 in the `.sha256` file. Linux runners get the static `musl` binary. |
| `cargo` | Runs `cargo install --locked cargo-fallow` from crates.io. |
| `source` | Runs `cargo install --locked --path` on the source of the action ref. |

The action checks the signature first, and then the checksum:

- The signature check uses the Ed25519 public key in
  `action/scripts/verify-signature.mjs`. The release workflow signs each archive
  with the private key of that pair. If someone replaces an archive and its
  checksum file, this check fails.
- The checksum file comes from the same release as the archive, so the checksum
  check finds a damaged download.
- The signature does not include the version. After the unpack, the action runs
  `cargo-fallow --version`, and stops the job when the version is not the
  requested version. This stops an older signed archive from replacing a newer
  one.
- A bad signature, a missing `.sig` file or a checksum mismatch stops the job.
  After such a failure, `auto` does not build from source.
- The check needs `node`, and each GitHub-hosted runner has `node`. On a runner
  without `node`, `release` stops the job, and `auto` builds the source.
- The install script removes the temporary download folder when it exits,
  even after a failed download or check.

## How the action runs a command

The action first runs the command with `--format json`. The action uses the exit
code of that run to pass or fail the job. For a static command, the action runs the command
again for the SARIF log by default. The first run of `audit` writes the SARIF log too. When `format` is `human`, it runs the command a third
time for the human report. An `audit` on a pull request has two more runs, for the comment
and the review. `mutation` runs the tests of each mutant, so the action
runs `mutation` only one time. The SARIF log of `mutation` comes from
`action/jq/mutants-sarif.jq`. `action/tests/run.sh` compares the output of that
filter with the SARIF output of a real run.

For a JSON-only check, use these inputs to avoid the extra SARIF analysis on
a clean result:

```yaml
        with:
          format: json
          annotations: 'false'
          sarif-output: when-needed
```

This mode omits SARIF only for combined runs with exit code zero, no
findings or stale suppressions, and no warning or failed gate. Unknown report
schemas keep SARIF. `format: sarif`, `annotations: true` or `sarif: true`
always requests SARIF, including for a clean run. Other commands keep their
SARIF output. The default `always` mode preserves the existing outputs.

When the log is omitted, the `sarif` output is empty. The JSON report, gate
verdict, job summary and comment text stay the same. Runs with findings keep
the SARIF diagnostics used by the summary and comments.

## Tests

```bash
shellcheck -x action/scripts/*.sh action/tests/run.sh
bash action/tests/run.sh
```

The `GitHub Action` workflow runs these tests, and runs the action on this
repository. Pull requests and pushes to `main` use only Linux. The weekly run and
a manual run also use macOS. The action self-test also runs on Windows in those
two runs.
