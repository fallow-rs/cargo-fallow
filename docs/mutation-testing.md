# Mutation testing

`cargo fallow mutation` makes small changes (mutants) in the source of one
package, runs the tests against each mutant, and reports the mutants that no test
detects. The command needs `cargo-nextest`. It does not change your checkout,
because it makes each change in a copy. Survivors fail the run with exit code 1
by default (pass `--report-only` or `--no-findings-gate` to report without
failing).

```bash
cargo fallow mutation --package my-crate
cargo fallow mutation --in-diff main --format sarif --quiet
cargo fallow mutation --tier schema --format json --quiet
cargo fallow mutation --max-mutants 200 --time-budget 3600
cargo fallow mutation --inspect 04658712a47ab204
cargo fallow mutation --package my-crate --list --format json
```

| Flag | Meaning |
| --- | --- |
| `--manifest-path <PATH>` | The `Cargo.toml` of the workspace or the package. |
| `--package <NAME>` | The package to mutate. In a workspace with one package, you can omit this flag. |
| `--target-cache <PATH>` | A dedicated Cargo target folder to reuse dependency builds across runs. See [Target cache](#target-cache). |
| `--work-dir <PATH>` | A new folder for the copies and the build output. It stays after the run. Without this flag, the command uses the temporary folder of the system. Both must be outside the workspace or under its `target` folder. |
| `--in-diff <REF>` | Run only the mutants on changed lines. See [Changed code](#changed-code). |
| `--file <PATH>` | Mutate only the code in this file or folder. Give the path from the workspace root. You can repeat the flag. A value that matches no file is an error. |
| `--exclude <ID>` | Run no mutant with this id, and give it the status `excluded`. You can repeat the flag. See [Exclude](#exclude). |
| `--verdicts <PATH>` | Apply a JSON verdict document to dismiss equivalent or ignored mutants. See [Verdicts](#verdicts). |
| `--test-workspace` | Run each mutant that the package tests do not detect against the tests of each workspace member. |
| `--format <FORMAT>` | See [Output formats and files](output.md#save-and-reuse-a-report). The default is `human`. `--inspect` supports only `human` and `json`. |
| `--quiet` | Hide the progress lines on stderr. |
| `--locked`, `--offline`, `--frozen` | Give the flag to each cargo call: the `cargo metadata` call that reads the workspace, and each build, test run and `cargo metadata` call in the copies. A new lock file of a copy gets only `--offline`. With `--offline` or `--frozen`, each such call also sets `CARGO_NET_OFFLINE=true`, so a test that starts cargo does not use the network. |
| `--jobs <N>` | Set the limit for each group of parallel jobs. The command can run up to `N` tests and `N` profile conversions at once. |
| `--max-mutants <N>` | Run at most this many mutants. The other mutants keep the status `pending`. |
| `--timeout <SECONDS>` | The time limit of each mutant run. |
| `--memory-limit <MIB>` | Kill a test process when its memory footprint is more than this value. The default is 4096. |
| `--report-only`, `--no-findings-gate`, `--fail-on-findings`, `--ci` | Control gate enforcement. By default, surviving mutants exit 1. See [Gate](#gate). |
| `--fail-on-timeout` | Exit 1 when a mutant gets the status `timeout`. See [Gate](#gate). |
| `--fail-on-no-coverage` | Exit 1 when no test executes a mutant. See [Gate](#gate). |
| `--allow-no-coverage <ID>` | With `--fail-on-no-coverage`: accept that no test executes the mutant with this id. You can repeat the flag. See [Gate](#gate). |
| `--inspect <ID>` | Show one mutant and its tests. See [Inspect](#inspect). |
| `--no-build` | With `--inspect`, read the coverage map only from the cache. The command compiles nothing and runs no test. |
| `--list`, `--plan` | List the mutants, and do not run them. See [List](#list). |
| `--skipped` | With `--list`: also list the mutants that a run leaves out. See [Skipped mutants](#skipped-mutants). |
| `--typecheck[=survivors\|all]` | Compile mutants alone with `cargo check`. See [Type check](#type-check). |
| `--kill-matrix` | Run each selected test of each mutant to its end, and add the kill matrix to the report. See [Kill matrix](#kill-matrix). |
| `--keep <TEST>` | With `--kill-matrix` or `--from-report`: keep each test whose name contains this value in the removal proposal. You can repeat the flag. See [Removal proposal](#removal-proposal). |
| `--weight count\|time` | With `--kill-matrix` or `--from-report`: what the removal proposal weighs. See [Removal proposal](#removal-proposal). |
| `--from-report <PATH>` | Read the JSON report of a `--kill-matrix` run, and make its removal proposal again. Also accepts `--verdicts`. The command runs no test. See [Saved report](#saved-report). |
| `tasks` | Extract an ordered list of open survivor and uncovered tasks from a saved JSON report without compiling or running tests. See [Tasks](#tasks). |
| `recheck` | Run only targeted mutant ids from a saved JSON report and merge the new results back into the report. See [Recheck](#recheck). |
| `compare` | Compare `--base <PATH>` and `--head <PATH>` saved JSON reports for new survivors, killed survivors, and score delta. See [Compare](#compare). |

`cargo fallow mutation --help` lists the other flags.

## Output

The `human` format starts with a short summary. After the summary come the
survivors, the flaky mutants and the runtime errors, grouped by file. The output
has no colors.

```text
cargo fallow mutation: my-crate 0.1.0
6 mutants, score 50.0%: 2 killed, 2 survived, 2 no coverage
test selection: 1 tests in the map, 0 with no data, 6 test runs, 0 doctest runs

Survived (2)
  src/a.rs
    :8:5 relational-operator `a == 2` -> `!=` [3f6c1d2a9b804e57]
  src/b.rs
    :8:5 relational-operator `a == 2` -> `!=` [a17e40c2d95b3f68]

Gates:
  surviving-mutants: fail (2 files)

Inspect a mutant: cargo fallow mutation --inspect <id>
```

The JSON report has these top-level fields: `protocol_version`,
`schema_version`, `version` (the cargo-fallow version), `kind` (`mutation`),
`language` (`rust`), `type_aware`, `package`,
`package_version`, `total_issues` (the number of survivors), `summary`,
`gate_outcomes`, `in_diff` (only with `--in-diff`), `stopped_by` (why the run
stopped early, else `null`), `elapsed_ms` and `mutants`. Each part of the run also
has a field: `baseline`, `schema`, `rebuild`, `gaps`, `selection`,
`workspace_tests` and `guard`. With `--kill-matrix`, the report also has
`kill_matrix`. See [Kill matrix](#kill-matrix).

`mutants` has one object for each mutant, sorted by tier, file, line and column.
These fields describe a mutant:

| Member | Meaning |
| --- | --- |
| `id` | The stable id: 16 hexadecimal digits. An edit of other code does not change it. |
| `file`, `line`, `column` | The position. The path is relative to the workspace root. The line and the column start at 1, and the column counts bytes. |
| `item` | The items around the mutant in its file, outermost first: inline modules, traits, impl blocks and functions. For example, `impl Clock for Fake/fn now` or `impl Fake/fn new`. Empty for a mutant outside these items. |
| `operator` | The operator name. |
| `original`, `replacement` | The start of the original text, and the replacement. |
| `tier` | `schema` or `rebuild`. |
| `status` | See [Status](#status). |
| `killers` | Only with `--kill-matrix`: each test that kills the mutant. See [Kill matrix](#kill-matrix). |
| `tests_run`, `doctests_run` | The number of tests that gave a result, over all runs. |
| `duration_ms` | The wall time of the runs. |
| `accepted` | Only when true: no test executes the mutant, and `--allow-no-coverage` names it. |
| `actions` | The next steps. |

cargo-fallow does not write tests or change your code. Each action is
therefore a read-only command, and `auto_fixable` is always `false`. A `survived`,
`no_coverage` or `flaky` mutant has one `inspect-mutant` action. For the other
mutants, `actions` is an empty array.

The SARIF log has one result for each survivor, on the line of the survivor. The
`mutantId` partial fingerprint contains the mutant id. The results have no column.
The report counts a column in bytes, but SARIF counts it in UTF-16 code units.

In the shared finding shape, each surviving mutant has the rule
`surviving-mutant` and the `error` severity, because it counts for the
survivor gate.

## Gate

`gate_outcomes` always has `surviving-mutants`. In this gate, `observed` is the
number of survivors, and `files` lists each file with its count.

| `status` | Meaning |
| --- | --- |
| `fail` | A mutant survived. The exit code is 1 by default (0 with `--report-only` or `--no-findings-gate`). |
| `pass` | No mutant survived, and each mutant has a result. |
| `warn` | No mutant survived, but a mutant is `pending` or has `runtime_error`. |
| `skipped` | The run used `--no-run` or `--list`, so no mutant ran. |

Only a `survived` mutant fails this gate. A mutant that no test executes gets
`no_coverage`, and that status does not fail this gate. `summary.no_coverage`
gives the number of these mutants.

If `--time-budget` or `--max-mutants` leaves mutants `pending` and none
survived, the gate reports `warn`. The command exits 0 because you set the
limit, unless another enforced gate failed. A survivor still gives `fail`.

A low-memory stop causes exit code 2 when an enforced gate reports `warn` and
no enforced gate failed. The command keeps the journal after each stop.
See [Cache and journal](#cache-and-journal).

Two more gates are in the report only when you set their flags. They have the same
fields and the same `status` values. `--no-findings-gate` keeps them enforced, and
`--report-only` does not. The `human` format lists the mutants that fail them.
The `sarif`, `markdown` and `github-summary` formats name only the failed gate.
The `compact`, `codeclimate` and `github-annotations` formats show only survivors,
so read the exit code.

| Gate | Flag | What it counts |
| --- | --- | --- |
| `timed-out-mutants` | `--fail-on-timeout` | The mutants with the status `timeout`. |
| `uncovered-mutants` | `--fail-on-no-coverage` | The mutants with the status `no_coverage` that no `--allow-no-coverage` names. |

A `timeout` counts as detected in the score, so the `surviving-mutants` gate does
not count it. `no_coverage` also includes a mutant that no build compiles, for
example under a `cfg` that is off. It also includes a mutant that only passing
doctests can execute. `reason` says which.

`--allow-no-coverage <ID>` accepts a mutant that has no test for a good reason, for
example code for another operating system:

```bash
cargo fallow mutation --package my-crate --fail-on-no-coverage --allow-no-coverage 04658712a47ab204
```

- The mutant keeps the status `no_coverage`, and it has `accepted: true` in the
  JSON report.
- When a test executes the mutant, the mutant runs, and it can survive.
  `--exclude` never runs the mutant.
- An id that names no mutant of the run has no effect.

## Exclude

No test can detect some mutants. For example, a `<` and a `<=` that compare two
`Instant` values give different results only when the two values are equal.
Each run gives such a mutant the status `survived`, so the default gate
fails each run. A new survivor is then difficult to see. `--exclude <ID>` takes
the id of such a mutant, and you can repeat the flag:

```bash
cargo fallow mutation --package my-crate --exclude 3f6c1d2a9b804e57
```

- No test runs with the mutant, but the schema build still compiles it.
- The mutant gets the status `excluded`, a `reason`, and no action.
  `summary.excluded` gives the number of these mutants.
- No gate counts an excluded mutant, and the score does not include it. Thus,
  the `surviving-mutants` gate passes when `--exclude` names each survivor.
- `--list` also takes the flag, so the list shows the status that a run gives.
- With `--kill-matrix`, an excluded mutant marks only its selected tests as
  inconclusive when the coverage map selects a subset. The matrix stays complete
  when no other condition makes it incomplete. See
  [Inconclusive tests](#inconclusive-tests).
- An id that names no mutant of the run changes nothing. Uppercase hexadecimal
  digits become lowercase. A value that is not 16 hexadecimal digits is a usage
  error.

The id does not include the line, so an edit in another part of the file
usually does not change it. These edits give a new id:

- An edit of the text of the mutant.
- A new name of the file, or of an item around the mutant: a module, a trait,
  an impl block or a function.
- The same text added before the mutant in the same function.

To find an id that names no mutant now, use `--list`. In the list, `file` and
`item` show where each mutant is, so a script can find the current ids of a
function for `--exclude`. An edit in another part of the function can let a
test detect the mutant, and the id stays the same.
Therefore, examine each exclusion again when the code changes.

## Verdicts

Use `--verdicts <PATH>` to dismiss `survived` or `no_coverage` mutants that
cannot change observable behavior or do not need a test. The flag works on
`mutation`, `--from-report`, `mutation tasks`, `mutation recheck`, and
`mutation compare`.

```json
{
  "schema_version": 1,
  "verdicts": [
    {
      "id": "3f6c1d2a9b804e57",
      "verdict": "equivalent",
      "reason": "guard only skips a redundant allocation"
    }
  ]
}
```

- `schema_version` must equal `1`.
- Each `id` must be 16 hexadecimal digits. Duplicate ids fail with exit code 2.
- `verdict` must be `equivalent` or `ignore`.
- `reason` must be a non-empty string.
- Unknown JSON fields and symlinks that escape the workspace root fail with
  exit code 2.
- A matching `survived` or `no_coverage` mutant gets status `excluded`, a
  `verdict` object (`kind` and `reason`), and a `reason` starting with
  `verdict (<kind>):`. It does not fail the survivor gate.

## Tasks

`cargo fallow mutation tasks` reads a saved JSON report and emits an ordered
task list for open `survived` and `no_coverage` mutants. It compiles nothing
and runs no tests.

```bash
cargo fallow mutation tasks --from-report report.json --format json --quiet
cargo fallow mutation tasks --from-report report.json --verdicts verdicts.json --limit 10
cargo fallow mutation tasks --from-report report.json --file src/lib.rs --include-no-coverage=false
```

- Output uses `kind: "mutation-tasks"` and `language: "rust"`.
- Tasks sort deterministically by `file`, `line`, `column`, and `id`.
- `--limit` must be at least 1. Each `--file` value must be a workspace-relative
  path that matches at least one file in the saved report.
- Each task includes `covering_tests` (when recorded in the report) and a
  shell-safe `recheck_command` for `cargo fallow mutation recheck`.

## Recheck

`cargo fallow mutation recheck` runs only the targeted mutant ids from a saved
JSON report and merges the new outcomes into that report.

```bash
cargo fallow mutation recheck --from-report report.json --id 3f6c1d2a9b804e57 --write-report report.json
cargo fallow mutation recheck --from-report report.json --verdicts verdicts.json --format json --quiet
```

- Pass `--id <ID>` one or more times to recheck specific mutants. Omit `--id`
  to recheck every open `survived` and `no_coverage` mutant.
- An unknown id, a deleted source file, or a stale mutant id that no longer
  exists in current source fails with exit code 2 without modifying output files.
- If a recheck stops early because of memory or time limits, it exits 2 without
  merging `pending` rows or overwriting output files.
- Untouched mutants keep their saved results. Summary counts, score, and
  `gate_outcomes` recompute across the merged list, and stale `kill_matrix`
  data is removed when mutants are rechecked.
- `--write-report <PATH>` and `--json-file <PATH>` write the merged JSON report
  atomically. Both refuse workspace source files, manifests, and the
  `--verdicts` input file.

## Compare

`cargo fallow mutation compare` compares two saved mutation JSON reports by
stable mutant id. It compiles nothing and runs no tests.

```bash
cargo fallow mutation compare --base base.json --head head.json --format json --quiet
cargo fallow mutation compare --base base.json --head head.json --verdicts verdicts.json --min-score-delta -1.0
```

- Output uses `kind: "mutation-compare"` and `language: "rust"`.
- The report lists `new_survivors`, `killed_survivors`, `new_no_coverage`,
  `base_score`, `head_score`, and `score_delta`.
- The `mutation-regression` gate fails (exit code 1) when `new_survivors` is
  non-empty, when `score_delta` drops below `--min-score-delta`, or when
  `--min-score-delta` is set and the head report loses its score or is
  incomplete. Pass `--fail-on-regression` to keep the gate enforced with
  `--no-findings-gate`, or `--report-only` to exit 0.

## Changed code

`--in-diff <REF>` runs only the mutants on a changed line:

- The base is the fork point of the ref and `HEAD` (`git merge-base`). A later
  commit on the ref does not count.
- The diff compares the base with the working tree, so an uncommitted edit counts.
  Each line of an untracked file counts as changed, unless git ignores the file.
- The command selects a mutant when a line of its text changed. For a mutant that
  replaces a function body, a changed line in that body is sufficient.
- A deletion alone selects no mutant, because no line of the new text changed.
- The `in_diff` field has `ref`, `base`, `changed_files` and `mutants_outside`.
- When no mutant is on a changed line, the command builds nothing and exits 0.
- When git cannot resolve the ref, the command exits 2. This also occurs outside a
  repository, and in a shallow clone with no fork point. The command does not
  switch to another scope.

With `--in-diff`, the score applies only to the changed code.

## Inspect

`--inspect <ID>` shows one mutant and the tests that execute it. The command runs
no mutant. In a workspace with more than one package, you do not need
`--package`, because cargo-fallow finds the package from the id.

```text
mutant 3f6c1d2a9b804e57
  src/a.rs:8:5
  operator: relational-operator
  tier: schema

Change
  -     a == 2
  +     a != 2

Tests (coverage map read from the cache)
  my-crate::my_crate$tests::check_works

Doctests have no coverage data. A run has them when no other test fails.
```

The command reads the coverage map of the last run. When the source changed or
the cache has no map, the command builds the map first. To do this, it compiles a
copy with coverage and runs the tests with no mutant, under the memory guard. The
next run uses this map again. This build needs the LLVM tools. In the JSON form,
`kind` is `mutation-inspect`, and the report has the fields `mutant` and `coverage`.
`coverage.state` has one of these values:

| `state` | Meaning |
| --- | --- |
| `covered` | `tests` lists the tests that execute a line of the mutant. |
| `not_covered` | The map has data on the lines, but no test executes them. |
| `no_line_data` | The map has no data on the lines, so a run of the mutant includes each test. |
| `constant_context` | The compiler can evaluate this code, so a run of the mutant includes each test. |

`coverage.tests_without_data` lists the tests with no usable coverage data. A run
includes these tests for each mutant. The report has no status, because the
command does not read an old result. For an unknown id, the command exits 2. The
id of a mutant changes when the text of the mutated code changes.

`--no-build` reads the map only from the cache, so the command compiles nothing
and runs no test. Use this flag when the caller must not start a build. When the
cache has no map for this source, the command exits 2 with the code
`CARGO_FALLOW_NO_CACHED_MAP`. The `help` field gives the `--inspect` command that
builds the map. The cache key of the map includes `Cargo.lock`. In a workspace
without `Cargo.lock`, Cargo makes a new lockfile in each run, so `--no-build`
cannot find the map. Run `cargo generate-lockfile` first.

## List

`--list` lists the mutants of one package. It does not compile the project and
does not run a test. In a workspace with more than one package, `--list` needs
`--package`. `--in-diff`, `--file`, `--tier`, `--no-schema` and `--no-selection`
select the mutants in the same way as in a run.

The report has the same shape as a run report, and `kind` is `mutants`. These
values are specific to `--list`:

- Each mutant has the status `pending`, and `actions` is empty. With
  `--exclude`, a mutant that the flag names has the status `excluded`.
- The gate is `skipped`, so the exit code is 0.
- `schema.candidates` and `rebuild.candidates` give the number of mutants in each
  tier.
- `tier` is the planned tier. If a mutant breaks the schema build, a run of
  both tiers moves it to the rebuild tier. With `--no-schema`, each mutant has
  the tier `rebuild`, as in a run, and `schema.candidates` is 0.
- A run can find that no build compiles the code of a rebuild mutant. The run then
  reports that mutant as `no_coverage`.
- `selection.map` is `cached` when the cache has a map for this source, else
  `none`. `cached` means that `--inspect <ID> --no-build` can show the tests of a
  mutant.
- The map affects only the `selection` part of the report.
  `selection.mutants_without_line_data` is always 0, because `--list` does not
  compare a mutant with the map.

To find the map, `--list` and `--inspect --no-build` copy the source tree to a
temporary folder and hash it, as a run does. The time of this copy grows with
the size of the checkout. With `--list`, you can skip the copy with `--no-cache` or `--no-selection`.
`selection.map` is then `none`.

Both modes run `rustc -vV` for the cache key when they read the cache. `--list`
with `--in-diff` also runs `git`. Neither mode compiles the project.

### Skipped mutants

A run leaves out a mutant when the syntax proves that the change cannot give
another result. `--list --skipped` lists these mutants. The command compiles
nothing and runs no test:

```bash
cargo fallow mutation --plan --skipped
cargo fallow mutation --plan --skipped --format json --quiet
```

The JSON report has them in `skipped`, sorted by place:

| Member | Meaning |
| --- | --- |
| `mutant_id` | The id that the mutant would have in a run. |
| `operator` | The operator of the mutant. |
| `reason` | Why the change cannot give another result. |
| `location` | The `file`, `line`, `column` and byte `span` of the change. |
| `change` | The code `from` and `to`. |

| Reason | Example |
| --- | --- |
| `identity-operand` | `x * 1` and `x / 1`, when `x` has a known primitive type. |
| `literal-truth` | `true` as the replacement of the match guard `if true`. |
| `proven-comparison` | `1 < 2` and `1 <= 2`: both operands are integer literals up to 127, which each integer type can hold. |
| `same-value` | The replacement `true` for a function whose body already is `true`. |
| `same-arm` | A deleted match arm, when its values go to an arm with the same body. The body is a literal, a path or another value with no call and no operator. |

`summary.skipped_by_reason` gives the count of each reason. The mutants are not in
`mutants` and not in the score. A run counts them in `gaps.equivalent`, except
`same-value`. When the syntax gives no proof, the mutant stays in the run. For
example, a glob import near the code can change the meaning of `u32`, and a
macro call before the code can declare the variable again.

## Tiers

| Tier | Operators | How it runs |
| --- | --- | --- |
| `schema` | In a run of both tiers, each operator outside a constant context, except the operators of the `rebuild` row. Else, only the type-safe operators. | All mutants go into one build. At run time, a switch selects one mutant in each test process, so a mutant needs no compile of its own. If a mutant breaks the build, the removal loop removes it, and that mutant goes to the rebuild tier. With `--tier schema`, it gets `compile_error`. |
| `rebuild` | A mutant in a constant context of an operator that is not type-safe, a deleted arm with a `let` guard, a deleted struct field, a return value of an `impl Trait` type, an arithmetic or unary operator that a switch cannot keep the same (see below), and each mutant that the removal loop removed | Each mutant gets its own rebuild of one scratch copy that the command uses again for each mutant. The rebuild compiles only the test binaries of the selected tests. If the schema build shows that a mutant does not compile, there is no rebuild. |

`relational-operator`, `logical-operator` and `negate-condition` are type-safe by
construction. `arithmetic-operator`, `unary-operator`, `return-value`,
`deleted-match-arm` and `match-guard` are not type-safe. For example, the type of
`a + b` can have no `Sub` implementation. In a run of both tiers, these mutants
also go into the schema build, except the operators of the `rebuild` row. If one of
them breaks the build, the removal loop finds it (from the compiler error, or by
bisection) and moves it to the rebuild tier. In the rebuild tier, a mutant that does
not compile gets the status `compile_error`.

Many removed mutants are `return-value` mutants with `Default::default()` for a
type that has no `Default`. A rebuild gives the same error. So cargo-fallow does not
start one, and the mutant gets `compile_error` with a message of the schema build.
The mutant still gets a rebuild when this error is not sufficient proof, for example:

- Only one build of the library gives the error. Cargo makes one build for the unit
  tests and one for the other targets. For example, a type with
  `#[cfg_attr(test, derive(Default))]` has a `Default` in the unit tests only.
- The rebuild does not compile the target that gives the error.
- The function, or an item around it, has an attribute macro. The macro can change
  the type of the body.

Each round of the removal loop builds the unit tests and the integration tests
with `cargo build --keep-going`, so one target with an error does not hide the
errors of an independent target. When that build passes, `cargo test --no-run`
confirms the result. A toolchain before Rust 1.74 has no `--keep-going`, so
there the command uses only `cargo test --no-run`.

The removal loop allows 15 full builds. If no error points to a mutant, the
loop compiles a part of the candidates to find the cause, and halves that part
in each build. If two or more functions have the errors, one build does this step
in all of them at the same time. The loop then adds at most eight candidates, one
at a time, to a schema that compiles. It removes each candidate that breaks that
build, and it stops at the first candidate that does not. Else, the loop
searches the whole candidate list for one mutant. If no part compiles, the loop
compiles the schema with no mutant. When that build also fails, the search stops
and no mutant gets the blame. These builds count only toward the total limit of
80 builds per loop. The report includes both types of build in
`schema.round_log`.

`--tier schema` keeps only the type-safe operators. `--tier rebuild` runs only the
other operators, as rebuilds. `--no-schema` runs each mutant as a rebuild.

`arithmetic-operator` makes two mutants for most arithmetic and bitwise operators.
A test can detect one replacement and miss the other. For example, with integers,
`30 * 60` becomes `30 / 60` (0) and `30 + 60` (90).
Shifts, `|`, `&=` and `|=` get one replacement each.

Each replacement keeps the operands of the original operator. For example, in
`a - b * c`, one mutant of `*` gives `a - (b + c)`. One mutant of `-` gives
`a / (b * c)`. The same rules apply with `--no-schema`.

A switch has one of these forms:

- For an operator or a match guard, the switch is a `match` on the active mutant
  around the expression.
- When a temporary value in a comparison must live longer than an arm, for example a
  `RefCell` borrow in a function argument, a second `match` around the switch borrows
  the operands first. The value then lives as long as in the source. Rust does not
  permit this borrow in two cases: a field of a packed struct, and a left operand that
  the right operand changes, as in `self.pos == self.next()`. A run of both tiers
  rebuilds such a comparison. With `--tier schema`, it gets `compile_error`.
- For a return value, the switch is the same `match`, as the whole body of the
  function.
- For a deleted arm, the switch is a new guard on the arm. The guard is false when
  the mutant is active, so the value goes to the next arm.

The compiler converts the value of each arm of a `match` to one type. That can select
another implementation of an operator around the switch. So each arm of an arithmetic
or unary operator holds a tuple, and the compiler does not convert a tuple. An
operator with another result type then breaks the build, and the mutant goes to the
rebuild tier.

In a run of both tiers, these mutants are rebuilds, because a switch would change
the code around them:

- An arithmetic operator, a unary operator or a compound assignment with a temporary
  value that must live longer than an arm, for example `f(x.len() + 1)`.
- A deleted unary operator when the code around it can use the operand in its place,
  for example `(-x).abs()` or `let _ = !x`.

A switch cannot remove a field of a struct expression. Also, an `impl Trait`
return value can have no switch, because each arm has a different concrete type.
For these reasons, a `deleted-struct-field` mutant and a `return-value` mutant
of an `impl Trait` type are always rebuilds.

`deleted-struct-field` deletes one field of a struct expression with a base,
for example `b` in `S { a: 1, b, ..base }`. The field then gets the value of
the base. A struct expression with no base gets no such mutant, because the
expression does not compile without the field.

A switch reads a value at run time, but code in a constant context cannot read a
run-time value. For that reason, a mutant in a `const fn` or in a `const` item
stays in the rebuild tier. The type-safe operators get no mutant there, and
`gaps.const_context` counts them. The body of a closure in a `const` or a `static` is
not a constant context, because the compiler does not call the closure. Its
mutants can go into the schema build. The body of a `const` closure is a
constant context when the code around it is a constant context.

## Status

| Status | Meaning |
| --- | --- |
| `killed` | A test failed with the mutant. The test failed again in a second check with no other test process of the run. `killed_by` names the test. |
| `survived` | The tests did not detect the mutant. A test can fail while other tests run in parallel, and then pass when it runs alone. Such a failure also gives this status, and `reason` says so. This applies to a failure in the first run and to a failure in the retry. With `-j 1`, no other test runs in parallel with the mutant, so such a failure gives `flaky`, in the first run and in the retry. When the retry reaches the time limit, the status stays `survived`. |
| `timeout` | The tests did not finish within the time limit of cargo-fallow, or the nextest config of the project stopped a test at its limit. When the limit is at most 10 times the baseline, the mutant gets a retry with twice the limit, because host load can explain the timeout. If a test fails in that retry and the failure does not repeat when the test runs alone, the status stays `timeout`. With `-j 1`, the status is then `flaky`. |
| `flaky` | Two runs of the mutant gave different results. |
| `no_coverage` | No test executes the mutant, no build compiles it (for example, it is under a `cfg` that is off), or the package has no test that passes. `reason` says which. |
| `compile_error` | The mutant does not compile, or its compile took longer than the limit. The limit is 3 times the clean build, with a minimum of 30 seconds and a maximum of 1 hour. A mutant in a `const fn` can loop in the compiler. |
| `runtime_error` | The run gave no test result. `reason` says why, for example a kill by the memory guard. |
| `pending` | The run stopped before this mutant, because of `--time-budget`, `--max-mutants`, `--no-run` or low memory. `--list` gives each non-excluded mutant this status. |
| `excluded` | `--exclude` names the id of the mutant, so no test ran with it. No gate counts it. |

The score is `killed + timeout` over `killed + timeout + survived`.

A switch can change the result of a test also when no mutant is active. For
example, `column!()` on the line of a site returns another value.
`baseline.regressions` and the human report
name such a test. The test does not run in the schema tier, so each mutant that it
executes runs as a rebuild. A doctest has no line data. When the switch changes
the result of a doctest, therefore, each schema mutant moves to the rebuild tier. This move
also occurs with `--tier schema`. `schema.moved_to_rebuild` gives the number of
moved mutants.

With `--no-retry`, no mutant gets a second run, and no kill gets a second check.

## Type check

All schema mutants compile in one build, each behind a switch. In that build, the
original code of the site is also present, and it can give the compiler a type
that the mutant alone does not give. The mutant then survives, although the changed
code does not compile. `--typecheck` finds such mutants:

- `--typecheck` or `--typecheck=survivors` checks each surviving schema mutant
  after its tests.
- `--typecheck=all` checks each schema mutant that a test executes before its
  tests. A mutant that does not compile runs no test.

The command makes the change in a copy and runs `cargo check` two times with the
settings of the test profile: for the library and the binaries, and for the tests
and the examples. With `--test-workspace`, it does the same with the features of
the whole workspace for the mutants that run there. A mutant that fails one check
gets the status `compile_error`, so it leaves the score and the gate. The `reason` starts with `does not compile without the
schema`. A mutant of the rebuild tier compiles alone in each run, so it needs no
check.

`typecheck` in the report has the `mode`, the number of `checked` mutants, the
`compile_errors`, and the `unchecked` mutants: a time limit or `--time-budget`
stopped them. An unchecked mutant keeps its status. The flag works together with
`--kill-matrix`.

## Kill matrix

A run stops the tests of a mutant at the first failure, so `killed_by` names
one test. `--kill-matrix` runs each selected test of each mutant to its end.
Each test that fails is a killer of the mutant. The `killers` member of the
mutant lists them in the order of the results, and `killed_by` stays the first
killer. With the matrix, you can find the tests that other tests make
redundant.

```bash
cargo fallow mutation --package my-crate --kill-matrix
cargo fallow mutation --package my-crate --kill-matrix --format json --quiet
```

A run with the flag is slower, because each selected test runs to its end. A
test that the coverage map does not select for a mutant does not run. A test
that the nextest config stopped at its time limit is not a killer. In the
second check of a kill, each killer runs again alone. Only the killers that
fail again stay in `killers`. When a killer cannot run alone, each selected
test runs again, one at a time.

The `kill_matrix` field of the report has these members:

| Member | Meaning |
| --- | --- |
| `status` | `complete` or `incomplete`. |
| `reasons` | Why the matrix is incomplete. Empty when it is complete. |
| `tests` | Each test that kills a mutant, sorted by name. `kills` gives the ids of its mutants. `unique_kills` gives the ids of the mutants that no other test kills. |
| `coverage_without_kills` | The tests with coverage data and no kill. A test with no kill can still have an assert. |
| `candidates` | The redundant test candidates: the tests with kills and no unique kill. An `inconclusive` test is not a candidate. |
| `own_lines` | For each test with coverage data, the number of lines that only this test executes. |
| `proposal` | The tests to keep and the tests to remove together. See [Removal proposal](#removal-proposal). |
| `undecided` | The mutants with no complete list of killers that leave the matrix complete, in words, for example `1 mutant timed out`. See [Inconclusive tests](#inconclusive-tests). |
| `inconclusive` | The tests that the run selected for an `undecided` mutant, sorted by name. |

Each test of `tests` also has `time_ms`: its time in the nextest run with no
mutant, in milliseconds. A doctest has no time, because libtest gives none on
stable Rust.

Other tests kill each mutant of a candidate. But two tests with the same kills
are both candidates. If you remove both tests, their mutants have no test.
Therefore, a candidate is not a test that you can always remove. Examine each
candidate before you remove it.

A candidate can execute lines that no other test executes. If you remove it,
those lines have no test, and no kill shows this. The lines can have no
mutant, or no test kills their mutants. `own_lines` gives the number of these
lines for each mapped test. Only the files with mutants count. Test code does
not count, for example the body of a test in a `#[cfg(test)]` module.

The count uses the coverage map, also a map from the cache, and needs no other
run. When the run has no coverage map, `own_lines` is empty. Unmapped tests
and doctests have no coverage data, so they have no entry in `own_lines` and
do not reduce the count of another test. A run with `--file` or `--in-diff`
counts only the lines of its files.

The matrix is `incomplete` when the run cannot limit missing killer evidence to
named tests. An incomplete matrix gives no candidate, and `reasons` tells why.
These conditions make the matrix incomplete:

- A mutant has the status `pending`.
- A mutant has the status `timeout`, `runtime_error`, `flaky` or `excluded`,
  and the run does not know which tests ran or would run with it. See
  [Inconclusive tests](#inconclusive-tests).
- A mutant is `killed`, with no test named.
- The run held only some of the mutants of the package: `--file`, `--in-diff`
  or one `--tier`.
- The run stopped early, at `--time-budget` or because of low memory.
- The run used `--no-retry`, so no kill got a second check.
- The run used `--test-workspace`, so workspace tests ran only on mutants that
  survived the package tests.

The matrix can miss a killer, for example a test that the nextest config
stopped at its time limit. Such a miss can only remove a candidate. It cannot
make a test a candidate. A doctest has a name, and it can be a killer. But the
doctests run only for a mutant that no nextest test kills, so a doctest kills
only such mutants.

The flag is part of the journal key. Therefore, a run with the flag and a run
without the flag do not continue the stopped runs of the other.

The human output gives the matrix after the lists of mutants: its status, the
number of tests with kills, and each candidate. A candidate with coverage data
shows its own lines, for example `(no own line)` or `(3 own lines)`.

### Inconclusive tests

A mutant with the status `timeout`, `runtime_error`, `flaky` or `excluded` has
no complete list of killers. A mutant runs only the tests that the coverage map
selects for it. An excluded mutant does not run, and the run selects its tests
from the map in the same way. A test outside that selection has no kill of the
mutant. Therefore, the mutant does not change whether such a test is a candidate.
Only the selected tests are in doubt:

- `undecided` gives such mutants in words, and `inconclusive` gives the tests
  that the run selected for them. These include each doctest when the doctests can run
  with the mutant.
- An inconclusive test is not a candidate, because it can have the only kill of
  an undecided mutant. The proposal keeps it when it has kills, as it keeps a
  `--keep` test. A test with no kill is not part of the proposal.
- The matrix stays `complete` for the other tests.

The run does not know the tests of a mutant in these conditions, so the whole
matrix is `incomplete`:

- The run selected each test for the mutant. For example, the run has no
  coverage map (`--no-selection`), the map has no line data on the mutant, the
  map selects each test, or the list of tests is too long for a filter.
- The result of the mutant comes from the journal of a stopped run.

When the matrix is incomplete, `undecided` and `inconclusive` are empty. The
human output gives the inconclusive tests before the candidates, and
`--from-report` keeps them.

### Removal proposal

The candidates are not a set of tests that you can remove together. The
`proposal` member of the matrix is such a set:

| Member | Meaning |
| --- | --- |
| `keep` | The tests with kills that stay. Together, they kill each mutant that a test kills. |
| `remove` | The tests to remove together, sorted by name. `covered_by` gives the kept tests that kill the mutants of each test. |
| `unmatched_pins` | The `--keep` values that match no test with kills. |
| `weight` | `time` with `--weight time`. Absent for `count`. |
| `keep_ms`, `remove_ms` | The time of the tests on each side, in milliseconds. Absent when a test on that side has no time, or when the side is empty. |

The command makes the proposal in three steps:

1. Each test with kills whose name contains a `--keep` value stays, and each
   inconclusive test with kills stays. Use `--keep` for a test that you keep
   for what it specifies, for example a negative case.
2. The command adds the test that kills the most mutants that no kept test
   kills. It does this again until the kept tests kill each mutant.
3. A later pick can make an earlier pick redundant. Thus, the command removes
   each picked test whose kills the other kept tests have.

The proposal is small, but it is not always the smallest set. The order of the
names decides a tie, so a second run gives the same proposal. Each test to
remove has no unique kill, so it is also a candidate. An incomplete matrix
gives no proposal.

`--weight` sets what step 2 weighs:

- `count`, the default: the number of mutants that no kept test kills. A broad
  test that kills many mutants is the first pick, so the small tests are the
  tests to remove.
- `time`: the number of these mutants for each millisecond of the time of the
  test (0 ms counts as 1 ms). Step 3 tries the slowest test first. The fast
  tests are then the cover, and a slow test is a test to remove when the fast
  tests kill its mutants.

`--weight time` needs the time of each test that it weighs. A `--keep` test or
an inconclusive test is not weighed. When a weighed test has no time, for
example a doctest, the run gives a warning, and the report keeps the matrix
with no proposal. Then use `--from-report` with `--weight time` and `--keep` on
that test, or with `--weight count`.

`--keep` and `--weight` need `--kill-matrix` or `--from-report`. A `--keep`
value that matches no test does not stop the run, and `unmatched_pins` gives
it. The two flags change only the report, so they are not part of the journal
key. The human output gives the proposal after the candidates. It gives each
test to remove, its own lines, and the kept tests that kill its mutants. It
also gives the time of each side.

### Saved report

`--from-report <PATH>` reads the JSON report of a `--kill-matrix` run.
Use a regular UTF-8 file of at most 128 MiB. The command makes
the proposal again with the `--keep` and `--weight` values that you give. The
command reads no workspace, compiles nothing and runs no test, so a new
`--keep` value needs no new run.

```bash
cargo fallow mutation --package my-crate --kill-matrix --format json --quiet > report.json
cargo fallow mutation --from-report report.json --keep rejects_empty_input
cargo fallow mutation --from-report report.json --weight time --format json
```

- With `--format json`, the command writes the saved report with the new
  `proposal`. The human output gives the package and the kill matrix, as a run
  does. The other formats are not available.
- A report of an older version can have no `item` in its mutants. The command
  does not add it.
- Without `--weight`, the command uses the weight of the saved proposal, or
  `count` when the report has no proposal. Therefore, the same `--keep` values as in
  the run give the proposal of the run.
- The candidates, the unique kills and the status of the matrix stay as the run
  gave them, because a `--keep` value does not change them.
- A report with no kill matrix gives the exit code 2. With `--weight time`, a
  weighed test with no time also gives the exit code 2.
- You cannot use `--from-report` with a flag that selects or runs mutants, or
  with a flag that reads the workspace, for example `--package`, `--jobs` or
  `--locked`.

## Safety

A mutant can allocate memory without limit, and a test timeout does not protect
the machine from it. The memory guard is on by default, and it does these steps:

- When one test process of a mutant uses more than `--memory-limit` (default
  4096), the guard kills each test process of that mutant. The mutant gets
  `runtime_error` with a reason.
- When the free memory drops below `--low-memory-percent` (default 25), the guard
  kills the largest process tree.
- When the guard cannot read the memory data, it kills the process trees.
- A test can start a child process that continues after the test. After each test
  run, the command kills each such process that runs a program from the work
  folder. A program from outside the work folder can continue, because it contains
  no mutant.
- When `cargo fallow` dies, a watchdog process kills the process trees and removes
  the temporary work folder. This also works after a signal or a panic.

On macOS, the guard reads the footprint from the `footprint` tool, because RSS
does not count compressed pages. If that tool fails, the guard reads `top`. On
Linux, it reads RSS plus swap from `/proc`, and the free memory from the cgroup
limit or `/proc/meminfo`. Other systems have no memory probe, so the command
stops unless you pass `--no-memory-guard`.

`--jobs` defaults to a quarter of the cores, with a minimum of 1 and a maximum of
2. The time limit of each mutant run is 5 times the baseline of the tests that it
runs, with a minimum of 20 seconds. `--timeout` sets another limit. Each build has
a time limit of 1 hour.

## Test selection

For each mutant, the command runs only the tests that execute the lines of the
mutant, and it runs the fastest test first. A mutant that no test executes gets
`no_coverage`, and the command does not run it. A rebuild mutant of that kind also
gets no build. A mutant that does not compile can thus get `no_coverage`
instead of `compile_error`.

The command builds the coverage map in three steps:

1. The command compiles the unmodified copy one time with
   `-C instrument-coverage`. This build needs `llvm-profdata` and `llvm-cov` from
   the active toolchain. When they are missing, the command stops with an error.
   To install them, run `rustup component add llvm-tools`.
2. Each test that passes in the baseline runs alone through nextest, with its own
   profile folder.
3. Separate workers convert the profiles to line ranges while other tests run.
   Each worker deletes the profile folder after conversion.

The command uses one conversion worker per core, up to 8. An explicit
`--jobs N` sets both the test limit and the conversion limit to `N`.
The queue holds up to two profile folders per conversion worker.
When the queue is full, test workers wait for space.

When coverage data is missing, the command adds tests to the selection. A test
runs for each mutant when it wrote no usable data, or when its name is not plain
text. For a
mutant on a line that has no coverage data in any test, each test runs. Each test
also runs for a mutant in a constant context, such as a `const fn`. The compiler
can evaluate that code, so no test process executes it. The `selection` part of
the report counts these tests and these mutants.

Some tests pass in the baseline but fail when they run alone, because they need
another test. In a run of selected tests, the command cannot use the result of
such a test, so that result does not set the status of a mutant.
`selection.tests_fail_alone` and the human report name these tests.

`--file` and `--in-diff` limit the mutants. When the command builds a coverage
map, it keeps line data for the whole package. It saves the complete map in
the cache unless you pass `--no-cache`. A later run or `--inspect` can reuse
the map, even for files outside the filter.

The command adds the coverage flag only to the crates of the selected package.
The other crates compile without coverage counters, and the map has no data on
them.

`--no-selection` runs each test for each mutant, and skips the coverage build. Use
it to check a result. Test selection can change a status in only two ways:

- `survived` or `compile_error` becomes `no_coverage`.
- `killed` and `timeout` can swap when one test fails and another test never ends
  with the same mutant. The run stops at the first result, and test selection puts
  the tests in another order. Both statuses count as detected, so the score does
  not change.

If you see any other difference, report it as a bug.

The score leaves out `no_coverage`, so the first change can raise the score. A
mutant that no test executes no longer counts as a survivor. Read the score
together with the `no_coverage` count.

### Doctests

On stable Rust, doctests have no coverage data. Each doctest is a separate binary,
and the command cannot add its data to the map. Test selection therefore does
not apply to doctests, with these results:

- When the selected tests do not kill a mutant, the command still runs all
  doctests against it, as a run without selection does. A doctest can then kill
  the mutant.
- When a mutant survives and all doctests pass, only nextest runs again.
  The command still repeats doctests to confirm a kill or retry a timeout.
- When no nextest test executes a mutant, the command also runs all doctests
  against it. A failed doctest gives `killed`. When the doctests pass, the mutant
  gets `no_coverage`, with a reason that says so. The map has no data on
  doctests, so the command cannot know if a doctest executed the mutant. For
  that reason, the status is not `survived`. Without selection,
  the same mutant gets `survived`.
- `--no-doctests` skips doctests for each baseline and each mutant. The report
  sets `gaps.doctests` to `false`. Each baseline reports `doc.status` as
  `did_not_run` with zero counts and zero elapsed time. Only nextest results
  count toward the baseline comparison.

### Cache and journal

The command stores two files in `target/fallow-mutation/<package>/` of the
workspace, so `cargo clean` removes them. `--no-cache` disables both files.

- The coverage map has a key that is a hash of each file in the workspace copy,
  the compiler version, the cargo-fallow version and the build settings. The
  build settings are the Cargo config files above the workspace and in the Cargo
  home, and these variables: `RUSTFLAGS`, `RUSTDOCFLAGS`, their `CARGO_ENCODED_`
  forms, `NEXTEST_PROFILE`, `CARGO_BUILD_*`, `CARGO_PROFILE_*` and
  `CARGO_TARGET_*`. Any change to a source file, a test or a setting gives a new map.
- The journal has one line for each mutant with a result. Its key also includes
  the options that can change a status. If a limit or low memory stops
  the run, the command keeps the journal.
  The journal also stays on disk after a crash. The next run
  with the same key reports those results and runs only the other mutants.
  `--max-mutants` then counts only the new runs. A mutant with `runtime_error` runs
  again, because the state of the machine can cause that status. The command
  deletes the journal when nothing stopped the run and each mutant has a result.
  The journal holds only the results of the package tests. After a stop in the
  `--test-workspace` stage, the next run repeats that complete stage.

### Target cache

Each run builds up to three variants of the selected package: clean, coverage,
and schema. All three builds share one Cargo target folder, so external
dependencies compile once per run. Before the coverage build, before the schema
build and before a rebuild after one of them, the command runs `cargo clean -p`
on the selected package.

With `--target-cache <PATH>`, consecutive runs of different packages in one
workspace reuse the same Cargo target folder:

```bash
cargo fallow mutation --package crate-a --target-cache ~/.cache/cargo-fallow/target
cargo fallow mutation --package crate-b --target-cache ~/.cache/cargo-fallow/target
```

- Use a dedicated folder that only `cargo fallow mutation` writes to. A folder
  that equals, contains or is inside the workspace `target/` folder is an error.
- The command creates the folder when it does not exist. On Unix, only
  the owner can access the new folder. The current user must own an
  existing folder. The group and other users must have no write permission.
  The command rejects symlinks and paths to files that are not folders.
- An exclusive file lock guards the folder. A second run that targets the same
  folder exits with code 2.
- The folder records the tool version, the workspace root, the source tree
  hash, and any dirty packages. When the source tree changes, the next run
  cleans all workspace members and keeps external dependencies.
- At the end of a run, the command cleans the mutated package and any tested
  workspace dependents from the cache. If a run stops early or the clean fails, the
  next run cleans them before its first build.
- Using `--target-cache` with `--list`, `--from-report`, or
  `--inspect --no-build` is an error.

## Limits

The `gaps` part of the report counts the code that a run does not test:

- The command compiles only the default features. A mutant under another feature
  set gets `no_coverage`. With `--test-workspace`, the features that a workspace
  member enables also count.
- The command makes no mutants in macro bodies or macro arguments. The report
  counts the operator tokens in them.
- The command makes no mutants in a file behind a module that a macro declares.
  The report counts such files.
- Proc-macro targets have no mutants.
- The copy has no `.git` folder. A test that reads `.git` fails in the baseline,
  so its result does not decide a status.
- A test can lose coverage data and still pass. For example, a child process that
  aborts writes no profile. A mutant that only such a child executes gets
  `no_coverage`. A child with an empty environment writes a profile under the
  default name in the working folder of the test. The command finds that file,
  and the test then runs for each mutant. A child in another working folder
  writes the file where the command does not look, so the test has no data for
  the lines of the child. A test that keeps `LLVM_PROFILE_FILE` in the
  environment of the child avoids both, because the child then writes its
  profile where the command reads it:

  ```rust
  Command::new(env!("CARGO_BIN_EXE_app"))
      .env_clear()
      .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
  ```
- The coverage counters are not atomic. In theory, a race in a test with threads
  can hide an executed line. The command does not enable atomic counters.
- Without `--test-workspace`, only the tests of the package run. The tests of a
  workspace member that depends on the package can also detect a mutant. A
  mutant can therefore survive without the flag and be killed with it.
  `gaps.untested_dependents` and the human report name those members. With the
  flag, each `survived` mutant runs each test of the workspace. A `no_coverage`
  mutant also runs them, unless no build compiles it. A member can enable a
  feature of the package. A mutant in the code of such a feature also runs these
  tests. Such a mutant can break only the build of the workspace. This stage then
  removes it from the schema and runs it as a rebuild, also with `--tier schema`.
  This stage uses no test selection, and a test that passes does not run a second
  time. If the run reaches `--time-budget` or memory runs low in this stage,
  the command keeps the journal. The next run reads the package results from the
  journal and repeats only this stage. A mutant that did not run in this stage
  keeps its package result. For example, suppose all mutants have
  `no_coverage` after the package tests. If low memory stops the run before
  the first workspace job, all mutants keep `no_coverage`. The
  `surviving-mutants` gate passes. With `--fail-on-no-coverage`, the
  `uncovered-mutants` gate fails and the command exits 1. `stopped_by` shows that
  the run is not complete.
  `workspace_tests` has the counts.
- A `.cargo/config.toml` above the workspace root also applies to the copy. But a
  relative path in that file then starts at the work folder.
- On Windows, the schema switch reads an environment variable. A test or a child
  process with an empty environment runs the original code, so the mutant can
  survive. The read allocates memory, so a test that counts allocations can fail,
  and a schema mutant in a global allocator can stop the test process. For such
  code, run with `--no-schema`.
- A test that closes each inherited file descriptor disables the schema switch. A
  system with no `/dev/fd` has the same effect. A mutant can then survive. To
  check such a result, run with `--no-schema`.
- The compiler finds one type for each variable, and all schema mutants are in one
  build. When only the type of an operator gives the type of a variable, for example
  `let x = Some(1)`, each mutant uses the type of the original code. A rebuild can
  select another type when an overloaded operator accepts more than one. Also, a glob
  import or a macro call can bring a constant or a unit struct with a lowercase name.
  The syntax does not show it, and a switch can drop its value too early. To check such a result, run with `--no-schema`.
- When an operator spans more than one line, the schema build flattens its mutant
  arms. Code below the switch then keeps its line numbers. An arithmetic, unary, or
  logical operator with a multiline literal, macro call, or line doc comment runs
  as a rebuild.
