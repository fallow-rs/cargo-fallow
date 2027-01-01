# Changelog

All notable changes to `cargo-fallow` are in this file. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

A pull request does not edit this file. It adds a fragment to `changelog.d/`,
and the release commit collects the fragments. Each release needs a
`## [X.Y.Z] - YYYY-MM-DD` section, and the owner writes the release notes from
it.

## [Unreleased]

## [0.10.0] - 2027-01-01

### Breaking

- The ids of boundary, complexity, `code-duplication`, `stale-suppression`,
  `security`, `flags`, coverage gap and test integrity findings changed. A saved
  baseline does not match these findings, so its old entries are stale and the
  findings count as new. Save the baseline again with `--save-baseline <PATH>`.
  Clone group entries still match. The ids of dependency, file and size
  findings did not change. A review or pull request comment on an old
  finding can appear one more time, because its fingerprint changed.

- The ids of the visibility findings changed: they now have the package, the
  file and the number of the item. A baseline entry does not follow an item to
  another file. Save the baseline again with `--save-baseline <PATH>`.

### Added

- `cargo fallow security` reports candidates for security defects. The check
  runs only as its own command. By default it reports an account password with
  a weak hash in a web service. This category had 92 percent precision (11 of
  12 findings) on public projects that no rule was tuned on. `--candidates`
  adds the other categories: hardcoded secrets, broken ciphers, predictable
  random secrets, requests over `http://`, outside data in a shell script and
  C functions with no bounds check.
- `cargo fallow flags` lists the Cargo features and the environment toggles,
  and finds the flags that are undeclared, unused, always on or behind a guard
  that no build meets.

- The GitHub Action accepts `command: audit`. An empty `base` input uses the
  base commit of the pull request. A push uses the default branch, and a push to
  the default branch uses the commit before the push. The job summary, the
  annotations and the SARIF log mark the inherited findings. On a pull request,
  the new outputs `pr-comment` and `review` give the paths of a comment and a
  review. The action does not post them.

### Changed

- `cargo fallow security --candidates` gives `confidence: high` to a weak password
  hash that no name describes: a login that compares the digest with the stored
  password, a new account that keeps the digest as its password, and a
  `verify_password` function whose input has another name. A run without
  `--candidates` does not report these, because the measurement has too few
  judged findings (5 real, 0 noise, 6 unsure).
- `cargo fallow security` no longer reports by default a digest that the code looks
  for in a list of refused passwords with `contains`, `iter().any(..)`, a `for`
  loop or a `while let` loop. It can still report another search. It also no
  longer reports a hash that the data selects, a digest that another hash function
  protects, a digest that the code compares with a token or a value from the
  request, or a file that names a handshake.

### Fixed

- An output file can no longer replace an input of the run. Each command exits 2
  before its first write when the path is the configured baseline, a manifest,
  the lock file or a source file, also through a link or another spelling. This
  applies to `--output-file`, `--json-file`, `--sarif-file`, `--save-baseline`,
  `--save-snapshot` and `tests map --out`. `--save-baseline` can still replace
  the configured baseline. `report --from` checks the workspace of the current
  folder and of each output file, when Cargo can read one.
- `--save-baseline` can no longer replace the file of `--trend-from`.
- A workspace folder with a name that starts with a space now gets the correct
  base commit in the pre-commit hook and in `audit`. The GitHub annotations also
  name the correct path.

- `cargo fallow dead-code` finds the line of a dependency in a `cfg` table with
  a trailing comma, for example `cfg(any(unix, windows,))`. `cargo fallow fix`
  then edits the entry of the finding when the manifest has two spellings of
  one `cfg`. It stops and changes nothing when one line has two different
  entries for that `cfg`.
- `cargo fallow audit` finds the call in the guard of a `matches!` with a
  trailing comma, a comma in generic arguments or a struct literal, so the
  `inherited` mark goes to the old call.

- `cargo fallow dead-code` no longer tells you to put `#[cfg(test)]` on a module, an enum or a trait when it sees only tests that use it. Other code can need one of its items, and the attribute then broke the build. The step is now the smaller keyword, and `#[cfg(test)]` is a second choice with its condition. An item that an example, a documentation test or a test of another crate needs no longer gets the `#[cfg(test)]` step either. An enum keeps its keyword when a `pub(crate) use` gives its variants to other modules.

- `cargo fallow security` no longer reports a weak password hash when the code
  hashes only a replacement text: after `if other && password.is_empty()`, after
  `mem::take` or `mem::replace` through a named `&mut`, and in a closure that
  uses the same variable name in another branch.
- `cargo fallow security` reports a weak password hash after a read or an append
  through a named `&mut`, and after a long chain of `map` calls.

- `cargo fallow dead-code` reports one visibility finding for an item in a file
  that more than one target holds, for example `tests/common/mod.rs`. Before, each
  target got its own finding, and two of them could give different steps for one
  keyword. A saved baseline has the id of each target, and each of them hides the
  finding.
  `cargo fallow audit` keeps the finding `inherited` when a target is added, removed
  or renamed.

- The schema build of `cargo fallow mutation` no longer changes the code around an
  operator. A `RefCell` borrow or a lock guard in an operand now lives as long as in
  the source. A replacement operator with another result type now gets a rebuild.
  Before, such a mutant could get another status than with `--no-schema`. About 2
  percent more mutants are rebuilds, for example the `+` in `f(x.len() + 1)`.

- A new denied call no longer changes the id of the other boundary findings in
  the file. The id comes from the function and the text of the call and not from
  its number in the file, so a baseline entry and a review comment stay with
  their own call. Two different boundary findings no longer share an id (#461).
- The id of a `code-duplication` or a `stale-suppression` finding no longer uses
  its line.
- The text that this change adds to the ids has no contents of strings, because
  an id can go to a public comment. The id of a boundary finding is the
  exception: it uses the strings of its call. Do not put a secret in a call that
  a boundary rule denies.
- A saved boundary finding that is gone is now a stale baseline entry. Before,
  `--fail-on-stale-baseline` did not report it. A boundary rule that is `off` has
  no stale entry.

- A saved baseline no longer hides a new visibility finding on an item that has
  the crate name, path and kind of an old one. Examples are two functions with
  opposite `cfg` conditions, and two packages with a test target of one name
  (#484).

- `cargo fallow dead-code` no longer gives a visibility step that breaks the build in three rare cases. An enum stays `pub` when a `pub use` re-exports one of its variants. An item that only tests use gets no finding when the header of an `impl` names it, for example `S` in `impl P<S> for R`. An item in a file that a library and an example share gets the smaller keyword as its step when the example needs the item, with `#[cfg(test)]` as a second choice.

- `cargo fallow dead-code` no longer gives a `pub(crate)` step for a module
  that a `pub use` re-exports. The report first gives the re-export.

- Edition 2015 `use` paths starting with `::` or with a name from a root glob import now resolve from the crate root (#498, #510).
- Glob lookups that reach the depth limit now record the truncation so visibility checks do not emit a breaking `pub(crate)` step (#510).
- Inline and file modules declared inside a function now keep their own module scope, imports, and items (#505, #508). `super` paths, public re-exports, and shared files now resolve accurately.
- Inline modules in `#[cfg(test)]` mock files no longer mark matching production inline modules as test code (#507). Imports in test files now keep their test-only flag for dependency and visibility checks.

- `cargo fallow mutation` now keeps line breaks and comments between operands when
  rebuilding a comparison or shift mutant (#492).
- `cargo fallow mutation` now keeps source line numbers in schema builds for
  operators that span more than one line (#500).
- `cargo fallow mutation` now uses the oldest target edition for a file that
  targets with different editions share (#501).

- `cargo fallow dead-code` now reports `unnecessary-public` instead of
  `dead-public` when an `impl` header or a shared-file example uses the item
  (#487).
- `cargo fallow dead-code` now keeps a shared-file item `pub` when a
  non-library target exposes it in a public signature or trait `impl` (#490).
- `cargo fallow dead-code` now resolves `use` and `type` aliases on `impl`
  blocks so header bounds stay `pub`, and ignores alias bounds and doc links
  (#497).
- `cargo fallow dead-code` now preserves restricted items, constant-held
  `impl` blocks, primitive-type trait `impl` headers, and trait generic
  arguments in `impl` headers (#499).
- `cargo fallow dead-code` now holds signature and doc-link targets of manual
  public findings so automatic `pub(crate)` edits stay valid (#504).

- `cargo fallow dead-code` now keeps items `pub` when a macro call passes them to a macro that writes `pub use` (#495).
- `cargo fallow dead-code` now treats visible `use` items in glob-imported modules as live and needed outside tests (#509).
- `cargo fallow dead-code` now ignores standard prelude fallback matches in import paths so local enums with the same name keep their findings (#511).
- `cargo fallow dead-code --precise` now preserves non-test uses from macro tokens and shared-file copies when choosing `#[cfg(test)]` (#494, #503).

### Performance

- `cargo fallow mutation` no longer rebuilds a `return-value` mutant when the
  schema build shows that the return type has no `Default`. The mutant gets
  `compile_error` at once.

- `cargo fallow security` no longer reads the rest of a block again for each
  `let name = &mut place`. A block with 1,000 of these statements took more
  than a second.

## [0.9.0] - 2026-12-30

### Breaking

- Bare `cargo fallow` now runs the combined analysis (`dead-code`, `duplication`, `health`, and `architecture`) and emits JSON with `"kind": "combined"`. The old `check` subcommand returns an error with a replacement hint.
- Replace `deps`, `files`, and `visibility` with `cargo fallow dead-code` and `--only-rules` or `--skip-rules`.
- Replace `boundaries` with `cargo fallow architecture`, `dupes` with `cargo fallow duplication`, `size` and `complexity` with `cargo fallow health`, and `mutants` with `cargo fallow mutation`.
- Replace `hooks`, `agent`, and `ci-template` top-level commands with `cargo fallow setup hooks`, `cargo fallow setup agent`, and `cargo fallow setup ci-template`.
- Rename `--only` and `--skip` to `--only-analyses` and `--skip-analyses` on combined runs.
- Rename duplication modes to `exact`, `structural`, and `loose`. Legacy v3 mode names (`strict`, `mild`, `weak`, `semantic`) return an error with replacement hints.
- Enforce error-severity findings by default on every output format. Use `--report-only` to report findings without failing the exit code, `--fail-on-findings` to promote warnings to failures, and `--ci` for `--format sarif --fail-on-findings --quiet`.
- Move `[workspace.metadata.fallow.dupes]` to `[workspace.metadata.fallow.duplication]`, and move `[workspace.metadata.fallow.size]` and `[workspace.metadata.fallow.complexity]` under `[workspace.metadata.fallow.health]`.

### Added

- Add `--only-rules` and `--skip-rules` for rule-level selection across `dead-code`, `architecture`, `health`, and `duplication` runs.
- Add `--base <REF>` as an alias for `--changed-since <REF>`, and add `--no-baseline` to ignore configured baseline files.
- Add `--report-only`, `--fail-on-findings`, `--no-findings-gate`, and `--ci` gate flags, aligned with `fallow` v4.1.0.
- Add short flags `-f` (`--format`), `-q` (`--quiet`), and `-v` (`--version`).

- `cargo fallow inspect` shows references, complexity, hotspots and active findings for a file or symbol.
- `cargo fallow guard` lists the architecture rules for existing and proposed files.
- `cargo fallow trace` traces a symbol, dependency or clone group. Use `--path` to find a shortest import path.

- Save JSON and SARIF files in one run with `--json-file` and `--sarif-file`.
  Use `-o` for the primary output and `--lean` or `--pretty` for JSON.
- Use `cargo fallow report --from` to render a saved report or prepare a GitHub or GitLab review.
  Add `--mutation-report` to include mutation results in comments and summaries.
- Use `cargo fallow viz` to explore imports and hotspots in an offline HTML map.

- Each GitHub release has a CycloneDX SBOM for each target,
  `cargo-fallow-<version>-<target>.cdx.json`, with a build provenance
  attestation.

- Each mutant in the JSON report of `cargo fallow mutation` has an `item` field. It names the inline modules, traits, impl blocks and functions around the mutant in its file, for example `impl Clock for Fake/fn now`. The reports of `--list` also have it, so a script can select the ids of one function.

- `cargo fallow mutation` has two more gates. `--fail-on-timeout` fails the run when a mutant times out, and `--fail-on-no-coverage` fails it when no test executes a mutant. `--allow-no-coverage <ID>` accepts one such mutant.

- `cargo fallow watch` runs the combined analysis again after each change. It
  skips the files that git ignores and the `ignore` patterns of
  `[workspace.metadata.fallow.watch]`. Use `--no-clear` to keep the earlier
  output.
- `cargo fallow lsp` shows the findings as diagnostics in an editor and offers
  quick fixes. The editor guide has the setup for VS Code, Neovim, Zed and
  JetBrains IDEs.
- `cargo fallow mcp` serves `analyze`, `inspect`, `guard`, `trace` and
  `explain` as tools of the Model Context Protocol.

- `health --coverage-gaps` reports the source files (`untested-file`) and the
  public library functions (`untested-export`) that no test runs. With
  `--coverage`, the LCOV data decides. Without it, the module graph decides, and
  the check compiles nothing. The gate is `health-coverage-gaps`.
- `mutation --list` also has the name `--plan`. With `--skipped`, the list has
  each mutant that a run leaves out because it cannot change a result. The JSON
  report gives its id, operator, reason, location and change in `skipped`, and
  the count of each reason in `summary.skipped_by_reason`.
- `mutation --typecheck` compiles mutants alone with `cargo check`. A survivor
  that does not compile gets the status `compile_error` and leaves the score.
  `--typecheck=all` checks each mutant before its tests.
- `similar-code` finds pairs of functions that do the same work with other names
  or another structure. The search is local and has no gate.

- `cargo fallow audit` gives a `pass`, `warn` or `fail` verdict on a change. It
  compares the working tree with the merge base of `--base <REF>` and marks each
  finding with `introduced`. Only introduced findings fail the run, and an item
  that the change makes unused counts also in a file that the diff does not
  show. `--gate all` counts each finding in the changed files.
- `cargo fallow audit --brief` prints a review brief with the size, the review
  order, the affected files, the API and dependency changes, and the decisions.
  `--decisions` prints only the decisions.
- `cargo fallow audit` has the comment and review formats. Its review has a
  comment only on a line that the change adds.

### Changed

- Each JSON report now has `protocol_version`, `schema_version` and
  `type_aware`, the same header as a report of fallow 4. This includes the
  error document and the reports of `init`, `explain`, `doctor`, `hooks`,
  `agent` and `tests`. `type_aware.enabled` is `true` only when
  `visibility --precise` used rust-analyzer. A reader that refuses an unknown
  member must accept the new members.
- `cargo fallow mutants --from-report` adds the header members that the saved
  report of an older version does not have.
- `docs/output-schema.json` now has the `Severity`, `Action` and `TextEdit`
  definitions of `fallow-report-protocol` 4.1. The definition `Severity`
  replaces `DepsSeverity`. The new definition `ReportHeader` has the header.

- Align the GitHub Action (`action.yml`) and GitLab CI template (`ci/gitlab-ci.yml`) inputs, commands, and gate flags with the `fallow` v4.1.0 CLI contract.
- Default `cargo fallow hotspots --since` to `12m` to match `fallow` v4.1.0.

- `cargo fallow mutation` now makes two mutants for most arithmetic and bitwise
  operators. For example, it replaces `a * b` with `a / b` and `a + b`.
  Existing mutants keep their ids. A new survivor can fail the run by default.

### Fixed

- `cargo fallow deps` and `fix` keep workspace dependencies that a member uses through a dotted key in a target table.
- `cargo fallow check --hotspots` rejects invalid calendar dates in `--since`.
- The CLI separates the first two colons when a multiline message starts with a GitHub Actions command.
- The GitHub Action removes the temporary download folder after a release install, even if the install fails.
- The GitLab template reuses a cached binary only when its version matches the full version that you specify.

- `doctor` recognizes the snapshot path after `--trend-from` when it checks commands.

- `cargo fallow` now restores a changed `Cargo.lock` by rename when possible.
  After a rename, other hard links still refer to the file that Cargo wrote.
- `cargo fallow tests map --out` now writes through a symbolic link and
  keeps the permissions of an existing file.

- `cargo fallow visibility` counts each field as used when a struct update
  names the struct through a type alias.

- `cargo fallow check --preview` no longer reports `test-no-assertions` or `test-no-production-reach` for a test that can use code which the module graph does not have. Examples are generated code, an `include!` file and a file that does not parse. The new member `summary.held` of the `test-integrity` section counts these findings.

- `cargo fallow mutants` keeps valid mutants in the schema when repeated
  bisections need more builds than the limit for full rounds.

- `cargo fallow api` no longer reports the items of a file that it cannot read or parse as `removed` or `added`. The command now skips the item findings of a library when it cannot read a source file of that library, or of a workspace library that it uses. The new member `summary.skipped_packages` names each skipped library and gives the reason. The `crate-added`, `crate-removed` and `feature-removed` findings stay.

- `cargo fallow api` no longer skips a library when a macro declares a module
  file that does not parse, and only a library that the command does not read
  has that macro.

- `cargo fallow api` skips a library when it cannot access a module folder.
  It no longer reports the public items in that folder as removed.
  The module graph records an `unread-file` gap so other checks can hold affected findings.
- `cargo fallow files` skips a package when it cannot read a Rust file that `include!` names.

- The graph checks the package ID or the dependency path or version
  requirement before it links a dependency to a workspace member.
  This prevents false results in `api`, `boundaries`, `visibility`, `deps`,
  `check`, `tests` and `mutants` when packages share a name.

- `cargo fallow api` no longer reports an item moved to a literal `include!` file as removed.
- `cargo fallow api` holds removals for an unresolvable `include!` call only when that call is new or changed.
- `cargo fallow api` resolves re-exports through `use` aliases declared in literal `include!` files.

- The CLI now reports that a Unix socket is not a regular file when you use it as an input.
- Checks and `doctor` now distinguish a missing baseline from a directory, pipe or socket in the workspace configuration.

- `cargo fallow size --staged` and `cargo fallow check --staged` now read the index of the commit in a pre-commit hook. Before, the growth gate missed the changes of `git commit -a` and `git commit <path>`.

- `cargo fallow size --staged` and `cargo fallow check --staged` now report the growth of each staged file when you add `--changed-since`. Before, the growth gate passed when the working file was equal to the ref.

- `cargo fallow size --base` and `cargo fallow check --base` now report the growth of each file that `HEAD` changed since the fork point of the `--changed-since` ref. Before, the growth gate passed when the working file was equal to the ref.
- `cargo fallow size --staged` and `cargo fallow check --staged` now read the `fallow-ignore-file size` comment from the index, not from the working file. Before, the growth gate gave an incorrect result when the two versions had different comments.

- `cargo fallow mutants` groups the operands of a mutant in the same way in the
  schema build and in a rebuild. In `a && b && c`, a rebuild of the inner `&&`
  mutant ran `a || (b && c)`, and the schema build ran `(a || b) && c`. The `&`
  to `|` mutant had the same difference next to `&`, `^` or `|`. Now both builds
  run `(a || b) && c`. The id of each mutant stays the same.

- `cargo fallow mutants` reports the line and column of a logical or comparison operator even when a comment precedes it.

- On Windows, `cargo fallow mutation` now reads the coverage data of the tests. Before, no line had data, so each mutant ran each test, and a mutant on a line that no test executes did not get `no_coverage`.
- On Windows, `cargo fallow mutation` now stops the whole process tree of a run that is over the time limit. Before, a child process of a test could continue.
- On Windows, `killed_by` and the other doctest names in the `cargo fallow mutation` report now have `/` separators.
- On Windows, `cargo fallow health --staged` and `cargo fallow --staged` now ignore the index of another repository in `GIT_INDEX_FILE`. Before, the growth gate could read that index and pass.
- On Windows, the agent gate now checks a workspace below the git top level when the session starts at the top level.

- `cargo fallow mutation` stops this search early when the schema does not compile
  with any mutant. The search no longer blames valid mutants for that error.

- `cargo fallow mutation` reports `never_compiled` without any removals when
  the crate defines its own `__fallow_schema` module.
- `cargo fallow mutation` keeps a valid mutant when another switch in the
  same function causes a compiler error in its code.
  The `schema.round_log` field lists the extra builds as `bisection`.

- A `cfg` rule of `cargo fallow architecture` now reports a path through a
  module or a re-export that each build compiles, for example `crate::m::f`
  when only `f` has a `cfg`. A run can fail on a new finding. Use
  `--report-only` to report the findings without failing.
- A `cfg` rule no longer reports a path to a name that an `extern` block, an
  import that is not `pub` or a re-exported glob of an outside crate can give
  in the build. It also gives credit for code in a module file that a
  `cfg_attr` selects.

- The GitHub Action installs the release binary on Windows runners. Before, the
  checksum check and the unpack step failed there.

- `cargo fallow` no longer runs without end on modules that import each other
  through a glob re-export, as in `pub use child::*` in a module and `use
  super::Name` in its children. Helix has such modules. Its analysis now takes
  about one second.

- The error of a failed `cargo metadata` run names the cause. The first line of
  progress or a warning no longer replaces it, as in `cargo metadata failed:
  info: syncing channel updates`.

- `cargo fallow dead-code` no longer reports a dependency as unused when an exported macro of the workspace names it and the caller uses the macro under a new name, for example through `pub use __make as make`.
- `cargo fallow dead-code` now treats a build script as production code. Before, an item that only a build script reached was `test_only`.
- `cargo fallow dead-code` now tells when code outside `cfg(test)` names an item that only tests reach. Before, the step was `#[cfg(test)]` on the item alone, which broke that code.
- The visibility rules now find the paths in the types, bounds and expressions of attribute strings, for example `#[schemars(with = "Vec<config::Listed>")]`.
- The visibility rules now count `write!` and `writeln!` as a use of an own `write_fmt` method.
- The error of a failed `cargo metadata` run is also right with `CARGO_TERM_COLOR=always`.

- `cargo fallow dead-code` no longer reports the entries of the workspace-hack package of `cargo hakari`, or the entries of the other members that name this package. They exist only to give each build the same features. When these names are in an `ignored` list, the `redundant-ignore` rule now reports them.

- `cargo fallow dead-code` no longer calls a module or an enum `test_only` when production code outside it imports one of its items and names the item in a path. `#[cfg(test)]` on it removed that item too.
- The visibility rules now find the paths in an attribute string when `where` has a space before it or a tab after it, and `dyn` types in edition 2015.

- `cargo fallow dead-code` no longer reports a `[workspace.dependencies]` entry as unused when a member entry inherits it and `cargo fallow fix` leaves that member entry for a person. Without the workspace entry, Cargo could not load the member.

- An analysis no longer undoes a `cargo update` that runs at the same moment,
  when Cargo can resolve with `--locked`. A resolve without `--locked` can still
  undo the update.

- `cargo fallow dead-code` now counts the uses in the files that a proc macro of the workspace declares from a folder listing, for example `declare_group_from_fs!` in Biome. Before, a dependency or an item that only these files use could be reported.

### Performance

- `cargo fallow mutants` probes the mutation sites before it builds the schema.
  Cargo can reuse the compiled schema for the baseline tests.

- `cargo fallow mutants` skips a second probe after a removal when the
  compiler already found every mutant that the schema keeps.

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. Items, imports and references can share their
  lists of `cfg` conditions and inline modules.

- `cargo fallow mutants` converts coverage profiles while other tests run.
  A bounded queue limits the number of profile folders on disk.

- The commands that read the module graph, for example `check`, `visibility`
  and `deps`, use less memory. The graph takes the cached facts of most
  source files and does not copy them.
- The assembly of the module graph looks up a module one time for a sequence of
  items, imports or references in the same module.
- `check` parses each file one time when it runs `test-integrity`,
  `visibility` and a boundary rule on the module graph in a workspace with
  consumers. Before, it parsed each file two times.

- `cargo fallow tests map` skips coverage instrumentation for dependencies
  outside the workspace root. The command keeps the previous build folder
  and uses a separate folder for new builds.

- `cargo fallow mutants` saves the complete package coverage map after a run with `--file` or `--in-diff`. Later runs and `--inspect` can reuse it.
- `cargo fallow mutants --no-doctests` skips doctests in the clean and schema baselines, also with `--test-workspace`.
- `cargo fallow mutants` retries only nextest when a mutant survives and all doctests pass.

- `cargo fallow api` now parses only the selected libraries and the
  libraries that they depend on.
- `cargo fallow api` parses each file one time for the module graph and the
  item headers. Before, it parsed a file with a public item two times.
- `cargo fallow api` writes the files of the merge base on parallel threads
  while `git archive` runs. It no longer keeps the full archive in memory.

- `cargo fallow visibility --precise` stops the search when a reference requires the current visibility.
  For restricted items, it skips files that belong only to the home module.

- `cargo fallow check`, `cargo fallow visibility` and `cargo fallow deps` use
  less memory on a large workspace. The module graph now stores each name of a
  reference one time.

- `cargo fallow mutation` can need fewer builds when mutants break the schema
  build in more than one target. One build now collects the errors of all
  independent unit test and integration test targets.
- When a compiler error points to no mutant, `cargo fallow mutation` usually
  needs fewer builds to find the cause. It searches in all functions with an
  error at the same time, and it tries mutants that are next to a broken mutant
  first. The total limit of builds for one schema is now 80. It was 64.

### Security

- The CLI checks the type and size of baselines, snapshots, coverage files, test maps and saved mutation reports before it reads them.
- Checks and `init` refuse a configured baseline that links outside the workspace. Use `--baseline` to select an external file.
- The mutation cache and test maps use unique temporary files. The cache refuses a symbolic link at its lock file.
- The gate refuses linked folders below the workspace root for absolute report paths.

## [0.8.0] - 2026-12-26

### Added

- Add `cargo fallow doctor` to validate `[workspace.metadata.fallow]`, hook and agent setup, and CI workflows or scripts that run multiple `cargo fallow` analysis commands in sequence instead of one `cargo fallow check` pass.

- `cargo fallow check --preview` enables four opt-in graph-decidable test-integrity rules (`test-empty-body`, `test-no-assertions`, `test-discarded-result`, and `test-no-production-reach`) at `warn` severity, configurable in `[workspace.metadata.fallow.rules]`.

### Changed

- `SECURITY.md` now names each command that uses the network and each command
  that runs code of the workspace.
- `docs/structure.md` now lists the `exclude`, `min-occurrences`, `skip-local`
  and `ignore-imports` keys.

- Single-command markdown output now includes `Scope:` and `Baseline:` notes,
  matching `cargo fallow check`.
- Runs with `--save-baseline` and a gate flag such as `--fail-on-issues` now
  report gates as not enforced in human and SARIF output.
- `cargo fallow visibility --kind` now judges baseline entries and suppression
  comments for the selected kinds instead of skipping the stale-baseline check.

- `deps`, `files`, `visibility`, `boundaries`, `size`, `complexity` and `dupes`
  write the start and the time of each phase to stderr, the same as `check`.
  `--quiet` hides the lines.

- `cargo fallow boundaries` source rules now skip `.git` and workspace or package root `target` directories when walking `paths`.

- Align `cargo fallow init`, `cargo fallow init --ci github`, the `AGENTS.md` guide block, and `skills/cargo-fallow/SKILL.md` to recommend one single-pass `cargo fallow check --fail-on-issues` gate and one changed-scope `cargo fallow check --changed-since ... --fail-on-issues` gate by default.

### Fixed

- `cargo fallow visibility` no longer reports `unnecessary-public` or
  `dead-public` on items with `#[napi]`, `#[wasm_bindgen]` or `#[pyclass]`.
  Previously, pairing those attributes with a non-standard derive such as
  `#[derive(Deserialize)]` hid the attribute macro.

- Single commands with `--explain` now include `stale-suppression` in
  `_meta.rules` when a stale suppression comment exists.
- Runs now judge baseline entries and suppression comments as stale only for
  rules they look for: active `visibility` kinds and `complexity-crap` only
  with `--coverage`. Entries and comments of `size` are never stale.

- The SARIF output now percent-encodes each `uri`. A path with a space, a `#`
  or a `%` no longer gives a wrong location in code scanning. The GitHub Action
  shows the plain path in annotations and in the job summary.
- The human output and the error text now show each control character in a name,
  a path or a rule of the workspace as a space. Such a value can no longer
  start a line, for example a workflow command in the log of a CI job.

- The GitHub Action comment step selects the first sticky pull request comment
  in `jq` without `head -n 1`. Multiple sticky comments no longer cause a
  `SIGPIPE` failure, and a comment parse error degrades to a warning.

- `cargo fallow hooks` now deletes the temporary base-commit export when it
  cannot write the cache in `.git/`. Previously, a cache write failure left
  the exported repository in the system temporary folder after each hook run.

- `cargo fallow api --base` no longer reports a block-local `pub use` inside a
  function or `const` body as a public path.

- `cargo fallow hooks` now routes backtick command substitutions, mid-word
  variable expansions, indirect command variables, and wrapped shell forms
  (`env`, `command`, `exec`, `sh -c`, `eval`, `{ ...; }`) through the agent
  gate instead of skipping them.
- The agent gate script now compares `CARGO_FALLOW_GATE_MIN_VERSION` with
  SemVer 2.0.0 rules in bash instead of `sort -V`, so prerelease binaries are
  ordered below final releases and BSD `sort` without `-V` does not block
  commits.

### Performance

- `cargo fallow check` reads and parses each source file one time. Before, each
  source rule with `scope = "production"` parsed its files again.

- `cargo fallow hooks` skips the check when no file changed, and skips the base commit export and baseline run when the working tree passes.
- The agent hook wrapper and `cargo-fallow-gate.sh` use shell builtins instead of unnecessary subprocess forks on the fast path.

- `cargo fallow boundaries` runs faster when `cfg` rules are configured, especially in workspaces with enum glob imports.

- `cargo fallow mutants` now defaults `CARGO_BUILD_JOBS` to up to 8 cores while keeping the safe default for `--jobs`.
- `cargo fallow mutants` now confirms killed schema mutants in isolated serial batches after parallel test passes.
- `cargo fallow mutants` now polls child processes with an interval from 1 ms to 10 ms, combines orphan folder checks into one `pgrep` call, and batches journal disk syncs.

- `cargo fallow api --base` now parses only library targets and warms them in
  parallel. It reuses cached parse results for files that did not change between
  base and head. It extracts item headers in parallel without walking function
  bodies or macro token trees.

- `cargo fallow tests select` checks the `HEAD` test map first, resolves
  ancestor maps in one `git rev-list` pass, batches base blob reads through
  `git cat-file --batch` after workspace and map filtering, and short-circuits
  `--print-filter` when a workspace-wide trigger file changes.
- `cargo fallow tests map` keeps at most 16 cached test maps per workspace and
  removes older map files.

- `cargo fallow size --base` and `--staged` batch git blob reads through `git cat-file --batch` instead of spawning two git processes per file.

- `cargo fallow dupes` runs faster and uses less memory during tokenization, rank assignment, suffix array construction, and overlap filtering.

- `cargo fallow deps` scans workspace files for `unused-feature` in parallel
  with reused 64 KiB read buffers, skips `canonicalize` on non-symlink files,
  avoids double-scanning binary files, and indexes member-enabled features in
  linear time.
- `cargo fallow deps` and `cargo fallow check` run `feature-unification-drift`
  `cargo tree` commands in parallel and overlap them with the other checks.

- `cargo fallow boundaries` runs faster through zero-copy token matching, indexed line lookups, parallel target scans, and cached item resolution.

- `cargo fallow visibility` runs faster on multi-crate workspaces.
  `visibility --trace` no longer resolves the workspace a second time.

- `cargo fallow check --hotspots` filters `git log` to Rust files with `--full-history`, streams the log output, and reads git churn concurrently with static checks. Using `--full-history` keeps commits on merged side branches (and in subfolder workspaces) from being dropped by git history simplification.
- `cargo fallow check --only deps` and `check --only boundaries` skip the redundant source walk when the module graph or boundary module rules already parse every workspace file.

## [0.7.3] - 2026-12-25

### Added

- The JSON report of `cargo fallow visibility` lists in `graph.gaps` the code
  that the command cannot read. `summary.held` counts the candidates that this
  code can use.

- `cargo fallow tests map` records its feature flags in the map. `tests select`
  gives them in `feature_flags` of the JSON output and in the `run:` line. A map
  of an older version still loads.

### Changed

- `--save-baseline`, `--save-snapshot <PATH>`, `cargo fallow init` and
  `cargo fallow hooks install` write a regular file through a temporary file
  and a rename. A stop during the write leaves the old file. The folder must
  permit a temporary file and a rename. On Unix, a read-only file is replaced
  when its folder permits the rename.
- The report of a blocked commit gets the mode of a plain create. Before, it
  got the mode `0600`.

- `cargo fallow visibility --trace` writes `graph-gap` in place of
  `opaque-include` in `holds`.

- `cargo fallow files` reads more packages. A macro with no `#[macro_export]` that
  declares a module with a name from its input now skips only its own package. An
  `include!` of the `OUT_DIR` folder skips no package, also with macro input. So the
  command can report files that it did not read before.

### Fixed

- `cargo fallow visibility` no longer reports a field that only a struct base
  needs, as in `vec![Config { size: 1, ..Default::default() }]`. This also holds
  for a documentation example and for the output of a proc-macro. Before,
  `cargo fallow fix` stopped with an error or broke the documentation test.

- `cargo fallow tests map` now keeps the compiler flags of the project.
  Before, the map build set `RUSTFLAGS`, so Cargo did not read a `rustflags`
  key of a Cargo config file. A project that needs such a key, for example
  for `--cfg tokio_unstable`, did not build its map. With
  `CARGO_ENCODED_RUSTFLAGS` in the environment, the map had no data. The
  `cargo-fallow` binary is now the compiler wrapper of the map build. A
  wrapper from `RUSTC_WRAPPER` or `build.rustc-wrapper` still runs.

- `cargo fallow visibility` no longer reports an item that a glob import brings in
  for one platform, when the module has an item with the same name for another
  platform. For example, `#[cfg(windows)] use sys::*;` with
  `#[cfg(not(windows))] mod net;` gave a finding for `sys::net`.

- The agent gate no longer starts a check for an expansion after a common
  built-in git subcommand such as `diff`, `log`, `show` or `status`, for
  example `git diff "$BASE"` or `git log $x`. Before, the gate blocked such
  commands while the changed files had a finding. An expansion still starts
  the check in the subcommand position (`git $SUB`), after a value option
  (`git -C "$DIR" status`) or after another subcommand.
- The agent gate checks `git commit -m "$MSG"` as a commit. Before, it also
  compared with the upstream branch, as for a push.
- `cargo fallow hooks install --target git` prints a hook manager command
  that names the manifest when the workspace is in a subfolder of the
  repository. Before, that command checked nothing there.

- `cargo fallow visibility` now reads a `use` in the tokens of a macro call as an
  import, as in `cfg_if! { if #[cfg(unix)] { pub(crate) use unix::*; } }`. It no
  longer reports an item that the code reaches only through such an import.
- `cargo fallow visibility` now resolves an external path in the body of an
  exported `macro_rules!` macro in each crate that can call the macro. It no
  longer reports an item that only such a path names.
- `cargo fallow boundaries` follows the same imports. An item rule or a glob
  re-export rule can thus report a use that it did not find before.

- `cargo fallow agent install` and `cargo fallow hooks install` keep the file
  mode of `AGENTS.md`, `.claude/settings.json` and `.codex/hooks.json`.
  Before, each of these files got the mode `0600`.
- `cargo fallow agent install` writes a new `SKILL.md` without the executable
  bit.

- `cargo fallow visibility` puts an item in `undecided` when a file that does
  not parse can use it. Before, the item got a finding.
- `cargo fallow visibility` puts an item in `undecided` when the code behind a
  macro such as `tonic::include_proto!` can use it. Before, the item got a
  finding.
- `cargo fallow deps` skips the package that declares a file that does not
  parse. Before, it skipped the package whose folder holds the file. It also
  skips a package when an `include!` file, a macro or a function declares it.

- `cargo fallow mutants` now refuses a `--work-dir` inside the workspace, and a
  temporary folder (`TMPDIR`) inside the workspace. Before, the copy of the
  workspace held itself, and the run failed with `File name too long`. A path
  under the `target` folder is valid.
- `cargo fallow mutants` now resolves a `..` after a missing folder in the path of
  `--target-cache`. Before, it could accept a path under the `target` folder of the
  workspace, and it could refuse a valid path.
- `cargo fallow mutants` now builds a new coverage map and starts a new journal
  after a change of the config in the Cargo home, of a `CARGO_BUILD_*`,
  `CARGO_PROFILE_*` or `CARGO_TARGET_*` variable, of `RUSTDOCFLAGS` or of
  `NEXTEST_PROFILE`. Before, it used the map and the results of the old setting.
- The first build of `cargo fallow mutants` now has a time limit of 1 hour, as
  each other build. Before, the command stopped after 10 minutes, and the error
  said that the package does not build.

- `cargo fallow fix` leaves a file that another process changed during the run.
  Before, the command wrote its own text or the old text over that change, with no
  message. After a failed check, it now names the file and exits 2.
- A checkout with CRLF line ends no longer makes a generated script or skill an
  edited file. `cargo fallow hooks install` and `cargo fallow agent install`
  write it again with LF line ends, without `--force`.
- The filter of the agent gate script reads only the shell command. Before, the
  session folder counted too, so `echo $HOME` in a folder below `github` started
  `cargo-fallow`. Run `cargo fallow hooks install --target agent` again to get
  the new script.

- `cargo fallow files` no longer reports a `.rs` template because
  `include_str!` reads a text file in the same folder.
- The advice of `feature-unification-drift` no longer gives a registry
  version. It now names the features to add to the entry, which is also right
  for a path crate and for a git crate.
- `cargo fallow visibility --precise` keeps `test_only: true` from the fast
  check instead of dropping it. Before, the JSON report gave its action
  `auto_fixable: true`.
- A usage error with `--format github-annotations` or `--format github-summary`
  now writes its `::error` command or its summary to stdout.
- A report shows the `baseline` key of `[workspace.metadata.fallow]` as
  written. Before, it showed an absolute path.
- The job summary of the GitHub Action escapes markdown and HTML in the
  message and in the path of a finding.
- The action of a `misplaced-dependency` finding gives the right reason when a
  feature of the package names the dependency. Before, it said that a feature
  cannot name a dev-dependency, but Cargo accepts that.

- `cargo fallow mutants --in-diff` finds the changed lines of a file with a
  space in its path. Before, it listed no mutant for such a file.
- The `run:` line of `cargo fallow tests select` repeats `--map` and
  `--manifest-path`. Before, the printed command stopped or read another map.
- The git calls of `cargo fallow tests` ignore the git variables that a hook
  sets, such as `GIT_DIR` and `GIT_INDEX_FILE`. Before, `tests select` in a hook
  of a linked worktree could select each test.
- The memory guard of `cargo fallow mutants` no longer leaves a process stopped
  when the resume comes at the same time as the stop, or when the run ends
  directly after the stop.

- `cargo fallow files` no longer reports a file that a macro of another file
  declares, as in `macro_rules! modules { () => { mod imp; } }`.
- `cargo fallow files` no longer reports a file that another package compiles
  through a symbolic link.
- `cargo fallow files` no longer reports a file that the code of a doc comment
  includes.
- `cargo fallow files` parses the file of an `include!` call with the edition of its
  crate. Before, it skipped a package of an older edition when the file has a name
  that is a keyword in edition 2024, for example `gen`.

### Security

- The GitLab CI template now runs `cargo install` without `GITLAB_TOKEN` in
  its environment.

## [0.7.2] - 2026-12-24

### Changed

- `cargo fallow boundaries` stops with exit code 2 and the code
  `CARGO_FALLOW_INVALID_CONFIG` when a rule names a package, a group member
  or a module that the workspace does not have. Before, a wrong package name
  gave a warning, and a wrong module path gave no message.

### Fixed

- `cargo fallow deps` and `cargo fallow fix` keep a `[workspace.dependencies]`
  entry when a comment, a rule set to `"off"`, or `--package` hides an
  inheriting member finding. Remove any old baseline entry or root suppression
  comment that worked around this bug.

- A module rule of `cargo fallow boundaries` reads the paths in the arguments
  of a macro call, for example `format!("{}", crate::b::g())`.
- A module rule does not report the path in a visibility, for example `pub(crate)`,
  as a use. The name `r#type` in a rule or in the code is equal to `type`.
- A source rule with `match = "text"` accepts a comment as a pattern, for
  example `// TODO`.
- More module rules for one package no longer make `boundaries` and `check` slower:
  the rules share one read of the package.

- `visibility` now counts an associated function or a method that macro tokens
  name after a macro variable or a qualified type, such as `$t::build()`,
  `<$t>::make()` and `<A as B>::NAME`. Such an item moves to `undecided`.
- `visibility`, `deps` and `boundaries` now read a path with a turbofish in
  macro tokens, such as `Gen::<u8>::fresh()` in `assert_eq!`, as the path
  `Gen::fresh`. Before, `visibility` reported that the method can be private.

- `cargo fallow check --format sarif` reports a failed `stale-baseline` gate
  as a notification, the same as each single command.

- `cargo fallow deps` gives the warning `feature-only-dependency` for a
  dev-dependency that only a feature value such as `key/feature` names. Before,
  `cargo fallow fix` removed the entry and the feature value.
- `cargo fallow deps` counts each crate as used that the code of
  `tonic-prost-build`, `tonic-build`, `prost-build`, `grpc-protobuf-build` or
  `pbjson-build` names. Before, `cargo fallow fix` removed `prost`, for example.
- `cargo fallow deps` keeps a `[dependencies]` entry that only a compile test
  names, in a package with `trybuild`, `macrotest`, `ui_test` or
  `compiletest_rs`. Before, `cargo fallow fix` removed the entry.
- `cargo fallow deps` treats a call of a macro with an `include!`, for example
  `tonic::include_proto!`, as an `include!` call. Before, `cargo fallow fix`
  removed a dependency that only the generated code uses.
- `cargo fallow deps` counts a crate as used when the output of a workspace
  proc-macro names it, in each package that uses the macro. Before,
  `cargo fallow fix` removed the entry.
- `cargo fallow deps` counts a crate as used when an exported `macro_rules!`
  macro of the workspace names it without `$crate`. Before, `cargo fallow fix`
  removed the entry.

- `cargo fallow dupes` reports copies that follow each other directly when the
  next item starts with the same tokens, for example a third `for` loop. Before,
  the report left out the group or its middle copy. A run can report new clone
  groups, and existing groups can change fingerprint or go away. Save the
  duplication baseline again so `--fail-on-stale-baseline` stays in sync.

- `cargo fallow deps`, `cargo fallow visibility`, and `cargo fallow boundaries`
  now read a module file that a macro of the workspace declares, as in
  `macro_rules! modules { () => { mod imp; } }`. The name can also come from the
  call, as in `mod $name;`.
- The commands also read a module file that a function declares, as in
  `fn f() { #[path = "imp.rs"] mod imp; }`.

- `cargo fallow deps` and `cargo fallow check` leave `Cargo.lock` as it was
  when the `feature-unification-drift` rule runs. Before, the `cargo tree`
  runs of the rule created a lock file or changed a stale one.
- Two runs at the same time in a workspace with no `Cargo.lock` no longer stop
  with "cannot remove". Before, the commit gate then let a commit pass with no
  check. Two overlapping runs can still leave a new lock file behind.

- `cargo fallow visibility` and `cargo fallow boundaries` now follow the alias of
  an `extern crate` item, as in `extern crate self as name;`, in each module of
  the crate.
- For `cargo fallow visibility`, a `use` in a function no longer hides a glob
  import, a crate or an item of the module around it.
- A tuple struct that macro tokens name, as in `vec![Id(1)]`, no longer gives a
  finding for its fields. `cargo fallow visibility` puts them in `undecided`.
- `cargo fallow boundaries` no longer reports an import through a module that a
  macro makes.
- An import that `cargo fallow visibility` cannot follow, such as
  `use sys::Socket as SysSocket;` through a re-export in `cfg_if!`, now counts
  as a use of `Socket`.

- `cargo fallow mutants` no longer makes the mutant `{ Default::default() }`
  for the `default` function of an `impl Default` block. That mutant called
  itself, and the report counted the stack overflow as a kill. The mutation
  score of a package with such a function can go down.
- The mutant of `a as u32 >> b` is now `(a as u32) << b`. Before, the mutant
  did not parse and got the status `compile_error`. The mutant now counts in
  the mutation score, and it can survive.

### Security

- The human output of `cargo fallow files`, the `parse-error` file list and
  each warning replace control characters and Unicode line separators with a
  space. Before, a line break in a file name started a new line in the
  output. GitHub Actions reads a line that starts with `::error` as a workflow
  command. Other human sections and error messages still write paths as they
  are.

## [0.7.1] - 2026-12-24

### Added

- `cargo fallow mutants --target-cache <PATH>` reuses compiled dependency
  artifacts across consecutive single-package runs in a workspace. An
  exclusive file lock and per-package cleanup keep the cache isolated.

### Fixed

- `cargo fallow tests select` selects the package when an edit in a function
  and a new function below it are in one git hunk. Before, it did not select a
  new test in such a hunk.
- `cargo fallow tests select` selects the dependent packages for a change in a
  proc-macro crate, in a build dependency, or in a workspace package that one of
  these uses.
- `cargo fallow tests select` writes a correct filter for a test name with `<`
  or `>`. Before, the filter did not match the test.

- `cargo fallow mutants --test-workspace` keeps the journal when
  `--time-budget` or low memory stops the workspace stage. The next run reads
  the package results from the journal and repeats only the workspace stage.
- After a stop in the workspace stage, `workspace_tests.mutants_run` counts only
  the mutants that ran in that stage. `tests_run` no longer counts the package
  tests of the other mutants two times.

- `cargo fallow dupes --baseline` reports a clone group again when a function of
  the saved group gets a new copy. Before, the baseline hid the group when each
  copy was in a function of the saved group.
- A baseline file now has the `tokens` of each copy of a clone group. A change
  of the line breaks then does not make a saved group new. Save the baseline
  again to add the field.

- `cargo fallow visibility` gives `auto_fixable: false` to a finding in a
  `pub use` with a `{...}` group. `cargo fallow fix` counts the finding in
  `skipped`.
- `cargo fallow fix` no longer changes the keyword of a `pub use` group when a
  comment before the group contains a `;`.
- The first line of the `cargo fallow fix` text report counts only the edits
  that the command applied. Before, it also counted the edits that the command
  left out.

- `[workspace.metadata.fallow.rules]` accepts the `rule` name of an `items`,
  `reexports` or `cfg` boundary rule. Before, the run exited 2. A
  `fallow-ignore` comment with such a name no longer gives the warning "names
  no check or rule" (#277).
- A `// fallow-ignore-next-line` comment above a `use` item or an item macro
  hides the finding of an `items`, `reexports` or `cfg` boundary rule. Before,
  the finding had the line of the comment, so the comment did not hide it.
- `cargo fallow api` keeps a `pub use` item when a `#[doc(hidden)]` item is on
  the next line and a comment is at the end of the `pub use` line.

- `cargo fallow mutants --list --no-schema` gives each mutant the tier
  `rebuild`, as a run does. `schema.candidates` is then 0.
- With `--no-schema`, `rebuild.candidates` of a run also counts the mutants of
  the schema operators.

- `cargo fallow mutants --no-schema` gives the status `no_coverage` to a mutant
  of a schema operator that no build compiles. Before, the mutant got the status
  `survived`, and `--fail-on-survivors` failed.
- With `--tier`, `kill_matrix.reasons` names the flag, for example
  ``the run held only the mutants of `--tier schema` ``. Before, the reason named
  the schema tier also when `--no-schema` ran each mutant as a rebuild.
- A `match` arm with a block body and no comma no longer stops the check for
  uncompiled rebuild mutants. Before, one such arm in uncompiled code gave each
  uncompiled mutant of the package the status `survived`.
- With `--test-workspace`, a rebuild mutant runs the workspace tests when only a
  workspace member enables the feature of its code. Before, a mutant of a
  rebuild operator got `no_coverage`.

- A comment that only mentions `@generated` no longer makes a file generated.
  Before, `size`, `complexity`, `dupes`, `files` and `visibility` skipped a
  file with such a comment in its first ten lines. The marker now counts only
  when the comment states that the file is generated, for example
  `// This file is @generated by <x>.`

- With `--test-workspace`, `cargo fallow mutants` runs the workspace tests for a
  schema mutant when only a workspace member enables the feature of its code.
  Before, the mutant got `no_coverage`, and `--fail-on-survivors` could pass on
  a mutant that survives. A mutant that breaks only the workspace build now runs
  as a rebuild.
- With `--test-workspace`, a mutant also runs the workspace tests when the
  package has no test, or when only its doctests run. Before, the mutant got
  `no_coverage`.
- With `--test-workspace`, `doctests_run` and `duration_ms` of a mutant also
  count the package tests, and `schema.moved_to_rebuild` also counts the
  mutants that moved in the workspace build.

- `deps`, `visibility`, `boundaries`, `size`, `complexity` and `dupes` now read
  the file of a `mod name;` in a macro call, such as `cfg_unix! { mod signal; }`.
  Before, `deps` reported a dependency that only such a file uses, and
  `visibility` reported an item that only such a file uses. The other commands
  left the file out with no message. A workspace with such modules can get more
  findings from these commands.
- Each command except `mutants` now reads the files that an `automod::dir!` call
  declares. Before, `files` reported each of them as an unused file.
- `visibility` no longer tells you to make a method private when other modules
  call it through a type in macro tokens, such as a type in `bitflags!`.
- `visibility` no longer tells you to make an item private when code uses it
  through a glob import of another module. The import leaves out a private item.
- `visibility` no longer reports a `pub` item under `#[cfg(doctest)]` as dead
  code. The removal of such an item also removes its documentation tests.
- `deps` no longer tells you to move a dependency to `[dev-dependencies]` when a
  test build loads a mock file for the module that uses it, such as
  `#[cfg(not(test))] mod imp;` with `#[cfg(test)] #[path = "mock.rs"] mod imp;`.
- `visibility` now knows each file below a `#[cfg(test)] mod name;` as test code.
  Before, the result depended on the order of the file paths, and some findings
  in test code were missing.

- `cargo fallow deps` no longer reports a `[workspace.dependencies]` entry as
  unused when the member entry has `workspace = true` after a multi-line
  value, or has the key in quotes. A path with that text in it no longer
  counts as inheritance.
- `cargo fallow deps` now reads the code blocks of a file that
  `#![doc = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))]`
  includes. Before, it reported the dev-dependencies that only those blocks
  use.
- `deps` and `visibility` now read the module files that an `include!` file
  declares. Before, they reported the dependencies and the items that only
  those files use. They do not check the items of those files.
- `cargo fallow visibility` no longer reports a function that a glob import
  supplies when a module, or a type with no constructor, in the same scope has
  the same name.
- `cargo fallow visibility` no longer reports a trait when only a glob import
  brings it into scope for a method call.
- `cargo fallow visibility` now reads each attribute inside `cfg_attr(..)`,
  for example `#[cfg_attr(not(test), unsafe(no_mangle))]`. Before, it reported
  such an item as `dead-public`.

- `cargo fallow files` no longer skips packages for a bare `mod` token, a
  `mod $name:ident` matcher, or a `mod #name { ... }` block with no module
  file in macro tokens.

- `cargo fallow dupes` keeps non-overlapping clone instances that share a
  boundary line. Adjacent identical functions before another `pub fn` and
  adjacent `else if` branches now form a clone group. Workspaces with existing
  baselines or strict `threshold` gates can see new adjacent clones and may
  need to save the baseline again.
- `cargo fallow dupes --threshold` rejects non-finite (`NaN`, `inf`, `-inf`)
  and negative values with exit code 2 instead of disabling the threshold gate.
- `[workspace.metadata.fallow.dupes].threshold` rejects negative values with
  exit code 2 in `dupes` and `check`.

- Each JSON report of an analysis command now writes `protocol_version` (`1`) as
  its first member. The MCP server of fallow 4.0.0 then accepts the report.
  Before, `fallow mcp-server` refused each report with
  `FALLOW_MCP_PROTOCOL_MISMATCH`.

- `cargo fallow visibility` no longer reports a constant, unit struct or unit
  variant that code matches only as a bare identifier pattern through a glob
  import.

### Performance

- `cargo fallow mutants` shares one Cargo target folder across the clean,
  coverage, and schema builds of a run so external dependencies compile once.

## [0.7.0] - 2026-12-17

### Added

- `cargo fallow tests map` runs each test of the workspace one time with
  coverage and writes a map from each function to the tests that run it.
  `cargo fallow tests select` reads the map and prints the tests that the
  changes since the map commit can affect, also as a nextest filter
  expression. See `docs/test-selection.md`.

### Fixed

- `cargo fallow mutants` now keeps each Cargo variable with a hyphen in its
  name, for example `CARGO_BIN_EXE_demo-cli`. The `cargo-fallow` binary is now
  the compiler wrapper, so a build no longer goes through `/bin/sh`. Before,
  the clean build failed on a host where `/bin/sh` is Dash.
- On Windows, `cargo fallow mutants` now uses the same compiler wrapper as on
  Unix. The coverage flags reach only the selected package. The `rustflags` of
  the project and the flags of the tool no longer replace each other.

- When `cargo fallow mutants` cannot list the test binaries, the error now
  gives the reason. It names the time limit, the stop by the memory guard, or
  the exit code of `cargo nextest list` or `cargo metadata`. Before, a timeout
  looked the same as a compile error.

## [0.6.0] - 2026-12-09

### Added

- `cargo fallow mutants --exclude <ID>` runs no test with the mutant of that id
  and gives it the status `excluded`. No gate counts an excluded mutant. The
  flag can repeat. Thanks @arvidtorbjoernsen for the contribution.

- `cargo fallow mutants` now generates return-value mutants for references,
  arrays and `impl Iterator`. It also mutates match guards in matches with no
  catch-all arm. It adds `deleted-struct-field` for struct expressions with a
  base, and mutates closure bodies in `const` and `static` items. Thanks
  @arvidtorbjoernsen for the contribution.

- `cargo fallow mutants --kill-matrix` runs each selected test of a mutant to
  its end and records every test that kills it. Each row gets `killers`, and
  the report gets `kill_matrix` with per-test kills, unique kills, and
  redundant test candidates. An incomplete matrix gives no candidate. Thanks
  @arvidtorbjoernsen for the contribution.

- `cargo fallow mutants --kill-matrix` adds `own_lines` to `kill_matrix`: the
  number of lines outside test code that only each test executes. The human
  output shows the count beside each candidate. Thanks @arvidtorbjoernsen for
  the contribution.

- The kill matrix gives a removal proposal: the tests to remove together, and
  for each one the kept tests that kill its mutants. `--keep <TEST>` keeps each
  test whose name contains the value.
- Each test of the kill matrix gets its time. `--weight time` picks the kept
  tests by the mutants that they kill for each millisecond of their time.
- `cargo fallow mutants --from-report <PATH>` makes the proposal again from the
  JSON report of a `--kill-matrix` run, with other `--keep` or `--weight`
  values. It compiles nothing and runs no test. Thanks @arvidtorbjoernsen for
  the contribution.

### Changed

- cargo-fallow now uses `fallow-report-protocol` 3.44. The dependency tree no
  longer contains the unmaintained `chrono` crate.

- `cargo fallow mutants --kill-matrix` keeps the kill matrix complete when a
  timeout, runtime error or flaky mutant has a known set of selected tests.
  The report lists those mutants in `kill_matrix.undecided` and their tests in
  `kill_matrix.inconclusive`. Inconclusive tests are not candidates, and the
  removal proposal keeps each one with kills. Thanks @arvidtorbjoernsen for the
  contribution.

- `cargo fallow mutants --kill-matrix` keeps the kill matrix complete when
  `--exclude` names a mutant that the coverage map selects tests for. Only those
  tests are inconclusive, as for a timeout, and the other tests can be
  candidates. Without a map, or when the map selects each test, the matrix is
  still incomplete. Thanks @arvidtorbjoernsen for the contribution.

### Fixed

- The coverage map of `cargo fallow mutants` gives the profile of a test that
  starts a binary with an empty environment to that test. Before, a test that
  ran at the same time could take the profile. A mutant that the binary test
  kills could then survive. Thanks @arvidtorbjoernsen for the fix.

- `cargo fallow mutants` no longer treats an `x @ pat` match arm as a
  catch-all. A match with no other catch-all arm no longer gets deleted arms
  that do not compile. Thanks @arvidtorbjoernsen for the fix.

- `cargo fallow visibility` no longer reports `dead-public` for an item that
  only a format string captures, as in `format!("{label:>width$}")`. A string
  in macro tokens or an attribute now counts its captured names. Thanks
  @arvidtorbjoernsen for the fix.

### Security

- cargo-fallow now uses `serde_json` 1.0.157, which fixes RUSTSEC-2026-0649
  and RUSTSEC-2026-0650.

## [0.5.0] - 2026-11-19

### Added

- `cargo fallow visibility` now counts a name in the `quote!`,
  `quote_spanned!`, `parse_quote!` and `parse_quote_spanned!` tokens of a
  helper crate of a proc-macro crate. A helper crate is a workspace library
  in the normal dependencies of the proc-macro crate or of another helper
  crate.
  The name counts in the crates that can call the macro, as for the
  proc-macro crate itself. A dev-dependency, a build-dependency and the test
  code of a helper crate give no credit. A name in a string that
  `syn::parse_str` or `TokenStream::from_str` parses still gives no credit.

### Changed

- `cargo fallow fix` keeps an unused entry for a person only when the crate
  of an external macro and the entry depend on each other in the resolve.
  Before, any external macro in a target of the table kept the entry. For an
  entry that is now auto-fixable for this reason, the edit is guarded:
  `fix` runs `cargo check` before and after the edits, and leaves out the
  edit when a compiler error names the crate of the entry. Such an edit has
  `guarded: true`, and a left-out edit has a `skip_reason` and a
  `diagnostic`. When the workspace does not build before the edits, `fix`
  leaves out only the guarded edits, with the `skip_reason`
  `build_fails_before`. When it builds only without `--all-features`, the
  `skip_reason` is `all_features_fail_before`. An entry in a
  `[target.<platform>.*]` table is never guarded and stays for a person.

### Fixed

- The `cargo check` of `cargo fallow fix` now runs with `--all-features`
  first, as the docs say. Before, cargo rejected the flag, so the check
  always used the default features.

- The name resolution no longer runs out of memory or stack on a module that
  declares many child modules with glob imports in a cycle, as the generated
  bindings of `web-sys` do. Each glob import now resolves its path one time
  before the first lookup. `cargo fallow deps` and `cargo fallow visibility`
  now finish on the `wasm-bindgen` workspace.

## [0.4.0] - 2026-11-17

### Added

- `cargo fallow deps` reads the `ignored` lists in
  `[package.metadata.cargo-machete]` and `[workspace.metadata.cargo-machete]`,
  as it does for cargo-shear. A workspace can move from cargo-machete with no
  change to its lists.

- Each phase of `cargo fallow check` writes its time to stderr when it ends,
  for example `Finding clones: 10.2 s`. The phases run in parallel, so a CI
  log now shows which phase takes the time. The `files`, `boundaries` and
  `dupes` commands write the time of their main phase. `--quiet` hides these
  lines. (#147)

- `cargo fallow check` and `cargo fallow boundaries` write the time of the
  item, re-export and cfg rules as a separate phase,
  `Checking the boundary rules on the module graph`. (#155)

### Fixed

- `cargo fallow visibility` gives the keyword change as the step of an
  `unnecessary-restricted-visibility` finding on an item that exists only in
  test builds, for example a `#[cfg(test)] pub` helper or an item in a
  `#[cfg(test)]` module. `cargo fallow fix` applies it. The step no longer
  tells you to put `#[cfg(test)]` on an item that already has it. Such a
  finding has `test_only: false`, and the human output no longer adds
  "(only tests use it)".

- A function with an attribute macro named `bench` from a crate, for example
  `#[gpui::bench]`, is no longer a test. This applies to `cargo fallow deps`,
  `visibility`, `mutants`, `boundaries` and the other structure checks. Only
  `#[bench]` and `#[test::bench]` are the built-in bench attribute. Before,
  `deps` could report the crate of such a macro as "used only by unit-test".
  Its advice to move the crate to `[dev-dependencies]` can break the build.

- `cargo fallow visibility` no longer reports `dead-public` for an item that
  only the output of a proc-macro uses. A name in the `quote!` tokens of a
  proc-macro crate now counts in each crate that depends on the proc-macro
  crate. The name also counts in each crate that depends on a crate that
  re-exports the macro. These crates can call the macro. The name also counts
  in the workspace crates that these crates depend on. A name match of this
  kind puts the item in `undecided`. Some candidates with a common name thus
  move from `findings` to `undecided`.
- A name that the `quote!` output only defines, for example the name after
  `fn` or a field declaration, is no use. The tokens of a `quote!` in the
  test code of a proc-macro crate also count only in that crate.
- The command does not read names in a string for `syn::parse_str` or
  `TokenStream::from_str`. It also does not read the `quote!` tokens of a
  helper library crate. `docs/visibility.md` lists these limits.

- The module graph and `cargo fallow mutants` now read each file that a
  `#[cfg_attr(cond, path = "x.rs")] mod name;` declaration can load. Before,
  `deps` reported a dependency that only a platform file uses, and
  `visibility` did not see the uses in such a file.
- A file from `cfg_attr(test, path = "x.rs")` is test code. `deps` counts its
  uses as test uses, and `mutants` makes no mutants in it.
- `size`, `complexity`, `dupes` and `boundaries` also read these platform
  files. Their file counts can go up, and they can report new findings in
  these files.

- `cargo fallow fix` no longer removes an unused dependency entry with an
  exact version (`=`) or an upper bound (`<`, `<=`, `~`) when another package
  in the resolve uses the same crate. The entry can pin the version for that
  package. When another entry that `fix` keeps has the same requirement,
  `fix` still removes the entry.
- `cargo fallow fix` no longer removes an unused dependency entry when a
  target of that table uses an attribute macro, or calls a macro in the place
  of an item, from a crate outside the workspace by a path. For example,
  `#[gpui::bench]` writes `criterion::` paths that the command cannot see.
  `deps` still reports the entry, and the action tells why `fix` keeps it.

- The module walk now reads a `path` value that is a raw string, such as
  `#[path = r"plat/imp.rs"]`, and resolves the escapes of a `path` value like
  rustc. Before, `deps` reported a dependency that only such a file uses, and
  `fix` removed it.
- A `path` attribute on an inline module now sets the folder of the modules
  in it, like rustc: `#[path = "imp"] mod outer { mod inner; }` loads
  `imp/inner.rs`. Before, the walk read `outer/inner.rs`, and `files` skipped
  the package.
- The walk also reads `\` in a `path` value as a folder separator when the
  file with the `\` in its name does not exist. A dependency that only a
  Windows file uses then counts on each host.
- A `cfg_attr` condition that no build makes true, such as `any()`, now adds
  no module file. A condition that each build makes true, such as `all()`,
  now replaces the default file, so `files` reports that file.

- `cargo fallow fix` no longer removes an unused dependency entry when a
  target of that table uses a one-name attribute macro, or calls a one-name
  macro in the place of an item, that an import brings from a crate outside
  the workspace. The rule also applies to a rename of the crate and to
  `#[macro_use] extern crate`. For example, `use wasm_bindgen::prelude::*;` and
  `#[wasm_bindgen] pub async fn` write `wasm_bindgen_futures::` paths that the
  command cannot see. `deps` still reports the entry, and the action tells
  why `fix` keeps it.

- A `dupes` baseline now keeps a saved clone group after an edit inside its
  copies. The baseline entry of a clone group saves the file, the lines and
  the functions of each copy. A group with a new fingerprint matches a saved
  group when each copy is in the same file and functions. Save the baseline
  again to add this data. See
  [Clone groups in a baseline](docs/structure.md#clone-groups-in-a-baseline).
- A baseline no longer hides a new identical copy of a saved clone group. A
  group with more copies than its saved entry is new duplication.

- `cargo fallow init` now prints the `[workspace.metadata.fallow]` tables that
  `--write` gives, with the keys that `Cargo.toml` already has, in the order
  of the file. Before, the output left out the existing keys.
- The `baseline_findings` field of `init` is now the number of entries in the
  baseline file. Before, it was the number of findings, and a clone group of
  `dupes` has one entry for all its copies.
- `cargo fallow init` now reports the `baseline` path that `Cargo.toml`
  configures. Before, the output without `--write` always gave
  `fallow-baseline.json`.
- `cargo fallow init` without `--write` now exits `2` for a manifest that
  `--write` cannot edit, or for a `baseline` key that `--write` rejects.
  Before, it printed tables that `--write` could not write.

- The description of the `error-severity-findings` gate now says that it
  counts the `error` findings of `deps` only. The `error` findings of the
  other checks count for the gate of their own check, for example
  `duplication-findings`.
- The `--help` text of `--quiet` now says that the flag hides only the
  progress lines on stderr. Warnings stay, and the report on stdout does not
  change.

### Performance

- The Linux release binaries use the mimalloc allocator. The allocator of
  musl was slow when the checks ran in parallel threads. On a 2-CPU Linux
  machine, `cargo fallow check` on the fallow workspace now takes 22 s
  instead of 4.5 minutes. The output does not change. (#147)

- The boundary check builds the module graph at most one time for the item,
  re-export and cfg rules. When `cargo fallow check` also runs the
  dependency or the visibility check, these rules read the graph of that
  check, so the run builds no extra graph. The source rules read and parse
  their files on parallel threads. On the fallow workspace with 2 CPUs,
  `cargo fallow check` takes about 9 s instead of about 12 s, and
  `cargo fallow boundaries` on a laptop takes 2.4 s instead of 5.4 s. The
  findings do not change. (#155)

- The GitHub Action accepts `sarif-output: when-needed` to skip the additional SARIF analysis for clean checks that do not request SARIF output, annotations or code-scanning uploads. The default outputs and diagnostics for runs with findings stay unchanged.

## [0.3.0] - 2026-11-05

### Added

- `cargo fallow hooks install --target agent` installs a gate for Claude Code
  and Codex. The gate blocks a `git commit` or a `git push` of the agent when
  `cargo fallow check` finds a new finding in the changed files, and it lists
  each finding. A finding that the base commit already has does not block. An
  error of the tool does not block.
- `cargo fallow hooks install --target git` installs the same check as a git
  pre-commit hook. `hooks uninstall` removes the files, and `hooks status`
  shows them. `--format json` gives the `hooks` and `hooks-status` documents.
- The `cargo-fallow` skill in `skills/cargo-fallow/SKILL.md` tells a coding
  agent how to run each command, read the JSON output and fix the findings
  after a block of the gate.
- `cargo fallow agent install` sets up a repository for coding agents in one
  step: a guide block in `AGENTS.md`, the `cargo-fallow` skill for Claude Code
  and Codex, and the commit gate. `agent status` shows the parts, and `agent
  uninstall` removes them. `cargo fallow init --agents` runs `agent install`.
- The `cargo-fallow` skill has a Codex interface file,
  `skills/cargo-fallow/agents/openai.yaml`, with its display name and a
  default prompt.
- `cargo fallow api --public-crate <CRATE>` replaces `public-crates` for one
  run. `--all-published` reads each published library and ignores the table.
- `consumers` of `[workspace.metadata.fallow.visibility]` lists the manifests
  of separate workspaces whose code uses the items of the workspace, for
  example `fuzz/Cargo.toml`. A use in their code counts, so `visibility` does
  not report an item that a fuzz target calls, and `fix` does not narrow it.
  Without the key, `fuzz/Cargo.toml` is a consumer when it exists. The `fix`
  guard also checks each consumer workspace.
- A `boundaries.sources` rule reports an `allow` entry whose file has fewer
  matches than `max`, with the actual count. The finding has the kind
  `allow-entry`, so the list stays exact.
- An `allow` entry takes `require = ["pattern"]`. The entry then passes only
  when the file contains each required pattern.

### Changed

- `cargo fallow init --ci github` writes `fallow-rs/cargo-fallow@v0` in the
  workflow. Before, it wrote `@main`, which runs the action of the newest
  commit and not of a release. `v0` is the newest 0.x release.
- A `dead-public` finding and a finding with `test_only: true` are no longer
  `auto_fixable`. A smaller keyword on such an item makes the compiler report
  dead code. A `dead-public` finding has a second action, `remove-item`.

### Fixed

- `cargo fallow fix` no longer stops the whole run for one edit that adds a
  compiler warning or error. It leaves out that edit, applies the others and
  exits 0. Each left-out edit has a `skip_reason` (`compiler_error` or
  `compiler_warning`) and the compiler message in `diagnostic`. A message that
  names no item leaves out the edit at a line of its spans, or else the edits
  of its file.
- The `fix` guard now counts a new `dead_code` warning, so an edit that makes
  the compiler report dead code is left out.
- `cargo fallow api --base <REF>` now reads the same libraries that
  `visibility` treats as an external API. When `public-crates` of
  `[workspace.metadata.fallow.visibility]` is set, the command reads only the
  libraries that `public-crates` and `exclude-crates` name. A narrowed item of
  an internal crate is then no `removed` finding.
- The GitHub Action and the GitLab CI template now work with a jq that ends
  each line with CRLF, as jq on Windows does. The gate outputs, the
  annotation count, the job summary and the GitLab note pages no longer keep
  a CR. With bash 3.2, the GitLab comment step could loop without end. A
  comment compare now ignores each CR. The script tests run a second time
  with such a jq.

## [0.2.0] - 2026-11-05

### Added

- `cargo fallow fix` formats each changed file with `rustfmt` when `rustfmt`
  formatted it before the edits, so `cargo fmt --check` still passes.

- `cargo fallow fix --only <CHECK>` and `--skip <CHECK>` limit the edits to
  some checks. The values are `deps` and `visibility`. Each flag takes a list
  with commas and can repeat. A `--skip` of both checks exits 2.

- `[workspace.metadata.fallow.complexity] cyclomatic-policy = "flat-match"`
  counts a flat `match` as one decision for the `max-cyclomatic` limit. A
  flat `match` has no guard and no decision in an arm, for example a lookup
  table. A finding then has `standard_cyclomatic` with the standard count.
  The default stays `standard`, and the health score does not change.

- `cargo fallow visibility` has the `--public-crate` flag and the
  `public-crates` key of `[workspace.metadata.fallow.visibility]`. When they
  name libraries, only those libraries are an external API. Each other
  library gets each rule, also when a registry can publish it. A name can
  have `*` as a glob. fallow for TypeScript names the same option
  `publicPackages`.

- `cargo fallow complexity --coverage <LCOV>` and `cargo fallow check
  --coverage <LCOV>` give each function a CRAP score from its cyclomatic
  complexity and its line coverage. A function at or over
  `[workspace.metadata.fallow.complexity] max-crap` (default 30) is a
  `complexity-crap` finding. `--coverage-root <PATH>` maps the `SF` paths of
  an LCOV file from another machine.

- `[workspace.metadata.fallow.dupes] production = true` and
  `cargo fallow dupes --production` leave test code out of the clone search.
  Test code is a test target, a test module and an item with a test
  attribute, for example `#[cfg(test)]` or `#[test]`. The line counts and the
  `threshold` then count only production code. The default stays `false`.
  `--no-production` keeps test code.

- `cargo fallow check` accepts `--base <REF>` and `--staged`, and gives them to
  the size check. The `file-growth` gate then runs, and `--fail-on-issues`
  enforces it, so one `check` run covers each gate.

- A `boundaries.sources` rule takes `scope = "production"`. The rule then
  skips test targets, test modules and items with a test attribute, for
  example `#[cfg(test)]` or `#[test]`.
- A `boundaries.sources` rule takes `allow = [{ path, max }]`. A listed file
  passes up to `max` matches of the rule. Each match over `max` is a finding.

- The GitHub Action passes the `base` input to `check` as `--base`, so the
  `file-growth` gate runs in a `check` step.

- `cargo fallow boundaries` has item rules
  (`[[workspace.metadata.fallow.boundaries.items]]`) and glob re-export rules
  (`[[workspace.metadata.fallow.boundaries.reexports]]`). An item rule keeps
  the code of some packages from a workspace item, with the path resolved
  through `use`, aliases and re-exports. `allow-via` keeps a use through a
  named module allowed. A glob re-export rule finds a `pub use <path>::*`
  that reads a denied crate or module. The findings have the kinds
  `item-path` and `glob-reexport`, and the summary counts the uses that do
  not resolve in `unresolved`.

- `cargo fallow api --base <REF>` reports the public API changes of each
  published library between the merge base of the ref and HEAD: `added`,
  `removed` and `changed` items, and `crate-added`, `crate-removed` and
  `feature-removed`. The `api-removals` gate counts a removal when the
  breaking part of the version did not change. The GitHub Action runs it with
  `command: api` and the `base` input.

- `[[workspace.metadata.fallow.boundaries.cfg]]` rules list `cfg` builds,
  for example `builds = [["test"], ["test", "miri"]]`. For each build, the
  rule reports a path from code that the build compiles to an item that the
  build does not compile. The kind is `cfg-path`. An option that no build
  names is unknown, and then the rule gives credit.

- `cargo fallow deps` has the opt-in `feature-unification-drift` rule. For each
  member that `unify-features` in `[workspace.metadata.fallow.deps]` names, it
  compares the features that `cargo build -p <member>` and
  `cargo build --workspace` turn on for each shared crate. Each finding names
  the crate, the version and the features that only one build turns on.

### Changed

- The SARIF level of a finding now follows its severity: `error` gives
  `error`, and `warn` gives `warning`. Before, an `error` finding was a
  SARIF `warning` when its gate was not enforced. A gate flag no longer
  changes the level. This is the same rule that fallow uses.
- A `deps` warning, for example `unused-optional-dependency`, is now a SARIF
  `warning`. Before, it was a SARIF `note`.
- The `github-annotations` and `github-summary` formats and the GitHub Action
  use the same level. A surviving mutant is now always an `error`.

- With `code-duplication = "off"`, the `duplication-threshold` gate still
  judges the percentage, and the output has no clone group. A workspace can
  now gate the percentage without a warning for each clone group. Before, the
  rule at `off` removed the gate too. A workspace that used `off` to drop the
  gate must now remove `threshold` from `[workspace.metadata.fallow.dupes]`.

### Fixed

- `cargo fallow mutants` now gives `--locked`, `--offline` and `--frozen` to
  each cargo call in the copies: the builds, the test lists, the doctests and
  the `cargo metadata` calls. Before, only the first `cargo metadata` call got
  the flag, so a build in a copy could use the network. With `--offline` or
  `--frozen`, these calls and the test runs also get `CARGO_NET_OFFLINE=true`.

- `cargo fallow visibility` no longer reports a type that the signature of an
  item that stays `pub` names, for example the return type of a `#[napi] pub
  fn`. Before, the `pub(crate)` change made rustc warn with
  `private_interfaces`.
- `cargo fallow visibility` gives credit to an intra-doc link in a doc
  comment, a `#[doc]` attribute or an included documentation file. The link
  is a use from the module of the documentation, so `fix` no longer breaks
  `cargo doc`. The trace shows the use as `doc-link`.
- `cargo fallow deps` counts an intra-doc link to a dependency as a use.

- `cargo fallow visibility` no longer reports `unnecessary-public` for a
  `#[cfg(test)] pub` item in a private module. There, `pub` already gives
  crate visibility, and `clippy::redundant_pub_crate` rejects `pub(crate)`.
  When only its own module uses the item, the check reports
  `unnecessary-restricted-visibility`, so `fix` makes it private.
- `cargo fallow visibility` no longer reports an item that a `use` with a
  written visibility re-exports, for example `pub(crate) use self::item as
  alias;`. rustc rejects the re-export of a private item.

- `cargo fallow visibility` reads more forms of intra-doc links: a `Self::`
  path (also in the documentation of a field or a variant), a turbofish such
  as `Gen::<u8>::new`, an indented paragraph, and an included file with a
  path from `env!("CARGO_MANIFEST_DIR")` or from more than one `concat!`
  literal.
- `cargo fallow visibility` no longer reports a type that macro tokens name
  when the macro can write a `pub` item: the tokens hold `pub` or a `vis`
  fragment.

- `cargo fallow fix` leaves out an edit that adds a compiler warning, the same
  as an edit that adds an error. Before, a workspace that builds with
  `-D warnings` could break after `fix` exited 0. A new `dead_code` warning
  does not count, because a `dead-public` edit shows the dead code on
  purpose.

- The GitHub Action fails the step when `base: auto` cannot read the base
  commit and the command needs the base for a gate (`check`, `size` and
  `mutants`). Before, the action wrote a notice and ran with no base, so the
  growth gate passed without a check. A run with no pull request base and no
  push stays a notice.

- The description of the GitHub Action now has fewer than 125 characters, so
  the GitHub Marketplace accepts the action.

- The GitHub Action and the GitLab template no longer post a first pull
  request comment or merge request note for a clean run. A clean run still
  updates an old comment, and an unchanged comment gets no update.

### Performance

- `cargo fallow check` parses each file one time for the module graph and the
  `files` check. Before, the `files` check read and parsed each file a second
  time. On a large workspace, the run uses about 14% less CPU time. The output
  does not change.

- The bracket scan of intra-doc links is linear in the length of the text. A
  text with many open brackets no longer takes seconds.

- The memory of `cargo fallow visibility` now grows about linearly with the
  source size. A field access, a method call or a name in macro tokens gave
  one credit to each item with the name, so a generated file with many fields
  of one name needed memory for each pair. Each name now keeps its items once.
  On a generated 5 MB file, the peak memory goes from 8.9 GB to 1.5 GB, and
  the time from 33 s to 1.5 s.

## [0.1.0] - 2026-11-04

### Added

- Each command that reads the workspace with `cargo metadata` accepts
  `--locked`, `--offline` and `--frozen`: also `visibility`, `files`,
  `boundaries`, `size`, `complexity`, `dupes` and `mutants`. `init` accepts
  `--locked` and `--frozen` too.
- The `deps` rule `unused-feature` reports a feature of a `publish = false`
  package that turns on nothing, and that no other feature, no member, no
  target and no file of the repository names. It is a warning.
- `cargo fallow check --hotspots` ranks the files that are complex and change
  often, by git churn times complexity density. `--file-scores` adds the
  maintainability index of each file. `--save-snapshot` saves the health
  score, and `--trend` or `--trend-from` compares a run with a snapshot.
- `ci/gitlab-ci.yml` is a GitLab CI template. The job writes the code quality
  report of the merge request widget, and with `CARGO_FALLOW_COMMENT` posts or
  updates one merge request note with the markdown report.
- `--trace` shows why a check keeps or reports one item.
  `visibility --trace <crate>::<path>` lists each use and each credit of an
  item, with the verdict. `deps --trace <dependency>` lists each declaration
  and each use site. `dupes --trace <fingerprint>` lists the instances of one
  clone group. The JSON documents have the kinds `visibility-trace`,
  `deps-trace` and `dupes-trace`.
- `cargo fallow check --format badge` writes an SVG badge with the health
  grade, or a `no score` badge for a run with no score.
- The GitHub Action has the inputs `changed-since`, `auto-changed-since`,
  `baseline` and `save-baseline`, and `comment` posts or updates one sticky
  pull request comment with the gates and the findings.
- `cargo fallow init` prints the configuration tables with the limits at the
  current maximum, and saves the current findings as a baseline. `--write`
  adds them to the root `Cargo.toml`. `--ci github` prints a workflow. The
  `baseline` key of `[workspace.metadata.fallow]` names the baseline of each
  run.
- `cargo fallow explain <rule>` gives the meaning, an example and the fix of a
  rule, also as JSON. `--explain` adds `_meta` with the rules of the findings
  to the JSON report of `check` and of each static command.
- One suppression model for each check: `// fallow-ignore-next-line <kind>`
  now also works for `visibility`, `size`, `boundaries` and `files`,
  `// fallow-ignore-file <kind>` hides the findings of a file, and
  `# fallow-ignore-next-line <rule>` in `Cargo.toml` hides a `deps` finding.
  A comment that hides no finding gives a `stale-suppression` warning, and
  each report has a `suppressed` count.
- `cargo fallow check` reads the workspace and reports the parse gates.
- `cargo fallow mutants` runs mutation tests with schemata and coverage
  selection.
- `cargo fallow deps`, `visibility`, `boundaries`, `size`, `complexity` and
  `dupes` report native checks of the workspace.
- JSON, SARIF and human output, with exit codes 0, 1 and 2.
- Each release archive has an Ed25519 signature (`.sig`). The GitHub Action
  installer checks it before the SHA-256 and fails closed. The installer now
  downloads the archive names that the release workflow writes.
- `cargo fallow fix` removes each unused dependency entry and moves each
  misplaced entry to `[dev-dependencies]`. `--dry-run` shows the edits. The
  edit keeps comments, and a failed load after the edit writes back the old
  bytes. The `deps` actions that `fix` applies now have `auto_fixable: true`.
- `cargo fallow fix` also narrows the visibility keyword of each `visibility`
  finding. It runs `cargo check --workspace --all-targets` before and after
  the edits, and writes back each file when the check after the edits fails.
  The `change-visibility` actions now have `auto_fixable: true`.
- `cargo fallow files` reports each `.rs` file in a target folder that no
  target compiles, with the rule `unused-file` and the gate `unused-files`.
  `check` runs it by default.
- `boundaries`, `size`, `complexity`, `dupes` and `mutants` accept
  `--fail-on-issues` as their gate flag. The older gate flags stay. The GitHub
  Action now gives `--fail-on-issues` to each command.
- `check`, `deps`, `visibility`, `boundaries`, `size`, `complexity` and
  `dupes` accept `--changed-since <REF>`. The report keeps only the findings
  in the files that changed since the fork point of the ref. The JSON report
  has a `changed_since` member.
- `--save-baseline <PATH>` and `--baseline <PATH>` on the same commands. A run
  with a baseline leaves out the saved findings, and the
  `stale-baseline` gate (`--fail-on-stale-baseline`) fails on an entry with no
  finding.
- `cargo fallow schema` prints the JSON Schema of each JSON document, and
  `docs/output-schema.json` holds a copy. A test fails when the two differ.
  The `check` report now has `schema_version` 1, the same as each other
  report.
- `--package <NAME>` (`-p`) on `check` and the static commands keeps only the
  findings of the named workspace members. The analysis still reads the whole
  workspace. An unknown name exits 2.
- `--format compact` gives one line for each finding,
  `path:line:col: rule: message`, and `--format markdown` gives a gate table
  and one table for each check. Each command has both formats, except `fix`
  and `mutants --inspect`.
- `[workspace.metadata.fallow.rules]` sets a rule to `error`, `warn` or `off`.
  The severity, the SARIF level and the gate count of its findings follow
  the level.
- `--format github-annotations` writes GitHub workflow commands, at most 50,
  the errors first, with paths from the repository root.
  `--format github-summary` writes a GitHub job summary. The annotations are
  the same text as the jq filter of the GitHub Action, and the summary shows
  the same in GitHub.

### Changed

- A finding that counts for a gate has the severity `error`: each finding of
  `files`, `visibility`, `boundaries`, `size`, `complexity`, `dupes` and the
  surviving mutants of `mutants`. Before, these findings had `warn` and still
  failed their gate. A rule set to `warn` in the rules table keeps the finding
  as a warning, and the warning does not fail the gate. The rules table
  cannot change `surviving-mutant`.
- The `visibility` rule ids are kebab-case in each output format:
  `dead-public`, `unnecessary-public` and `unnecessary-restricted-visibility`.
  The rules table, `kinds`, a suppression comment and `cargo fallow explain`
  still take the snake_case form. The finding ids did not change, so a saved
  baseline still matches.
- `visibility`, `check` and `fix` treat the exported items of a library that
  a registry can publish as an external API. They get no `dead_public` or
  `unnecessary_public` finding, and `fix` does not narrow them. A library with
  `publish = false` and a binary keep each rule. `cargo new` writes no
  `publish` key, so add `publish = false` to a library that no registry gets,
  to keep the old result. Each item that the API of a published or excluded
  library uses is now live.
- The reference for each command moved from the README to `docs/`. The
  README is now an overview with a logo. The `docs` address of
  `cargo fallow explain` and `_meta.docs` point to the new pages.

### Fixed

- The human output of `check` ends with the gates that fail and a next step.
  The gate block lists files only for the `parse-error` gate. The size
  section names `cargo fallow size --base <ref>`, a command that runs, and
  the dupes section no longer says "No clones found" when a baseline hides
  each clone group. `fix`, `init` and `explain` list only `human` and `json`
  in the help of `--format`.
- `fix` honors the rules table: a rule at `off` gets no edit. `fix` takes
  `--package` (`-p`) to keep only the edits of the named members. When the
  workspace does not build before the edits, the help names the next step.
- `size` skips a file whose first lines hold an `@generated` comment, as the
  `complexity`, `dupes`, `files` and `visibility` checks do.
- `init` does not write `max-file-lines`, because a larger limit only turns
  off the growth rule of `size`. Without `--write`, `init` no longer says
  that a baseline holds findings, and `baseline_findings` is `null`.
- The action input `base: auto` now takes the commit before a push on a push
  event. A new branch and a commit that the checkout cannot fetch give no base
  and a notice. The size self-test runs on push again.
- The `fingerprint` of a `dupes` clone group now depends only on the tokens of
  the group. Before, a new token in another file changed it.
- A `#[path]` attribute in an inline module now resolves from the module
  folder plus the inline module names, the same as rustc.
- A large valid source file no longer counts as too deep. The parse stack is
  sized from the nesting depth of the file, not from its size.
- The JSON `severity` of a finding is now `warn`, not `warning`. The fallow
  JSON output and the shared `GateStatus` use `warn`. SARIF keeps its own
  `warning` level.
- A `threshold` in `[workspace.metadata.fallow.dupes]` no longer fails the run
  on its own. The `duplication-threshold` gate fails the run only with its
  flag, the same as each other gate.
- `cargo fallow visibility` reports no finding in a generated file.
- The `unit_size` penalty of the health score reached its cap on six of
  seven corpus workspaces. Its weight is now 0.2, not 0.5, and
  `formula_version` is 2. `docs/health-score.md` has the data.
- A `check` run without one of the six checks of the health score, for
  example with `--only deps,visibility`, no longer reports a high score. The
  report has no score and no grade, and `health.missing_checks` names the
  checks that the run did not include.
