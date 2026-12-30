# Visibility

`cargo fallow dead-code --only-rules visibility` reports items whose visibility
is larger than their uses need. The command treats the workspace as the only
user of its libraries, with two exceptions:

- A library that a registry can publish: `publish` is not `false` in its
  manifest. Users outside the workspace can use its exported items.
- A library in `--exclude-crate` or `exclude-crates`.

When `--public-crate` or `public-crates` names libraries, only those
libraries and the excluded libraries are an external API. Each other library
is internal, also when a registry can publish it. Use this when a workspace
publishes internal crates only because a published facade crate depends on
them. An empty `public-crates = []` makes each library internal. A name is a
crate name or a package name, and `*` matches any text, for example
`"my-api-*"`. The match is exact, so `my_api` and `my-api` differ: use the
form of the crate name or of the package name. A pattern that matches no
library is an error with the code `CARGO_FALLOW_INVALID_CONFIG`. The flag
replaces the list of the key. `check`, `fix`, `api` and the `unused-feature`
rule of `deps` read the key. fallow for TypeScript has the same option as
`publicPackages`.

The exported items of these libraries are an external API. They are entry
points: they get no `dead-public` or `unnecessary-public` finding, `fix` does
not narrow them, and each item that they use is live. The `pub(crate)`,
`pub(super)` and `pub(in path)` items of a published library still get the
`unnecessary-restricted-visibility` rule. An excluded library gets no
finding. A binary and a library with `publish = false` keep each rule. When a library is not for a registry, set
`publish = false` in its manifest, so that the command checks its public API.

| Kind | Meaning | Change |
| --- | --- | --- |
| `dead-public` | A `pub` item that is not reachable from a root. | Remove the item, or make it `pub(crate)` to let the compiler confirm the dead code. |
| `unnecessary-public` | A `pub` item that only its own crate uses. | `pub` to `pub(crate)`. |
| `unnecessary-restricted-visibility` | A `pub(crate)`, `pub(super)` or `pub(in path)` item that only its own module and its child modules use. A `#[cfg(test)] pub` item that other crates cannot name gets this rule too. | Remove the keyword. |

Each finding has the `error` severity, because it counts for the gate of
the command. See [Rule severity](adoption.md#rule-severity).

The rule ids are kebab-case in each output format. The snake_case form of
hawk, for example `dead_public`, names the same rule in the rules table, in
`kinds`, in a suppression comment and in `cargo fallow explain`. The finding
ids did not change, so a saved baseline still matches.

```bash
cargo fallow dead-code --only-rules visibility
cargo fallow dead-code --only-rules dead-public --format json --quiet
cargo fallow dead-code --only-rules visibility --production-bin my-cli:my-cli --exclude-crate my_api
cargo fallow dead-code --only-rules visibility --precise
```

| Flag | Meaning |
| --- | --- |
| `--production-bin <PACKAGE:BIN>` | A production binary. The flag can repeat. Without the flag, each binary is a production binary. A build script is a production root too, because each build runs it. Tests, benches, examples and doctests are roots of a different kind. An item that only these roots use has `test_only: true`, except for an `unnecessary-restricted-visibility` finding on a `#[cfg(test)]` item. Such an item already has `#[cfg(test)]`, so its step is the keyword change. |
| `--exclude-crate <CRATE>` | A library whose public items are an external API. The flag can repeat. |
| `--public-crate <CRATE>` | A library whose exported items are an external API. Each other library is internal. The flag can repeat. |
| `--uniform-fields` | When all fields of a struct have the same written visibility, the command changes them as a group. |
| `--only-rules <RULE>,...`, `--skip-rules <RULE>,...` | Select visibility rules (`visibility`, `dead-public`, `unnecessary-public`, `unnecessary-restricted-visibility`). |
| `--report-only`, `--no-findings-gate`, `--fail-on-findings`, `--ci` | Control gate enforcement. Error-severity findings fail by default. |
| `--locked`, `--offline`, `--frozen` | Give the flag to `cargo metadata`. |
| `--changed-since <REF>`, `--base <REF>` | Report only the findings in the files that changed since the fork point of `REF`. See [Changed files](adoption.md#changed-files). |
| `--save-baseline <PATH>`, `--baseline <PATH>`, `--no-baseline`, `--fail-on-stale-baseline` | Save findings, leave out saved findings, or bypass a configured baseline. See [Baselines](adoption.md#baselines). |
| `--package <NAME>`, `-p <NAME>` | Report only the findings of this workspace member. The flag can repeat. See [Packages](adoption.md#packages). |
| `--precise` | Decide the undecided candidates with rust-analyzer. See below. |
| `--trace <CRATE::PATH>` | Show each use and each credit that keeps one item, instead of the report. See [Trace](trace.md). |

You can set `production`, `exclude-crates`, `public-crates`, `uniform-fields`,
`consumers` and `kinds` in the `[workspace.metadata.fallow.visibility]` table
of the root `Cargo.toml`. A flag has priority over the table. A list
flag replaces the list of the table, and `--uniform-fields` turns the option
on. If the table has an unknown key, the run stops with exit code 2 and the
code `CARGO_FALLOW_INVALID_CONFIG`.

```toml
[workspace.metadata.fallow.visibility]
production = ["my-cli:my-cli"]
exclude-crates = ["my_api"]
public-crates = ["my-api", "my-types"]
uniform-fields = true
consumers = ["fuzz/Cargo.toml"]
kinds = ["dead-public", "unnecessary-public"]
```

### Consumer workspaces

`consumers` lists the `Cargo.toml` of each separate workspace whose code uses
the items of the workspace, for example a cargo-fuzz workspace. Each path is
relative to the workspace root. The command reads the members of each
consumer workspace with `cargo metadata --no-deps`, and adds their crates to
the module graph. A use in their code then counts, so the command does not
narrow an item that a fuzz target calls. A consumer crate gets no finding.
A consumer binary is a production root. `--precise` does not decide an item
that consumer code uses, because rust-analyzer does not read that code. A
consumer package with the name of another package gets a warning, and its
uses do not count.

- Without the key, `fuzz/Cargo.toml` is a consumer when the file exists and
  is no member of the workspace. When it does not load, the command
  continues without it.
- `consumers = []` turns off the `fuzz/` default.
- A listed manifest that does not exist or does not load is an error with the
  code `CARGO_FALLOW_INVALID_CONFIG`.
- `cargo fallow fix` also runs `cargo check --workspace --all-targets
  --manifest-path <consumer>` before and after the edits. See
  [Fix](fix.md#fix).

The command uses the syntax and the module graph of the workspace. It counts
the items below as used and does not report them. For most of them, a use can
exist that cargo-fallow cannot find without type information or macro
expansion:

- each item with the name of a method call or a field access, because the
  type of the receiver is unknown,
- each field of a struct that the code makes from a base, as in
  `Config { size: 1, ..base }`, because the base needs each field to be visible.
  The command follows type aliases that a module declares. For example, with
  `type Made = Config;`, the update `Made { ..base }` uses each field of `Config`.
  This covers plain code, macro tokens, proc-macro output and documentation
  code blocks. The command cannot identify the struct when a macro variable
  supplies its name, as in `$name { ..base }`,
- each item with a name in macro tokens, in an attribute or in a
  documentation code block. A string in macro tokens or an attribute can be a
  format string, so its captured names count as uses too. This covers `{name}`
  and a width or a precision `name$`, as in `format!("{label:>width$}")`. An
  attribute string can also hold code: a type, bounds or an expression, as in
  `#[serde(bound = "T: codec::Read")]`. The paths in it count as uses. A
  name in the body of an exported macro counts in each crate that can call it,
- each item with the last name of a path or an import that the command cannot
  follow, for example through a re-export in the body of a macro. An alias
  stands for the name before `as`,
- each item that the output tokens of a proc-macro crate name. See
  [Proc-macro output](#proc-macro-output),
- items of trait impls, `#[macro_export]` macros and proc-macro entry points,
- items under an attribute macro, for example the fields of a
  `#[napi(object)]` struct. FFI export attributes (`#[napi]`,
  `#[wasm_bindgen]` and `#[pyclass]`) always count as attribute macros, also
  when paired with a non-standard derive or wrapped in `cfg_attr`,
- items under `allow(dead_code)` or `expect(dead_code)`, also when the
  attribute is on an enclosing item, module or file. An attribute inside
  `cfg_attr(..)` counts the same as a plain one,
- each trait that is in scope at a use of a name that the trait declares,
  because a glob import can bring the trait into scope,
- each `mod` item and each re-export in the tokens of a macro call, because the
  macro can need its keyword. The items in the file of that module can get a
  finding,
- `pub` items that only a build with `cfg(doctest)` compiles, because rustdoc
  runs the code blocks of their documentation,
- items behind a glob re-export.

An enum keeps `pub` when a `pub use` re-exports its variants, for example
`pub use E::A;`. rustc rejects the `use` when the enum is `pub(crate)`.

Three other uses keep an item at its visibility, because the change would add
a warning:

- A type in the signature of an item that stays `pub`. Parameter and return
  types, field types, bounds, aliases and the members of a trait impl count.
  rustc warns with `private_interfaces` when such a type is less visible
  than the item. For example, an attribute macro keeps a `#[napi] pub fn`
  public, so its return type stays `pub` too.
- The target of an intra-doc link: `` [`path`] ``, `[text](path)`,
  `[text][path]` and `[label]: path`. The link is a use from the module of
  the doc comment. When the documented item stays `pub`, the target stays
  `pub` too, because rustdoc warns with `private_intra_doc_links`. A link
  makes no item live, so an item that only a link names can still be
  `dead-public`. `Self::` in a link names the self type of the `impl` block
  or the documented type.
- A type that macro tokens name, when the macro can write a `pub` item: the
  tokens of the `macro_rules!` body or of the call hold `pub` or a `vis`
  fragment. The output of the macro can hold a `pub` item that names the
  type.

The command ignores `cfg` conditions. It reads the code of each branch. When a
name means one item in one build and another item in another build, each of the
two counts as used. A `use` in the tokens of a macro call, such as `cfg_if!`,
is an import.

The command cannot follow a struct update through a local type alias, an
associated type or an alias that a macro defines.

### Proc-macro output

A proc-macro writes its output tokens into the crate that calls the macro.
The output tokens are the tokens of `quote!`, `quote_spanned!`,
`parse_quote!` and `parse_quote_spanned!` in a proc-macro crate or in a
helper crate of a proc-macro crate. A helper crate is a workspace library in
the `[dependencies]` or the `[target.'...'.dependencies]` of the proc-macro
crate or of another helper crate. For
example, in `macro -> macro-support -> backend`, both `macro-support` and
`backend` are helper crates of `macro`. The proc-macro crate returns the
tokens that its helper crates write. A `[dev-dependencies]` or a
`[build-dependencies]` crate is no helper crate, because the macro does not
call it.

A name in the output tokens counts in these crates:

- the proc-macro crate;
- each crate that depends on the proc-macro crate;
- each crate that depends on a crate that re-exports a macro of the
  proc-macro crate with `pub use` or `pub extern crate`. A re-export of a
  re-export also counts. A glob or a module re-export counts only when its
  path leads to a module with the macro;
- the workspace crates that the crates above depend on, also through other
  crates.

A crate that only depends on a caller cannot name the macro, so the output
does not count in that crate. The output of a helper crate counts in the
crates of each proc-macro crate that uses the helper crate. When two
proc-macro crates use one helper crate, the output of the helper counts for
the callers of both macros.

A path in the output counts as a path from the root module of each crate
that can call the macro. When the path does not resolve there, each name of
the path counts. For example, `Thing::new` counts for each type `Thing` and
each function `new`. A name match puts the item in `undecided`. A common name
in the output, for example a field or a method name, can put items of many
crates in `undecided`.

These names in the output tokens are no uses:

- a `#name` variable. In `#ty::name`, only `ty` is a variable. `name`
  counts as a name of the output, also for an associated function or a
  method;
- a name that the output defines. These are the item names after `fn`,
  `struct`, `enum`, `trait`, `type`, `const`, `static` or `mod`. Parameters,
  field declarations and variant declarations are also definitions. An item
  with a `#name` variable as its name, as in `fn #name(cursor: u8)`, also
  defines its parameters or fields;
- the tokens of a `quote!` in the test code of the proc-macro crate or of
  a helper crate.

A parameter name with an upper case letter first can be a constant, so it
counts as a use. The tokens of a nested macro call, for example
`m!(fn name)`, count as uses.

In the output, a name in a `use a::{b, c}` group is no field or method name.
A method call `.name(..)` counts only for methods, not for fields.

Limits: the command does not read these names, so an item that only they use
can get a finding:

- a name in a string that `syn::parse_str` or `TokenStream::from_str`
  parses. In real macro crates, these strings are often user input or test
  code, so a name in them is no sure use;
- a name in the `quote!` tokens of a library crate that is no helper crate
  of a proc-macro crate.

### Code that the graph does not have

The compiler reads some code that the command cannot read. The JSON report lists
each place in `graph.gaps`:

| `kind` | The code |
| --- | --- |
| `unread-file` | A file that the command cannot read or parse, or a module folder that it cannot access. |
| `opaque-include` | The file of an `include!` call. The path is not a literal, for example `include!(concat!(env!("OUT_DIR"), "/gen.rs"))`, or the command cannot read the file. |
| `macro-include` | The file of a macro that calls `include!`, for example `tonic::include_proto!`. |

This code can name the items of its own crate and the `pub` items of the
dependencies. It can also use the `pub` members of an indirect dependency. The
command puts those items in `undecided`, not in `findings`. `summary.held` counts
them.

If the package has a build script, the code of an `include!` can name only the
dependencies that the build script names as `name::`. `dead-code` dependency
analysis uses the same rule.

The code of a `macro-include` is often alone in its module. It can then name the
items of its own crate only when the build script writes a path with `crate::`,
`super::` or `self::`. When a crate has more than one such call, the code of one
call can also name the module of another call.

### Generated files

The command reports no finding in a generated file, because a code generator
sets the visibility in that file. A file is generated when a comment in its
first ten lines has one of these texts:

- `@generated`
- `AUTOGENERATED FILE. DO NOT EDIT.`
- `Generated by <x>. Do not edit.` or `Generated from <x>. Do not edit.`

The `@generated` marker counts only when the comment states that the file is
generated. These comments make a file generated:

- `// @generated`
- `// @generated by <x>`, also with `from`, `automatically`, `do not edit` or
  `SignedSource<<x>>` after the marker
- `// This file is @generated by <x>.`
- `// Automatically @generated bindings for <x>`
- ``//! `SeaORM` Entity, @generated by <x>``

A `//!` comment can have the same forms, except the marker alone. These
comments do not make a file generated:

- a comment that only mentions the marker, for example
  `// Skips files with an @generated comment`
- a marker in backticks or quotes
- a negation, for example `// This file is not @generated`
- a `///` comment, because it documents one item and not the file

The items of a generated file still count as uses of other items. A file in
`OUT_DIR` is not in the source tree, so the command never reports it.

## Output

The JSON report has `protocol_version`, `schema_version`, `version`, `kind`
(`visibility`), `language`, `type_aware`, `mode` (`fast` or `precise`), `total_issues`,
`summary`, `gate_outcomes`, `precise`, `graph`, `crates`, `findings` and
`undecided`.

More than one target can hold a file, for example `tests/common/mod.rs`. An item
in such a file gets a finding only when the change is correct in each target. The
report then has one finding for the item, with the `crate` of one of the targets. The
id of the finding has this crate, so it can change when a target is added or removed.
A saved baseline has the id of each target, and each of these ids hides the finding.
`undecided` has one entry for each target.

Each finding has an `actions` array. The first action has the type
`change-visibility`. The action gives the written keyword (`from`), the new
keyword (`to`, an empty text for private) and the `range` of the keyword. An
enum variant has no keyword, so its action has the type `remove-item`. A
`dead-public` finding has a second action of type `remove-item`.

A `change-visibility` action of a finding has `auto_fixable: true`, and
`cargo fallow fix` applies it (see [Fix](fix.md#fix)). These actions have
`auto_fixable: false`:

- a `remove-item` action;
- the action of a `dead-public` finding and of a finding with
  `test_only: true`, because a smaller keyword makes the compiler report dead
  code. Put `#[cfg(test)]` on an item that only tests use. When code outside
  `cfg(test)` names the item, that code needs the attribute too, and the message
  tells it. The step of a module, an enum or a trait is the smaller keyword, because
  code outside `cfg(test)` can need one of its items in a way that the check does not
  see. The step names `#[cfg(test)]` only as a second choice. Two other cases have the
  same step:
  - The header of an `impl` block names a `pub` struct, type alias, constant or
    function, for example `S` in `impl P<S> for R`. Production code can use the block
    and not name the item. A struct as the self type, as in `impl S`, does not count.
    When the type of the block has a finding too, change both. rustc reports
    `private_bounds` for a `pub(crate)` item in a bound of a `pub` type. A `pub(crate)`
    or `pub(super)` item in such a header has no finding when only tests use it. rustc
    can reject the private item, and `#[cfg(test)]` can remove a block that production
    code needs.
  - An example has the file of the item too, through `#[path = ".."]`, and needs its own
    copy of the item. Cargo builds an example without `cfg(test)`. When that copy has
    the same finding, `test_only` is `false` and the step is only the smaller keyword.

  `test_only` is `false` for an item of a library that an example, a doc test or a test
  of another crate uses through the library. Cargo builds such an item without
  `cfg(test)`, so its step is the smaller keyword, and `cargo fallow fix` can apply it;
- the action of a name in a `pub use` with a `{...}` group, because the keyword
  applies to each name of the group. For an `unnecessary-public` finding, move the name
  to its own `pub(crate) use`, but not when the step is `#[cfg(test)]`;
- the action of each undecided candidate.

`undecided` lists the candidates that are used only by a name match without a
type, and the candidates that code in `graph.gaps` can use (`summary.held`).
These candidates are not findings. `--precise` does not decide a held
candidate. With `--format sarif`, the command
writes one result for each finding. The level of a result follows the
severity of its finding: `error` by default, `warning` for a rule at `warn`.
The gate is `visibility-findings`.

## Precise mode

`--precise` checks only the undecided candidates that no gap of the graph
holds. These are method calls on
a type that the syntax does not show, and names in macro output. A worker
process loads the workspace into rust-analyzer and runs the build scripts and
the proc-macros. Then the worker uses name resolution and type inference to
find the uses of each candidate.

To use precise mode, build cargo-fallow with the `precise` feature. The
feature adds about 150 crates to the build.

```bash
cargo install --path . --locked --features precise
```

The worker uses the proc-macro server in the sysroot of the active toolchain.
It reads the standard library source from the `rust-src` component. The
default rustup profile does not install `rust-src`, so add it:

```bash
rustup component add rust-src
```

If the standard library source is missing, or a proc-macro crate does not
load, rust-analyzer does not find all uses. In that case the run stops with
exit code 2 and the code `CARGO_FALLOW_PRECISE_FAILED`.

The worker runs `cargo check` in the `rust-analyzer` folder of the target
folder. Thus the worker does not wait for the build lock of your own builds.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--precise-timeout <SECONDS>` | 1200 | The time limit of the worker. |
| `--precise-memory-limit <MIB>` | 8192 | The memory guard stops the worker when it uses more memory than this. |
| `--precise-file-limit <KIB>` | 1024 | The largest file that the worker searches with name resolution. When the name of a candidate is in a larger file, the worker does not resolve the name there, and the candidate is not reported. |

rust-analyzer loads the workspace with all features and with tests. It does
not analyze code under a `cfg` that is off in that build, for example a
condition for another target. A candidate with a use under such a `cfg` stays
undecided. rust-analyzer does not search the target folder either. Thus a
candidate stays undecided when code from `OUT_DIR` can name it.

A limit or a failure can stop the worker before it checks all candidates.
The report has the results that the worker found, and the other candidates
stay undecided. In that case:

- `precise.status` is `failed`, `time_limit` or `memory_limit`.
- The command writes a warning to stderr.
- The SARIF log has `executionSuccessful: false` and a notification with the
  id `visibility-precise`.
- By default (without `--report-only`), the run stops with exit code 2 and the
  code `CARGO_FALLOW_PRECISE_FAILED`, because the worker checked only part of
  the candidates and the gate result would be incomplete.

`type_aware.enabled` is `true` when the worker decided a candidate, also when a
limit stopped the worker later. `type_aware.version` is then the version of the
`ra_ap_*` crates. A run with no decision has `enabled: false`.

`precise.elapsed_ms`, `precise.load_ms` and `precise.search_ms` are run times,
so their values change from run to run. The other fields of the JSON report
are the same in each run on the same input.
