# GitLab CI

`ci/gitlab-ci.yml` is a template for GitLab CI. The job runs one static
command of cargo-fallow and writes a code quality report, so the merge request
widget shows the findings. It can also post one merge request note with the
markdown report, and it updates that note on the next run.

```yaml
include:
  - remote: 'https://raw.githubusercontent.com/fallow-rs/cargo-fallow/<ref>/ci/gitlab-ci.yml'

cargo-fallow:
  extends: .cargo-fallow
  variables:
    CARGO_FALLOW_REF: "<ref>"
    CARGO_FALLOW_COMMENT: "true"
```

Use the same `<ref>` in the include and in `CARGO_FALLOW_REF`: the job
downloads `ci/scripts/run.sh` and `ci/scripts/comment.sh` from that ref. When
you vendor the template and `ci/scripts/` into your repository, the job uses
the vendored scripts.

## Use the CLI in a custom job

Save the analysis and the widget report in one run.
Use the saved report to prepare a note or inline discussions.

```bash
status=0
cargo fallow --format codeclimate -o gl-code-quality.json --json-file saved.json || status=$?
if [ "$status" -gt 1 ]; then exit "$status"; fi
cargo fallow report --from saved.json --format pr-comment-gitlab -o note.md
cargo fallow report --from saved.json --format review-gitlab -o review.json
exit "$status"
```

The [review formats](output.md#comments-and-reviews) only write files or stdout.

## Variables

| Variable | Default | Meaning |
| --- | --- | --- |
| `CARGO_FALLOW_COMMAND` | empty | Empty or `combined` for all static analyses, or `dead-code`, `duplication`, `architecture` or `health`. The template does not run `mutation`, because it builds and runs the tests of each mutant. |
| `CARGO_FALLOW_ARGS` | empty | More flags for the command, split on white space. |
| `CARGO_FALLOW_REPORT_ONLY` | `false` | Pass `--report-only`: report findings without failing the job. |
| `CARGO_FALLOW_FINDINGS_GATE` | `true` | Enforce error-severity findings gates by default. Set `false` to pass `--no-findings-gate`. |
| `CARGO_FALLOW_FAIL_ON_FINDINGS` | `false` | Pass `--fail-on-findings`: promote warning-severity findings to gate failures. |
| `CARGO_FALLOW_CHANGED_SINCE` | empty | A ref for `--changed-since`. |
| `CARGO_FALLOW_AUTO_CHANGED_SINCE` | `true` | In a merge request pipeline without `CARGO_FALLOW_CHANGED_SINCE`, give `--changed-since` the merge request base. The code quality report always has the full scope: GitLab compares it with the report of the target branch. |
| `CARGO_FALLOW_COMMENT` | `false` | Post or update one merge request note. A clean run posts no first note. |
| `CARGO_FALLOW_COMMENT_KEY` | the command | The marker of the note. Give each job with a note its own key. |
| `CARGO_FALLOW_INSTALL` | `cargo` | `cargo` runs `cargo install cargo-fallow`. `path` uses the `cargo-fallow` on the `PATH`. |
| `CARGO_FALLOW_VERSION` | empty | The crates.io version for `cargo`. Empty means the newest version. The job reuses the cached binary only if its version matches the full version you give. |
| `CARGO_FALLOW_REF` | empty | The ref of the scripts to download. Give the ref of the include. A job with no vendored scripts and no ref stops with an error. |
| `CARGO_FALLOW_SCRIPTS_DIR` | `ci/scripts` | The folder of vendored scripts. |

The template sets `GIT_DEPTH: "0"`, because the changed-file scope needs the
base commit of the merge request. A job that sets its own `before_script`
replaces the install and the script download of the template, so it must do
them itself.

## Outputs

The job keeps three artifacts, also when it fails:

- `gl-code-quality-report.json`: the `--format codeclimate` report, which
  GitLab reads as the code quality report of the job.
- `cargo-fallow-results.json`: the `--format json` report. Its exit code is
  the verdict of the job.
- `cargo-fallow-report.md`: the `--format markdown` report, with
  `CARGO_FALLOW_COMMENT`.

## The merge request note

The note needs `GITLAB_TOKEN`, a project or personal access token with the
`api` scope, as a masked CI/CD variable. `CI_JOB_TOKEN` cannot write notes.
Without the token, or when an API call fails, the job gives a warning and
posts no note. The gates of the run decide the job, not the note. A hidden
marker, `<!-- cargo-fallow-comment:<key> -->`, names the note of each key.
Only a note of the user of the token counts, so a note of another user with the
marker does not stop the update. A
report over 900000 bytes is cut.

A clean run has no issue, exit code `0` and no gate that fails or warns. A
clean run posts no first note, so a clean merge request gets no note and no
notification. When a note of an earlier run exists, a clean run updates it, so
the note does not keep old findings. When the text of the note does not
change, the job does not update it.
