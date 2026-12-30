# Structure checks

The `architecture`, `health` and `duplication` commands check the structure of
the workspace. They share these global flags:

- [Output formats and files](output.md#save-and-reuse-a-report),
- `--manifest-path`, `-f`/`--format <FORMAT>` and `-q`/`--quiet`,
- [`--changed-since <REF>`](adoption.md#changed-files) (alias `--base <REF>`) and [`--package`](adoption.md#packages),
- the [baseline](adoption.md#baselines) flags (`--baseline`, `--save-baseline`, `--no-baseline`, `--fail-on-stale-baseline`),
- `--report-only`, `--no-findings-gate`, `--fail-on-findings` and `--ci`,
- `--locked`, `--offline` and `--frozen`, which go to `cargo metadata`.

Error-severity findings fail the run with exit code 1 by default (for
`architecture` and `health`). `code-duplication` defaults to `warn` (use
`--threshold` to gate duplication percentage or `--fail-on-findings` to fail on
any clone group). See [Rule severity](adoption.md#rule-severity).

`architecture`, `health` and `duplication` read each file of the module tree of
each target. A `mod name;` in the tokens of a macro call, such as
`cfg_unix! { mod signal; }`, and an `automod::dir!` call add their files too.

Without `--changed-since` (`--base`) or `--staged`, the `file-growth` gate of
`health` is `skipped`.

| Command | Reports | Gate |
| --- | --- | --- |
| `cargo fallow architecture` | Violations of crate, source, module, item, glob re-export and `cfg` boundary rules | `boundary-violations` |
| `cargo fallow health` | Functions over cyclomatic, cognitive or CRAP limits (`--coverage`), files and functions over line limits, and growth of large files (with `--changed-since`/`--base` or `--staged`) | `health-findings`, `file-growth` |
| `cargo fallow duplication` | Clone groups on normalized token streams (`--mode exact\|structural\|loose`) | `duplication-findings`, `duplication-threshold` |

You configure these checks in the root `Cargo.toml` under
`[workspace.metadata.fallow.boundaries]`, `[workspace.metadata.fallow.health]`
and `[workspace.metadata.fallow.duplication]`. cargo-fallow reads the tables
from the output of `cargo metadata`, because Cargo already parses the
manifest. Legacy table names (`size`, `complexity`, `dupes`) and unknown keys
give an error with the code `CARGO_FALLOW_INVALID_CONFIG`.

```toml
[workspace.metadata.fallow.boundaries.groups]
protocol = ["app-cli", "app-lsp"]

# A package of `from` must not depend on a package of `deny`. `*` is each
# workspace package. `kinds` limits the Cargo.toml sections.
[[workspace.metadata.fallow.boundaries.crates]]
rule = "core-must-not-depend-on-protocol"
from = ["app-core"]
deny = ["@protocol"]

# A file below `paths` must not contain a pattern of `deny`. The walk skips
# `.git` and workspace or package root `target` directories. A pattern matches
# the same tokens, so a comment or a string does not match. Use
# `match = "text"` to match the plain text.
[[workspace.metadata.fallow.boundaries.sources]]
rule = "process-tree-owned-by-process-crate"
paths = ["crates/cli/src"]
deny = ["process_group(0)", "libc::waitid"]
owner = "app-process"

# `scope = "production"` skips test code. A file in `allow` passes up to `max`
# matches of all patterns of the rule. Each match over `max` is a finding, and
# so is a file with fewer matches. A file must contain each `require` pattern.
[[workspace.metadata.fallow.boundaries.sources]]
rule = "parse-through-parse-bounded"
paths = ["crates"]
deny = ["Parser::new("]
scope = "production"
allow = [
    { path = "crates/extract/src/parse.rs", max = 2, require = ["parse_bounded("] },
]

# A module of `from` must not use a module of `deny`. The rule reads `use`
# items and paths that start with `crate`, `self` or `super`, also in the
# arguments of a macro call.
[[workspace.metadata.fallow.boundaries.modules]]
rule = "render-does-not-run"
package = "app-cli"
from = ["crate::render"]
deny = ["crate::engine"]

# The code of a package of `from` must not use an item of `deny`. A path in
# `deny` starts with the crate name. A module or a type includes its items.
# A use through a module of `allow-via` stays allowed.
[[workspace.metadata.fallow.boundaries.items]]
rule = "cli-runs-dead-code-through-the-session"
from = ["app-cli"]
deny = ["app_engine::dead_code::analyze"]
allow-via = ["app_engine::session"]

# A `pub use <path>::*` in a package of `from` must not read a crate or a
# module of `deny`.
[[workspace.metadata.fallow.boundaries.reexports]]
rule = "no-glob-reexport-of-types"
from = ["app-api"]
deny = ["app_types"]

# Each path in code that a build compiles must reach an item that the same
# build compiles. A build lists the cfg options that are on.
[[workspace.metadata.fallow.boundaries.cfg]]
rule = "miri-build-compiles"
builds = [["test"], ["test", "miri"]]

[workspace.metadata.fallow.health]
max-file-lines = 2000     # a file over this must not grow
max-function-lines = 60
max-cyclomatic = 20
max-cognitive = 15
cyclomatic-policy = "standard"  # or "flat-match"
max-crap = 30.0           # only with --coverage; 0 turns the CRAP check off
exclude = []              # folders and files that the check skips

[workspace.metadata.fallow.duplication]
mode = "structural"       # exact, structural or loose
min-tokens = 50
min-lines = 5
min-occurrences = 2       # the smallest number of places of a clone group
# threshold = 5.0         # optional duplication percentage limit (0.0 allows zero duplication)
skip-local = false        # true skips a group with all places in one folder
ignore-imports = true     # false keeps `use` and `extern crate` items
production = false        # true leaves out test code
exclude = []              # folders and files that the check skips
```

A crate rule, a group, a module rule, an item rule and a glob re-export rule
name workspace packages or modules. A name that matches nothing makes the
table not valid: a package that is not a workspace member, or a module path
that the package does not have. The run then stops with exit code 2 and the
code `CARGO_FALLOW_INVALID_CONFIG`. For a module rule, the name check skips a
package when a file in that package fails to parse, and a module with a glob
import or an item-level macro call counts as open. In macro arguments, a
module rule reads `crate::`, `self::` and `super::` paths as tokens (also in
macros such as `stringify!` or `quote!`), and does not expand grouped `use`
braces.

A source rule gives one finding for each pattern in a file: the first match
outside the code that `scope` skips.
`scope` sets the code that the rule reads. The default, `all`, reads all of
each file. With `production`, the rule skips the files of test targets, the
files below a test module declaration, and the items with a test attribute,
for example `#[cfg(test)] mod tests` or `#[test]`. A file that a test module
and other code both reach is production code. With `production`, a file that
does not parse gets a warning, and the rule does not judge it. `allow` lists
files, each with a `max` count. The rule counts each match of each pattern in
such a file, in file order. A place where two patterns match counts one time.
Each match after the first `max` matches is a finding, so `max = 0` reports
each match. A file with fewer matches than `max` is an `allow-entry` finding
at line 1, so the list stays exact and a later new match does not pass
without a decision. `require` lists the patterns that an allowed file must
contain, with the `match` and the `scope` of the rule. Each missing pattern
is an `allow-entry` finding. An `allow` path must name a file that the rule
reads, one time, and a `require` pattern must not be empty. Else the table is
not valid. A file that the source walk does not reach, and
the bench and example targets, count as production code.

When copies follow each other directly, each copy is one instance of the clone
group. When the last copy shares fewer than `min-tokens` tokens with the next
item, those trailing tokens are not part of the group for any instance. As in
other token-based matches, shared tokens at the end of a preceding item can
shift where each instance starts.

With `production = true`, or with `cargo fallow duplication --production`, the
clone search leaves out test code. Test code is a test target, a file below
a test module declaration, and an item with a test attribute, for example
`#[cfg(test)] mod tests` or `#[test]`. Bench and example targets stay in the
search. The line counts and the duplication percentage then count only
production code, so the `threshold` judges production code. `--no-production` keeps test code also
when the table sets `production = true`. A clone never spans a test item that
the search leaves out. A file that production code and test code both reach
counts as production code. The summary has `production: true`. This is the
`production` option of fallow for JavaScript for the duplication check.
Bare `cargo fallow` reads the same table key, and the key changes only the
duplication part of the combined run. The test attributes are `#[cfg(test)]` and the
test macros `test`, `rstest`, `test_case` and `quickcheck`, also with a
path, for example `#[tokio::test]`. The built-in `#[bench]` and
`#[test::bench]` are test attributes too. A `bench` macro of another crate,
for example `#[gpui::bench]`, is not. Code in a macro call, for example
a test in `proptest! { ... }`, stays production code, because the parser keeps
a macro call as tokens.

`exclude` lists folders and files, relative to the workspace root, with `/`
separators. An entry matches the path itself and each path below it. An entry
is not a glob pattern. A `min-occurrences` value under 2 counts as 2, and the
summary has the count of the groups under the value. With `skip-local = true`,
the check leaves out a clone group when each place is in the same folder.
`exclude`, `min-occurrences`, `skip-local` and `ignore-imports` have no
command-line flag.

A `cfg` rule reads each `use` item and each path in a function body or a
signature, when the path starts with `crate`, `self`, `super` or `::`. For
each build of the rule, it reports a path from code that the build compiles
to an item that the build does not compile. The kind is `cfg-path`. A build is
the list of the `cfg` options that are on, for example `["test", "miri"]` or
`["feature = \"x\""]`. An option that a build of the rule names is off in each
build that does not name it. Each other option is unknown, for example a
feature or a target that no build names. A condition with an unknown option
can be unknown, and then the rule gives credit. The rule counts the `cfg` of
the item, of each node around the code, and of each module declaration on the
way to the file. `#[test]`, also with a path, and the built-in `#[bench]`
count as `cfg(test)`. A crate macro such as `#[gpui::bench]` is not a test
attribute. Another test attribute and a `cfg_attr` that can add a `cfg`, a
test attribute or the `path` of a module file are unknown.

The rule reports a path only when the syntax can decide. It gives credit in
these cases:

- the path does not resolve, or it can also resolve outside the workspace,
- an item is in another crate, because `cfg(test)` and the features are
  options of one crate and one package,
- an item is a member of a type or a trait, for example a method,
- a module of an item, or a module around it, has a macro call or an
  `include!` call at the level of the items, because the graph does not see
  the items that such a call makes,
- an `extern` block or an import that is not `pub` can give the same name in
  that build in a module of the lookup, because the graph has no item for such
  a name,
- a bare name, because a local item or a binding can shadow it,
- a glob import of the workspace in a module of the lookup can give the same
  name, because an item hides a name of a glob only in the builds that
  compile the item,
- a module of the lookup re-exports in that build a glob of a crate outside the workspace,
  for example `pub use rayon::prelude::*`, because the syntax cannot read that
  crate,
- a path that starts with `self` or `super` in a module of a block, because the
  graph does not see such a module,
- two `mod` declarations share one module, for example under two exclusive
  `cfg`s.

The rule takes a glob import of an outside crate that is not a re-export, for
example `use rayon::prelude::*`, as a glob that gives no name of the workspace. The rule finds the error of
`scripts/check-miri-cfg.mjs` in fallow when the rule has the builds `["test"]`
and `["test", "miri"]`.

When the table sets `threshold` or you pass `--threshold <PERCENT>`, the
report shows and enforces the `duplication-threshold` gate by default (use
`--report-only` to report without failing). `threshold = 0` allows zero
duplication. The gate does not follow the level of the `code-duplication` rule.
To gate the percentage only, set `code-duplication = "off"`: the report then
has no clone group, and the gate and the health penalty still use the
percentage of the whole workspace. The compact and annotation formats show
findings only, so read the gate in the human, markdown or JSON output.

`cargo fallow duplication --trace <FINGERPRINT>` shows the instances of one
clone group. See [Trace](trace.md).

### Clone groups in a baseline

The fingerprint of a clone group is a hash of its normalized tokens. An edit
inside a copy changes the tokens, so the group gets a new fingerprint. For
this reason, the [baseline](adoption.md#baselines) entry of a clone group
also has an `instances` list: the file, the first line, the last line, the
`functions` and the `tokens` of each copy. `functions` holds the names of the
functions that share a line with the copy, in the form of the `complexity`
report. `tokens` is the number of tokens from the start to the end of the copy.

A run with a baseline matches each clone group in two steps:

1. A group whose fingerprint is in the baseline matches that entry. The group
   must not have more copies than the saved group: the fingerprint reads the
   tokens of one copy, so a new identical copy keeps the fingerprint. The
   `tokens` show the new copy, also when two copies share a line. A group with
   a new copy is new, and its saved group matches no other group.
2. A group whose fingerprint is not in the baseline can match a saved group
   that no fingerprint matched. Each copy of the group must be a saved copy
   after an edit. A copy is a saved copy after an edit when it is in the same
   file, and:
   - each function that the copy touches is a function of the saved copy, or
   - the copy is outside each function, and it shares at least half of its
     lines with the saved copy.

In step 2, the nearest group matches the saved group: the group whose copies
start nearest to the saved lines and have the nearest line count. An edit
can split a clone in two, so a further group also matches while the matched
groups together have no more lines than the saved group. An edit can also
join two saved clones in the same functions. The joined group then matches
both saved groups.

A saved clone can hold a block that repeats inside it. An edit of one copy can
then give a group with more copies than the saved group. This group matches
when its copies together have no more tokens than the saved copies.

A matched group counts as known, and its saved group is not stale. Thus an
edit that changes, extends or shortens the code inside a saved clone does
not fail the gate. An edit above the clone moves its lines, but it does not
change its functions.

A group still counts as new in these cases:

- The group has a copy in a file or a function that the saved group does not
  have, for example a copy that grew into the next function.
- The group has more copies than the saved group, and its copies together have
  more tokens than the saved copies. For example, a third copy inside a
  function of the saved group makes the group new.
- The group is in the functions of a saved clone, but the saved clone has its
  own group, or the lines of the saved clone are used up. For example, an
  edit inside a saved clone that also adds a second, separate clone to the
  same functions gives one new group.
- The group is in code that had no saved clone, for example two lines that
  an edit made equal.

A function name has the form of the `complexity` report: `name`, or
`Type::name` in an `impl`. Two functions with the same name in one file, for
example in two `impl` blocks of one type, count as one function.

A baseline from an older version can have entries with missing fields. Save the
baseline again to add them.

- Without `instances`, only step 1 applies, without the check for a new copy.
- Without `tokens`, the number of copies decides in step 1, and the number of
  lines decides in step 2.

The growth rule of `size` is the rule of `scripts/check-file-size.mjs` in
fallow, applied to `.rs` files. A file over the limit must not grow, and a new
file must not be over the limit. The rule does not check test files, files in
test and snapshot folders, or files with a generator header or an
`@generated` comment. `--base <REF>` compares HEAD with the merge base.
`--staged` compares the index with HEAD. In a pre-commit hook, it reads the
index of the commit, also for `git commit -a` and `git commit <path>`.

`--changed-since` finds the changed files in the working tree. The growth rule
can also report a file whose working file is equal to the ref:

- With `--base`, it also reports the growth of each file that HEAD changed
  since the fork point of the `--changed-since` ref.
- With `--staged`, it reports each staged file that grew.

The `changed_files` list and the other results of `size` and `check` keep the
scope of the working tree.

With `--staged`, the growth rule reads the suppression comments from the index,
the version that it measures. With `--base`, it reads them from the working
tree.

`size`, `complexity` and `dupes` skip a generated file. A comment that only
mentions `@generated` does not make a file generated. See
[Generated files](visibility.md#generated-files).

`complexity` and `dupes` use the same models as fallow for JavaScript. A
unit is a `fn` with a body, or a closure. To suppress a complexity finding,
put `// fallow-ignore-next-line complexity` above the function. To suppress a
clone, put `// fallow-ignore-next-line code-duplication` above the clone. See
[Suppressions](adoption.md#suppressions).

`cyclomatic-policy` sets how the `max-cyclomatic` limit counts. The default,
`standard`, adds 1 for each `match` arm whose pattern is not `_`. With
`flat-match`, a flat `match` adds at most 1. A `match` is flat when no arm
has a guard and no arm has a decision, for example a lookup table. A nested
`match` in an arm is a decision, so the outer `match` is not flat. A closure
in an arm has its own count, so it does not change this. When the policy
changes the count of a finding, `cyclomatic` holds the policy count and
`standard_cyclomatic` holds the standard count. The human line and the
message show `(standard N)`. The severity band reads the policy count. The
health score of `check` and the hotspots keep the standard count. fallow for
JavaScript has the same key, `health.cyclomaticPolicy`, with other values.

The complexity counts have these known differences from other tools:

- Code in a macro call adds nothing. The parser keeps the arguments of a macro
  call as tokens, so `complexity` does not count a condition in
  `assert!(a && b)` or in `vec![...]`.
- The `?` operator adds nothing, although it is an early return.
- `loop` adds 1 to the cyclomatic count and 1 plus the nesting level to the
  cognitive count, the same as `while` and `for`.
- In the cognitive count, a sequence of logical operators continues into a
  group in parentheses. A sequence of the same operator adds 1, and each
  change of the operator adds 1 more. Thus `a && (b && c)` adds 1, and `a && (b || c)` adds 2. A
  sequence ends at an operand with no logical operator in it, so
  `(a && b) || (c && d)` adds 3. fallow for JavaScript uses the same model.

## Item rules and glob re-export rules

An item rule (`kind: "item-path"`) and a glob re-export rule
(`kind: "glob-reexport"`) work on the workspace module graph. The graph
resolves a path through `use`, aliases such as `use app_engine as engine`,
re-exports and glob imports.

- An item rule reads each import and each path in the code of the packages
  of `from`, also in test code. A finding needs a path that resolves to its
  end. A path with a first name that is not in scope, for example a generic
  `T::new()`, gives no finding. A method call and a field access give no
  finding either, because the syntax does not show the type.
- The summary counts these uses in `unresolved` when the last name is the
  name of a denied item or of a member of a denied type. The items of a
  denied module or crate do not count here. A high count tells you that the rule cannot see
  some uses.
- A path in the documentation or in an attribute does not count. A path or an
  import in the tokens of a macro counts when it resolves. The finding then has
  `origin: "macro"`, and its line is the line of the macro.
- `allow-via` lists modules. A use whose path goes through one of them
  stays allowed. A name that an import through `allow-via` brings in also
  stays allowed, for example `use app_engine::session::analyze;` followed by
  `analyze()`. A path through a glob re-export of such a module does not
  count as a path through it.
- A name that only a glob import brings in gives no finding, because a local
  variable or a generic parameter with the same name can shadow it. It
  counts in `unresolved`.
- A `deny` or `allow-via` path starts with the name of a library crate of
  the workspace. A path to a crate outside the workspace or to a macro is an
  error with the code `CARGO_FALLOW_INVALID_CONFIG`. For items outside the
  workspace, use a source rule. A path that names no item, for example
  after the code removed the item, gives a warning.
- An import with a finding gives one finding. The uses of its name give no
  second finding.
- When `from` names the package that holds a denied item, the rule also
  checks the code of that package.
- `unresolved` counts the uses of each item rule. A scope flag such as
  `--changed-since` and a rule level do not change it.
- A glob re-export rule reads each `pub use <path>::*` in the packages of
  `from`, in a module that the crate exports. It matches the module that the glob path resolves to, so
  `use app_types as t; pub use t::extract::*;` matches `deny = ["app_types"]`.
  The rule also reads `pub use` items in the tokens of a macro call in an
  exported module. The line is then the line of the macro.

The rules do not check that code uses an item ("must use" rules), and they
do not infer types.

## CRAP score

Use a regular UTF-8 file of at most 512 MiB for `--coverage`.

`health --coverage <LCOV>` and bare `cargo fallow --coverage <LCOV>` read an
LCOV file and give each function a CRAP score (change risk anti-pattern). The
score is high for a function with high complexity and low test coverage. The
formula is the same as in fallow for JavaScript:

```text
CRAP = CC^2 * (1 - cov)^3 + CC
```

`CC` is the cyclomatic complexity that the limit reads, so it follows
`cyclomatic-policy`. `cov` is the share of the `DA` lines in
the span of the function that have a count above 0. The lines inside a
closure or an inner `fn` belong to that unit, not to the parent. The first and
the last line of that unit count for both. Make the LCOV file with
`cargo llvm-cov`:

```bash
cargo llvm-cov --lcov --output-path lcov.info
cargo fallow health --coverage lcov.info
```

- A function with a score at or over `max-crap` (default 30) is a finding
  with the rule `complexity-crap`. The value 0 turns the CRAP check off.
- The finding has the fields `crap`, `coverage_pct` and
  `coverage_source: "lcov"`. `exceeded` is `crap`, `cyclomatic_crap`,
  `cognitive_crap` or `all` when the CRAP limit is part of the finding.
- A function with no `DA` line gets `crap: null` and no CRAP finding. The
  summary counts it in `functions_without_coverage`.
- A function with a `cfg` attribute in its body, for example on a block or a
  statement, also gets `crap: null`. The build can leave the code out, and
  then the LCOV file has no line for a branch that the complexity counts.
- Test units get no score: `#[test]` functions, the code in a `#[cfg(test)]`
  module and the files of a test target, for example `tests/`.
- An `SF` path must be a source file of the workspace. When the LCOV file
  comes from another machine, give its workspace root with
  `--coverage-root <PATH>`. When no `SF` path matches, the run exits 2.
- A file that is gone, or a `DA` line after the end of a file, gives a
  warning. The summary lists these files in `stale_files`. The lines of a
  stale file do not match the code, so its functions get no score.
- The gate stays `health-findings`. Without `--coverage`, the report has no
  CRAP field and no CRAP finding.
- To suppress a CRAP finding, put
  `// fallow-ignore-next-line complexity-crap` above the function. A run
  without `--coverage` does not judge such a comment as stale.
- `complexity-crap` is its own key in `[workspace.metadata.fallow.rules]`.
  The `complexity` key does not change a finding that only the CRAP limit
  gives.

[`--coverage-gaps`](coverage-gaps.md) also reports the files and the public
functions that no test runs.

The score uses line coverage only. It does not use branch coverage or an
estimate of the coverage.

The summary of `size`, `complexity` and `dupes` has a `skipped_files` list.
It gives the `path` and a `reason` for each skipped file. These limits put a
bound on the time and the memory of a run:

- The parser rejects a file in these cases. The reason is
  `the file nests too deep for the parser`.
  - The file nests too deep.
  - The file has a postfix chain of more than 2048 steps, for example
    `a.x.x` or `a???`.
  - The syntax tree of the file is deeper than 3072 levels, for example for a
    `1 + 1 + ...` chain. A debug build on Windows has a limit of 2600 levels.
- `dupes` skips a file with more than 250000 tokens.
- A data table can give a long run of a repeated pattern of up to 4 tokens.
  In such a run, `dupes` compares only the first 256 tokens.
- A clone group has at most 128 instances.
- `dupes` stops with exit code 2 and the code `CARGO_FALLOW_TIMED_OUT` after
  300 s.

For the growth rule, `size` runs git with a clean environment. The command
removes `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the other variables
that point git to another repository. Only `--staged` reads the index file that
`GIT_INDEX_FILE` names, because git gives the index of the commit to a hook in
that variable. `--staged` ignores the index of another repository. When that
file does not exist, `size` stops with exit code 2. `--base` must name a commit, and a value
that starts with `-` is an error. A changed path that is not UTF-8 text goes
in `skipped_files`.
