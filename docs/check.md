# Combined analysis

Bare `cargo fallow` runs all static analyses and writes one combined report
with a health score.

```bash
cargo fallow
cargo fallow --format json --quiet
cargo fallow --manifest-path path/to/Cargo.toml
cargo fallow --report-only
cargo fallow --only-analyses dead-code,health
cargo fallow --skip-analyses duplication --format codeclimate > gl-code-quality.json
```

You can also run the binary directly: `cargo-fallow`.

The command runs four static analyses by default: `dead-code` (`deps`, `files`
and `visibility` in fast mode), `duplication`, `health` (`size` and
`complexity`) and `architecture` (`boundaries`), plus the `parse` check. It
reads `cargo metadata` and builds the module graph one time for all of them.
For the structure checks, it parses each source file one time. Each check has
its own gate.

The checks run in parallel threads. Each phase writes a start line to stderr,
and a second line with its time when it ends, for example
`Finding clones: 2.4 s`. In a CI log, these lines show which phase takes the
time. `--quiet` (`-q`) hides them.

Bare `cargo fallow` does not run `mutation` or `dead-code --precise`. Those
commands build and run tests or rust-analyzer, and they take minutes. Run them
as separate commands.

| Flag | Meaning |
| --- | --- |
| `--manifest-path <PATH>` | The `Cargo.toml` of the workspace. The default is the manifest that Cargo finds from the current directory. |
| `-f, --format human\|json\|sarif\|codeclimate\|compact\|markdown\|github-annotations\|github-summary\|badge` | The output format. The default is `human`. `badge` is an SVG badge with the health grade (see [Output formats](output.md#output-formats)). |
| `-q, --quiet` | Hide the progress lines on stderr. |
| `--only-analyses <ANALYSIS>,...` | Run only these analyses: `dead-code`, `duplication`, `health`, `architecture`, `test-integrity`. |
| `--skip-analyses <ANALYSIS>,...` | Do not run these analyses. |
| `--report-only` | Report findings and gate verdicts without failing the run. |
| `--no-findings-gate` | Disable findings gates while keeping explicit gates active. |
| `--fail-on-findings` | Promote warning-severity findings to enforced gate failures. |
| `--ci` | Preset equivalent to `--format sarif --fail-on-findings --quiet`. |
| `--fail-on-parse-error` | Enforce the `parse-error` gate. |
| `--changed-since <REF>`, `--base <REF>` | Report only findings in files changed since the fork point of `REF`, and enable the `file-growth` gate against `REF`. See [Changed files](adoption.md#changed-files). |
| `--staged` | Run the `file-growth` gate on staged `.rs` files, compared with HEAD. |
| `--save-baseline <PATH>`, `--baseline <PATH>`, `--no-baseline`, `--fail-on-stale-baseline` | Save findings, compare against a baseline, bypass a configured baseline, or fail on stale entries. See [Baselines](adoption.md#baselines). |
| `--package <NAME>`, `-p <NAME>` | Report only the findings of this workspace member. You can repeat the flag. See [Packages](adoption.md#packages). |
| `--locked`, `--offline`, `--frozen` | Give the flag to each `cargo metadata` call. Only `deps` resolves dependencies, so only that check can use the network. |
| `--file-scores` | Add `file_scores`. See [File scores and hotspots](#file-scores-and-hotspots). |
| `--hotspots` | Add `hotspots` and `hotspot_summary`. See [File scores and hotspots](#file-scores-and-hotspots). |
| `--since <DURATION>` | The git history window of `--hotspots`: `12m`, `90d`, `2w`, `1y` or a date such as `2025-06-01`. The default is `12m`. |
| `--min-commits <N>` | The least number of commits in the window for a hotspot. The default is 3. |
| `--save-snapshot [PATH]` | Save a health snapshot. See [Snapshots and trend](#snapshots-and-trend). |
| `--trend`, `--trend-from <PATH>` | Add `health_trend`: the change against a snapshot. |
| `--coverage <LCOV>`, `--coverage-root <PATH>` | Give each function a CRAP score from an LCOV file. Needs the `health` analysis. See [CRAP score](structure.md#crap-score). |
| `--preview` | Enable opt-in preview rules (such as `test-integrity`) at `warn` severity unless overridden in `[workspace.metadata.fallow.rules]`. See [Test integrity (preview)](test-integrity.md). |

The `deps` check resolves the dependencies with `cargo metadata`, so Cargo can
use the network. The command [restores `Cargo.lock`](dependencies.md) after
the check. If you mount `Cargo.lock` as a separate file, use `--locked`.
For a run without network access, use `--offline`. For a run that does not
resolve the dependencies, use `--skip-analyses dead-code` (or
`cargo fallow dead-code --skip-rules deps`).

When `deps` runs, all checks use the package IDs that Cargo selects.
Without `deps`, the graph uses the same rules as `api`, `dead-code --only-rules visibility`,
`architecture`, `tests` and `mutation` use on their own.
The package name must match. A path must lead to the member folder.
Without a path, the version requirement must permit the member version.
A Git dependency without a version can also use a prerelease.
These rules keep possible local patches. They can also include a member
when Cargo would select a compatible registry package.

Each check uses its configuration table under `[workspace.metadata.fallow]`
(`deps`, `files`, `visibility`, `boundaries`, `health` and `duplication`).
Without `--changed-since` (`--base`) or `--staged`, `size` has no old version
to compare with, so its `file-growth` gate is `skipped`. With one of them, the
gate runs and fails by default on growth. A growth finding depends on the old
version, so a run with `--staged` or `--changed-since` does not judge stale
baseline entries.

## Input files

Use regular UTF-8 files for these inputs. A symbolic link can point to a
regular file. For a [configured baseline](adoption.md#baselines), the target
must stay inside the workspace. The command exits 2 for a directory, a pipe,
a socket, a device or a file that exceeds its limit.

| Input | Maximum size |
| --- | ---: |
| `--baseline` or the `baseline` key | 64 MiB |
| `--trend-from` | 1 MiB |
| `--coverage` | 512 MiB |

The same limits apply to the individual checks. With `--trend`, the command
skips a snapshot that exceeds the limit and tries the next older file.

## Health score

The report has a health score for the Rust code. The score uses the model of
the health score in the JavaScript CLI. The score starts at 100, and each
penalty subtracts points. The result is rounded to one decimal and clamped to
the range 0 to 100. The whole number part of the score gives the grade: `A`
from 85, `B` from 70, `C` from 55, `D` from 40, and `F` below 40. The score is
for Rust code only, and it has `language: "rust"`. cargo-fallow does not
compute one score over Rust and another language.

| Penalty | Check | Input | Points | Cap |
| --- | --- | --- | --- | --- |
| `dead_public` | `visibility` | `dead-public` findings per `pub` item, in percent | percent x 0.2 | 15 |
| `complexity` | `complexity` | functions with cyclomatic complexity of 50 or more, in percent | percent x 4 | 20 |
| `unit_size` | `size` | functions over 60 lines, per 1000 functions | per mille x 0.2 | 10 |
| `unused_deps` | `deps` | `error` findings, per dependency entry of the members, in percent | percent x 0.5 | 25 |
| `boundary_violations` | `boundaries` | violations, per source file, in percent | percent x 0.5 | 25 |
| `duplication` | `duplication` | duplicated lines, in percent | percent - 5 | 10 |

The JavaScript CLI counts unused dependencies per 1000 files. A Rust
workspace has fewer and larger files. With the JavaScript rate, two unused
dependencies in 30 files give the full penalty. For that reason, the Rust
formula divides the unused dependencies by the declared dependencies.

Rust functions are longer than JavaScript functions, so the `unit_size`
weight is 0.2, not 0.5. [`docs/health-score.md`](health-score.md) has the
corpus data for this weight.

The code rounds each input, except the duplication percentage, to one decimal
before it applies the weight. It rounds each penalty again after the weight.
When a check did not run, it gives no penalty, and `penalties` has no key for
that check. The `metrics` object has the inputs.

Some code does not count:

- The function count of `size` leaves out the files in the `exclude` list of
  `size`. The function count of `complexity` leaves out the files in the
  `exclude` list of `complexity`.
- An `unused-workspace-dependency` finding does not count for `unused_deps`.
- The `pub` items of a crate in `exclude-crates` of `visibility`, and of a
  library whose items are an external API, do not count. Without
  `public-crates`, that is each library that a registry can publish.

`formula_version` is `2`. The maintainers increment it when they change a
weight, a cap or an input.

The score and the grade need all six checks. A run without one of them has no
`score` and no `grade`, for example a run with `--only-analyses dead-code`. In
that case, the `missing_checks` array names the checks that the run did not
include, in the order of `checks`. The human output then says
`Health (rust): no score.` The report still has the penalties of the checks
that ran. When no check with a penalty runs, for example with
`--only-analyses test-integrity`, the report has no `health` object.

## File scores and hotspots

`--file-scores` and `--hotspots` need the complexity check. A run that leaves
it out exits 2. The model is `fallow health` for JavaScript.

`file_scores` has one entry for each source file that the complexity check
measures, the least maintainable first. Each entry has `path`,
`maintainability_index`, `complexity_density` (the cyclomatic complexity of
all functions per line), `total_cyclomatic`, `total_cognitive`,
`function_count` and `lines`. A run with the visibility check adds
`dead_code_ratio`: the `dead-public` findings per `pub` item of the file. A run
with `--changed-since`, `--package`, a baseline, or a `kinds` list without
`dead-public` does not add it.

```text
maintainability_index = 100 - density x 30 x min(lines / 50, 1) - dead_code_ratio x 20
```

The index is clamped to 0..100. The JavaScript formula also has a fan-out
term. The Rust formula leaves it out.

`hotspots` ranks the files that are complex and change often, the riskiest
first. The run reads `git log --numstat` for the `--since` window, without
merge commits. For a date, `--since` requires a valid calendar date in
`YYYY-MM-DD` format. A commit of 90 days ago counts half, so `weighted_commits`
favors recent work. A file needs `--min-commits` commits and some complexity:
a file with no function is not a hotspot. The score is the weighted commits
times the complexity density, each divided by the largest value of the ranked
files, on a scale of 0 to 100. Each entry has `path`, `score`, `commits`,
`weighted_commits`, `lines_added`, `lines_deleted`, `complexity_density` and
`trend`. The trend compares the commits in the newer half of the `--since`
window with the commits in the older half: `accelerating` over 1.5 times,
`cooling` under 0.67 times, else `stable`. When the older half has no commit,
two or more commits in the newer half give `accelerating`, and one commit gives
`stable`. A month counts 30 days. A path can hold any character, because the run
reads the git log with NUL separators. `hotspot_summary` has `since`,
`min_commits`, `files_analyzed`, `files_excluded` and `shallow_clone`.

A shallow clone has a cut history, so the run gives a warning and no hotspot.
In GitHub Actions, use `fetch-depth: 0`.

## Snapshots and trend

`--save-snapshot` writes the health score, the grade, the penalties and the
issue count of the run to a JSON file with the `kind` `health-snapshot`.
Without a path, the file goes to `.fallow/snapshots/` in the workspace root,
named by the time of the run, for example `2026-11-04T06-30-59Z.json`. A
second run in the same second adds a suffix, so no file is replaced. A
relative path is relative to the current folder. The snapshot also records
the checks of the run and whether a scope (`--changed-since`, `--package` or
`--baseline`) kept part of the findings.

`--trend` compares the run with the newest snapshot in `.fallow/snapshots/`.
Only the file names that `--save-snapshot` gives count. A file that does not
read gives a warning, and the next older file counts.
`--trend-from <PATH>` compares it with one file. `health_trend` has
`compared_to` (the time, the commit, the score and the grade of the
snapshot), `snapshots_loaded`, `overall_direction` and `metrics`. Each metric
has `name` (`score`, a penalty name or `total_issues`), `previous`, `current`,
`delta`, `direction` and `unit`. A higher score is better. A lower penalty or
issue count is better. A change under 0.05 is `stable`. Without a snapshot,
the run gives a warning and no `health_trend`. When the snapshot has another
formula version, the trend compares only `total_issues`. `warnings` names
each difference between the runs: the formula version, the checks and the
scope. An invalid `--trend-from` file stops the run with exit code 2 before
the analysis. A run with `--trend` and
`--save-snapshot` reads the old snapshot first.

