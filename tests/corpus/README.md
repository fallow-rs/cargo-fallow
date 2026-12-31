# Corpus regression check

`verdicts.json` holds the verdict of each finding of `cargo fallow` on
seven public workspaces at pinned commits. The weekly `Corpus` workflow runs
the check on each workspace and compares the finding ids with this file. A
finding without a verdict fails the job, so a false positive cannot come back
unseen.

The file judges the checks in `checks`: `deps`, `files`, `visibility` and
`boundaries`. Their findings are judgments about the code. The `size`,
`complexity` and `dupes` findings are measurements, so the file does not
judge them.

## Two runs for each workspace

Each corpus workspace publishes its libraries. In a default run, the API of
a library that a registry can publish is an entry point, so the
`unnecessary-public` and `dead-public` rules report almost nothing in it.
`scripts/corpus-run.sh` therefore checks each workspace two times:

| Run | Configuration | Result file | Verdicts |
| --- | --- | --- | --- |
| Default | The configuration of the workspace | `<workspace>.json` | `findings` |
| Internal | `public-crates = []`, so each library is internal | `<workspace>.internal.json` | `internal`, for each finding that the default run does not report |

For the internal run, the script adds the key in a new
`[workspace.metadata.fallow.visibility]` table at the end of the root
manifest, and restores the manifest after the run. It stops for a root
manifest with no `[workspace]` table or with a `[workspace.metadata.fallow]`
table. A finding that both runs report has one verdict, in `findings`.

## Verdicts

| Verdict | Meaning |
| --- | --- |
| `baseline` | The finding was in the first recorded run. Nobody checked this finding alone. Earlier corpus reviews of the visibility and dependency checks against hawk and cargo-shear found no false positive. |
| `true-positive` | A person checked the finding and found it correct. |
| `false-positive` | A person checked the finding and found it wrong. The job gives a note while the tool still reports it. |

## When the job fails

1. Download the `corpus-results` artifact, or run the check locally:

   ```bash
   cargo build --release --locked
   bash scripts/corpus-run.sh tests/corpus/verdicts.json ~/.cache/corpus "$PWD/target/release/cargo-fallow"
   node scripts/corpus-check.mjs --verdicts tests/corpus/verdicts.json --results ~/.cache/corpus/results
   ```

2. Check each new finding by hand in the source of the workspace.
3. Fix a false positive in the tool. Add a correct finding with
   `--write`, then change its verdict from `baseline` to `true-positive`.
   The error line names the run: a line with `(internal)` is a finding of
   the internal run, and its verdict goes in `internal`.

A finding that is gone gives a note and does not fail the job. `--write`
removes it from the file. A `true-positive` finding is the exception: when it
is gone, the job fails, and `--write` keeps its entry and exits 1. With the
same commit and toolchain, only a change of the tool can lose such a finding.
If the loss is correct, remove the entry by hand and give the reason in the
pull request.

## Precision of the security categories

`security-precision.json` records the verdicts of the `high` findings of
`cargo fallow security` on public projects. The `Corpus` workflow does not read
it. A unit test in `src/security/mod.rs` compares it with the categories that a
run without `--candidates` reports.

- `samples` gives the number of projects and the role of each sample. Nobody
  tuned a rule on a `held_out` project. After a change of a rule on a sample,
  its role is `tuning` and stays `tuning`.
  With `held_out_until`, the role `held_out` describes a measurement of the past.
  The verdicts measure the rule of that commit, which no finding of the sample
  influenced. The sample is no independent measurement of a later rule. A later
  rule can stand on it only when it reports a part of the same findings. A rule
  that reports more needs a new sample.
  `with_server_database_and_hash` is the number of projects that have a server,
  a database and a hash dependency.
- `rules` gives the verdicts of each category: `real`, `noise` and `unsure`. A
  finding is `real` when a maintainer can act on it without a second look.
  `earlier_run` gives the counts of the first run on the same sample, before a
  correction of the rule.
- `reviews` gives the number of independent reviews of the verdicts.
- `projects` gives the commit and the verdicts of each project with a finding.
  The `hardcoded-secret` row has no projects, because their code contains
  credentials.
- `with_candidates` gives the verdicts of all `high` findings of a run with
  `--candidates`, on its own sample. A default run reports a part of them. Where
  two reviews differ, the stricter verdict counts.

A category is on by default only with at least 10 judged findings on a
`held_out` sample, and with at least 90 percent of them real. After a change of
a default category, measure it again on new projects, and record the sample also
when it has no finding: `findings` in `samples` then has the count.
