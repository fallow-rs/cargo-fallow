# Output formats

This page describes the output of bare `cargo fallow` and the static analysis
subcommands. [Output](mutation-testing.md#output) describes the output of
`mutation`.

- `human`: the score, then the text of each check, then one gate block, on
  stdout. The progress lines go to stderr. Only the `parse-error` gate lists
  its files, because the findings name the files of the other gates. When a
  gate fails, the last lines name it. A `Failed:` line lists each enforced
  gate that fails, and a second line counts the gates that fail but are not
  enforced. A run with findings ends with a `Next:` line that names
  `cargo fallow explain` and, when an edit is automatic,
  `cargo fallow fix --dry-run`.
- `json`: the report on stdout. The report has `protocol_version` (1),
  `schema_version` (1), `version`, `kind`, `language`, `type_aware`,
  `workspace`, `checks`, `total_issues`, `health`, `findings`, `gate_outcomes`
  and `sections`. When
  `health.missing_checks` names a check, `health` has no `score` and no
  `grade`. When no check with a penalty runs, the report has no `health`.
  `sections` has the JSON report of each check that ran, except `parse`, keyed
  by check name. Each section is the same as the output of the command with the
  same name. `findings` has the findings of all checks in one shape: `id`,
  `check`, `rule`, `severity`, `message`, `location`, `related_locations` and
  `actions`. A finding with no other place has no `related_locations`.
- `sarif`: a SARIF 2.1.0 log on stdout, with one run. The results, the rules
  and the gate notifications come from the SARIF log of each check, plus the
  `stale-baseline` gate notification when a baseline has stale entries.
  Each `uri` is percent-encoded.
- `codeclimate`: a JSON array with one CodeClimate issue for each finding, for
  the code quality report of GitLab. Each command that reports findings has this
  format. The [GitLab CI template](gitlab.md) writes it for the merge request
  widget.
- `compact`: one line for each finding, `path:line:col: rule: message`, for
  grep and for agents. A finding with no column has `path:line: rule: message`,
  and a finding with no line has `path: rule: message`. A line break in a
  message becomes a space. A run with no finding writes nothing. The format
  does not escape paths. When a path has a `:`, the place of the finding is
  ambiguous.
- `markdown`: a document for a pull request body or a job summary. It has a
  title with the issue count, the scope and health lines, a table of the
  gates, and one table for each check that ran. A table shows at most 50
  findings, and a line under the table gives the count of the other findings.
  The output adds no more table rows when the next row makes the document
  larger than 60000 bytes. This limit is under the size limit of a GitHub
  comment. Outside a code span, the output
  escapes each character that has a meaning in markdown or HTML. The parse
  gate has a table only when a file does not parse.

- `github-annotations`: GitHub workflow commands, with one annotation for each
  SARIF result. The output has at most 50 annotations, with the errors first.
  When the run has more results, a notice after the list gives the count.
  Each path is relative to the repository root
  (`git rev-parse --show-prefix` of the workspace root), so GitHub can find the
  file. An error of the run is an `::error` command on stdout.
- `github-summary`: a GitHub job summary in markdown. It has the issue count
  and the exit code, a gate table with the observed values, and a table of at
  most 50 findings. Append it to `$GITHUB_STEP_SUMMARY`.

- `badge`: a flat SVG badge with the health grade on stdout, for example
  `fallow rust: A (92)`. The number is the whole part of the score. Bare
  `cargo fallow` has this format. A run with no health score gives a grey
  `no score` badge, for example `--only-analyses dead-code` or a scoped run.
  The run exits 0 also when a gate fails, so a job can upload the badge. When
  another command gets `--format badge`, it exits 2 before it runs. The badge
  has the shape and the colors of the fallow badge for JavaScript.

- `pr-comment-github`, `pr-comment-gitlab`, `review-github` and
  `review-gitlab`: a pull request comment or a review. See
  [Comments and reviews](#comments-and-reviews).

```bash
cargo fallow --format github-annotations --quiet
cargo fallow --format github-summary --quiet >> "$GITHUB_STEP_SUMMARY"
```

```bash
cargo fallow --format badge --quiet > fallow-badge.svg
```

## Save and reuse a report

Bare `cargo fallow`, `dead-code`, `health`, `architecture`, `duplication`,
`api`, `audit`, `security`, `flags`, `mutation` and `report` accept these output
options. `audit` does not accept `--lean`, and its `--brief` and `--decisions`
do not accept `--sarif-file` or `--summary`. `report`, `viz`, lookup commands,
and `similar-code` do not accept `--summary`.

| Option | Effect |
| --- | --- |
| `--json-file <PATH>` | Write the full JSON report as an additional file. |
| `--sarif-file <PATH>` | Write the SARIF log as an additional file. |
| `-o <PATH>`, `--output-file <PATH>` | Write the primary output to a file instead of stdout. Errors keep their usual destination. |
| `--pretty` | Indent JSON. Full reports already have indentation. |
| `--lean` | With `--format json`, write compact JSON with `profile: "lean"`. Add `--pretty` for indentation. |
| `--summary` | Show only counts and gate outcomes without individual findings. Works with `human` and `json` (`profile: "summary"`). |

Use separate file names in existing folders. An output file cannot replace an
input of the run. A path to a `Cargo.toml`, a `Cargo.lock`, an `.rs` file or the
configured baseline gives exit code 2, also through a link. The same rule applies
to `--save-snapshot`, `tests map --out` and `--save-baseline`, but
`--save-baseline` can replace the configured baseline. `report` checks the
workspace of the current directory and of each output file. Without a workspace
that Cargo can read, it checks only the file names and its own inputs. Relative
file names start at the current directory. Each analysis writes the files even if a gate fails.
The progress lines stay on stderr. Trace and inspection modes and
`mutation --from-report` do not accept these options.

```bash
status=0
cargo fallow --format json --lean --json-file saved.json --sarif-file results.sarif || status=$?
if [ "$status" -gt 1 ]; then exit "$status"; fi
cargo fallow report --from saved.json --format markdown -o summary.md
cargo fallow report --from saved.json --format sarif
cargo fallow report --from saved.json --format github-summary >> "$GITHUB_STEP_SUMMARY"
exit "$status"
```

`report --from` reads a full JSON analysis report with the `render` field.
It needs no manifest, source files, Git history or Cargo process.
It accepts all analysis formats except `badge`. The default `human` view
lists the findings, scope, score and gates. A successful render exits 0.
The summary preserves the exit code of the analysis.
An invalid report or a file error gives exit code 2.
Each input must be a regular UTF-8 file of at most 128 MiB.

An `audit` report has no `render` field, so `report --from` does not read it.
The `render` field stores rule descriptions, notifications, scope notes and
the repository path prefix. A single check also stores its shared findings
there. The `category` and `impact` fields preserve the CodeClimate values.
The lean profile keeps the gates and shared findings. It omits sections,
actions, CodeClimate fields and render data. It keeps at most ten rows in
each of `hotspots` and `file_scores`. Use the full file for `report --from`.

### Comments and reviews

- `pr-comment-github` and `pr-comment-gitlab` write Markdown with the marker
  `<!-- fallow-id: fallow-results -->` for updates to an existing comment.
- `review-github` and `review-gitlab` write a JSON review
  (`meta.schema` is `fallow-review-envelope/v3`). It has a summary, inline
  comments and stable fingerprints. Findings on the same line share a comment.
  The review includes up to 50 locations. GitHub uses `event: "COMMENT"`
  and the right side of the diff. GitLab uses text positions.
  The caller supplies the GitLab commit IDs and selects lines in the diff.

[`audit`](audit.md#output) writes its own form of these formats. Its marker is
`<!-- fallow-id: cargo-fallow-audit -->`, and its review has comments only on the
lines that the change adds.

These formats do not post comments. Use `--mutation-report` on `report` to
add the mutation score, counts and gate to a comment, review or
`github-summary`. The static report supplies the issue count and locations.

```bash
status=0
cargo fallow mutation --json-file mutants.json || status=$?
if [ "$status" -gt 1 ]; then exit "$status"; fi
cargo fallow report --from saved.json --mutation-report mutants.json --format pr-comment-github
cargo fallow report --from saved.json --format review-gitlab --pretty -o review.json
exit "$status"
```

## Workspace map

```bash
cargo fallow viz -o map.html
```

Open the file in a browser. Filter by module name or file path.
Select a module to see its imports and the modules that import it.
Select a neighbor to follow that dependency. The map uses the resolved
imports of [trace](trace.md) and the [hotspot scores](check.md#file-scores-and-hotspots)
of the last 12 months. A dot marks a module without a ranked file.
The map works without Git history, but then has no scores.
The HTML file includes the data, style and script. Without `-o`, the
command writes HTML to stdout.

## CI formats

The annotations have the same text as the output of the jq filter in the
GitHub Action, so a workflow without the action gets the same annotations.
`github-summary` and the jq filter escape the same markdown and HTML
characters outside code spans; the jq filter turns unpaired or double backticks
into quotes. When the run has an error,
`github-annotations` writes an `::error` command, and `github-summary` writes
a short summary.

Each analysis, `security` and `flags` support `compact`, `markdown`,
`github-annotations`, `github-summary` and the comment and review formats. The
other commands do not have them. `inspect`, `guard`, `trace`, `--trace`, `mutation --inspect` and
`mutation --from-report` have only
`human` and `json`, and exit 2 with another format. A `mutants --list` run has
no findings, so these formats show no mutant.

A finding `id` and a CodeClimate `fingerprint` have the same value. The value
is 16 hex digits of an FNV-1a hash of the check, the rule and the identity of
the finding. The identity uses names, for example the dependency key, or the
package, the crate, the file and the item path. Where a file can have more findings of one kind, it
also uses the code of the finding, for example the function around a call and
the text of the call. It never uses a line number.

- A line move, a change of only spaces, line breaks or comments, and a new
  finding above an old one do not change an id.
- A change of the code that the identity uses gives a new id. Examples are
  another argument of a call, or another name for the function or the file.
- When nothing tells two findings apart, for example two equal calls in one
  function, the first one has the plain id. Each later one also has its number
  among the equal findings in the id. A new equal call then adds one id and does
  not change the others.
- Two items of a file with one path and opposite `cfg` conditions also have a number in the
  id of a visibility finding. The number counts the items and not the findings. A
  new item after the first one does not change its id.

An id is a hash with no secret key, so a person who knows the code can guess and
check the text behind it. The ids go to reports and to review comments. For this
reason, the identity leaves out the contents of the strings in the code. These
ids are the exceptions:

- The id of a boundary finding uses the strings of the call, because often only a
  string tells two calls apart, for example `println!("a")` and `println!("b")`.
  Do not put a secret in a call that a boundary rule denies.
- The fingerprint of a clone group is a hash of its tokens. To leave out the
  strings, set `ignore-string-values = true` in
  `[workspace.metadata.fallow.duplication]`.
- The id of a mutant uses the text of the mutant.
- A `cfg` condition keeps its strings, for example `feature = "std"`.

The gates of `check` are the gates of the checks that ran: `parse-error`,
`error-severity-findings` (deps), `unused-files` (files),
`visibility-findings`, `boundary-violations`, `file-growth` (size),
`health-findings` (complexity), `duplication-findings`,
`duplication-threshold` (dupes), `health-coverage-gaps` (`health
--coverage-gaps`) and `test-integrity-findings` (preview
`test-integrity`). `security` has the `security-findings` gate, and `flags`
has the `flag-findings` gate. The gates `parse-error`,
`error-severity-findings`, `health-findings`, `duplication-findings`,
`duplication-threshold` and `stale-baseline` have the same name as a gate of
the JavaScript CLI. The gates `unused-files`, `visibility-findings`,
`boundary-violations` and `file-growth` exist only in `cargo fallow`. A run
with a baseline also has the `stale-baseline` gate. The run fails when the
`status` of a gate is `fail` and its `enforced` value is `true`.

`audit` has two gates: `audit-verdict` and `parse-error`.

Each finding counts for the gate of its own check. `error-severity-findings`
is the gate of `deps`, so it counts the `error` findings of `deps` only. For
example, a `code-duplication` finding with the `error` severity counts for
`duplication-findings`, and a `complexity` finding counts for
`health-findings`. Thus `error-severity-findings` can pass with `observed: 0`
while the report has `error` findings of other checks.

cargo-fallow parses each target root file on a separate thread. The stack
size of that thread comes from the nesting depth of the file, so deep nesting
does not crash the run. When a file nests too deep to parse, the file counts
for the `parse-error` gate with `reason: "nesting-too-deep"`.

A target root file that is not valid UTF-8 text is not a parse error.
cargo-fallow writes a warning to stderr, and the `parse-error` gate does not
include the file. `--quiet` does not hide the warning.

With `--format json`, cargo-fallow writes an error to stdout as an error
document:

```json
{
  "protocol_version": 1,
  "schema_version": 1,
  "type_aware": { "enabled": false, "version": null },
  "error": true,
  "message": "the manifest `no-such/Cargo.toml` does not exist",
  "exit_code": 2,
  "code": "CARGO_FALLOW_MANIFEST_NOT_FOUND",
  "help": "Pass the path to a Cargo.toml file with --manifest-path."
}
```

With `--format github-annotations` or `--format github-summary`, it writes the
error command or summary to stdout and the message to stderr. In the other
formats, it writes the error to stderr.

## JSON Schema

[`docs/output-schema.json`](output-schema.json) is the JSON Schema
(draft 2020-12) of each JSON document that cargo-fallow writes.
`cargo fallow schema` prints the same schema.

- Each `document-<name>` definition describes one document. There is one for
  each report (`combined`, `dead-code`, `health`, `deps`, `fix`, `visibility`,
  `files`, `architecture`, `size`, `complexity`, `duplication`, `api`,
  `mutation`, `explain` and `init`). The schema also defines these documents.
  - [`audit`](audit.md) uses `audit`. `audit --brief` uses `audit-brief`,
    `audit --decisions` uses `decision-surface`, and the review formats use
    `review-envelope`.
  - `document-lean` describes compact JSON with `--lean`.
  - `document-summary` describes counts-only JSON with `--summary`.
  - [File and symbol lookups](lookup.md) use `inspect` and `guard`.
  - [Traces](trace.md) use `path-trace`, `visibility-trace`, `deps-trace` and
    `duplication-trace`.
  - `mutation --inspect` uses `mutation-inspect`.
  - `tests map` and `tests select` use `tests-map` and `tests-select`.
  - The baseline file uses `baseline`. A snapshot from `--save-snapshot`
    uses `health-snapshot`.
  - `setup hooks install` and `setup hooks uninstall` use `hooks`.
    `setup hooks status` uses `hooks-status`.
  - `setup agent install` and `setup agent uninstall` use `agent`.
    `setup agent status` uses `agent-status`.
  - `doctor` uses `doctor`.
  - `similar-code` uses `similar-code`.
  - The error document uses `error`.
- Each report, also the error document, has the same header as a report of
  fallow. The baseline file and the snapshot have only `schema_version`,
  because they are input for a later run.
  - `protocol_version` is 1. The MCP server of fallow refuses a report without
    it.
  - `schema_version` is 1.
  - `type_aware` is `{ "enabled": false, "version": null }`, except in a report
    of `visibility --precise`. When rust-analyzer decided a candidate,
    `enabled` is `true`, and `version` is the version of its `ra_ap_*` crates.
- When a change removes a field or changes the type of a field, the
  maintainers increment the `schema_version` of that report.
- The CLI embeds the schema definitions to keep the binary small.
  A test derives the definitions from the Rust report types.
  It checks the embedded definitions and the published schema.
  A separate test checks the exact output of `cargo fallow schema`.

After a change to a report type, update the schema and check the CLI output.

```bash
CARGO_FALLOW_UPDATE_SCHEMA=1 cargo test --locked --lib the_embedded_definitions_match_the_report_types
cargo test --locked --test schema
```

## Explain a rule

`cargo fallow explain <rule>` prints the meaning of a rule, an example and the
fix. An agent can use it to read about a rule without a documentation site.

```bash
cargo fallow explain unused-dependency
cargo fallow explain dead-public --format json
cargo fallow --format json --explain
```

- With `--format json`, the output has the report header, `rule`, `check`, `severity`,
  `meaning`, `example`, `fix` and `docs`. A `_` and a `-` in the rule name are
  equal.
- For an unknown rule, the command exits 2, and the help text of the error
  lists all rules.
- `--explain` on `check` and on each static command adds `_meta` to the JSON
  report. `_meta.rules` has the explanation of each rule that has a finding,
  keyed by the rule of the finding. The rule of a `boundaries` finding is the
  rule name from the configuration, and its value in `_meta.rules` is the
  `boundaries` explanation. `_meta.docs` has the documentation address.
- Only the JSON format has `_meta`. `mutants` has no `--explain` flag.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | No enforced gate failed. |
| `1` | An enforced gate failed (by default, any error-severity finding or surviving mutant; with `--fail-on-findings`, warnings too; with `--fail-on-timeout` or `--fail-on-no-coverage`, a mutant with that result). |
| `2` | The input was not valid, or the run could not complete. |

All commands use these exit codes and the same error document.
