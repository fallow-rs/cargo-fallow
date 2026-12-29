# API changes

`cargo fallow api --base <REF>` reports the public API changes of the
published libraries of the workspace. A published library is a library whose
`publish` is not `false`. The command compares the working tree with the merge
base of HEAD and the ref, so changes that are not committed count. On this page,
the version of HEAD is the version in the working tree. Bare `cargo fallow`
does not run the command.

The command reads the same libraries that `visibility` treats as an external
API (see [Visibility](visibility.md)):

- When `public-crates` of `[workspace.metadata.fallow.visibility]` is set, the
  command reads only the libraries that `public-crates` and `exclude-crates`
  name. A library with `publish = false` in the list counts too. Use this
  when a workspace publishes internal crates only because a published crate
  depends on them: a narrowed item of an internal crate is then no `removed`
  finding.
- Without `public-crates`, the command reads the published libraries and the
  libraries of `exclude-crates`.
- One selection reads both trees: the names of HEAD and the names of the
  base. A library that a change removes together with its name still gives
  `crate-removed`.
- `--public-crate <CRATE>` replaces `public-crates`. The flag can repeat.
- `--all-published` reads each published library and ignores both keys.

A pattern of HEAD that matches no library is an error with the code
`CARGO_FALLOW_INVALID_CONFIG`.

```bash
cargo fallow api --base origin/main
cargo fallow api --base origin/main -p app-core --format json
cargo fallow api --base origin/main --report-only
```

## How the command compares

The command uses `git archive` to read each `.rs` file and each `Cargo.toml`
from the merge base. It runs `cargo metadata --no-deps` on that copy.
It builds a module graph for each version. The command leaves the index,
refs and work tree unchanged.

The command uses the [same dependency rules as `--skip-rules deps`](check.md).
It compares the package name and the path or version requirement.
A compatible version can refer to a local `[patch]` or a registry package.

The key of an item is each path that another crate can write:

- the path through `pub` modules;
- each `pub use` path, and each path through a `pub use <module>::*`;
- the `pub` fields and the variants of a public type, and the `pub` items of
  its inherent `impl` blocks. An `impl` block counts for a type only when its
  self path resolves to that type;
- the members of a public trait;
- each `#[macro_export]` macro, at the crate root.

A `#[doc(hidden)]` item, `pub use` or `impl` block, and the items below
it, are not API. A glob re-export that points back to a module on the way,
for example `pub use super::*`, adds no path, so a removal counts one time. One key can hold
more than one item, for example one item for each `cfg` variant. The command
reports `removed` only when no item with the key is left.

| `change` | Meaning |
| --- | --- |
| `added` | HEAD has a key that the base does not have. |
| `removed` | The base has a key that HEAD does not have. |
| `changed` | The header of an item at the key changed. |
| `crate-added` | HEAD publishes a library that the base does not publish. |
| `crate-removed` | The base publishes a library that HEAD does not publish. |
| `feature-removed` | The base has a feature that HEAD does not have. |

The header of an item is its signature with the `cfg` and `derive`
attributes, without the body, the doc comments and the layout. A body change
is no API change. These changes are no change either, because no caller sees
them: the name of a parameter, the name of a generic parameter or a
lifetime, the module part of a path (`std::vec::Vec<u8>` and `Vec<u8>`), and
the order of the names in `#[derive(..)]`.

A member below a key that is a type alias at HEAD gives no `removed`
finding. The members of the alias target can still exist, and the command
does not follow the alias.

## Files that the command cannot read

The command cannot compare a library when it cannot read or parse one of the
source files. The items of that file then look removed or added. The file can
be in the library or in a workspace library that it uses, at the merge base or
at HEAD. This includes a module in a folder that the command cannot access.
A file of a dev-dependency does not count, because it adds nothing to
the public API.

The command skips the `added`, `removed` and `changed` findings of such a
library, and the gate does not count them. The `crate-added`, `crate-removed`
and `feature-removed` findings stay, because they come from the manifests.
`summary.skipped_packages` names each skipped library and gives the reason. The
human output has one line for each skipped library.

The command reads literal `include!("path")` files as part of the enclosing
module. Some `include!` calls cannot be resolved, such as generated files from
`OUT_DIR`. For those calls, the command holds `removed` findings only when the
call is new or changed between the merge base and HEAD. A library with an
unchanged generated `include!` in both trees keeps reporting genuine removals
of its other items.

## The gate

The `api-removals` gate counts each `removed`, `crate-removed` and
`feature-removed` finding of a library when the breaking part of its version
did not change. The breaking part is the same as for Cargo: the major version
from 1.0, the minor version from 0.1, and the patch version for 0.0.x. Thus a removal in `0.3.1 -> 0.3.2` counts, and a
removal in `0.3.1 -> 0.4.0` does not count. Each such finding has
`breaking: true`. The gate fails by default unless `--report-only` or
`--no-findings-gate` is set. A `changed` finding does not count.

## Output

Each finding has `crate`, `path`, `item_kind`, `change`, `before`, `after`,
`file`, `line`, `version_base`, `version_head`, `breaking` and `actions`. The
summary has `base`, `merge_base`, `crates`, `added`, `removed`, `changed` and
`skipped_packages`.

- `before` and `after` are the headers, or `null`. More than one header, for
  example one for each `cfg` variant, are joined with ` | `.
- For a removal, `file` and `line` point to the nearest item around the path
  at HEAD, or to the root file of the library. For a removed feature or a
  removed library, they point to the manifest.
- SARIF, CodeClimate and the annotations show the removals and the changes.
  An addition is only in the JSON report and in the counts.
- The rules are `api-removal`, `api-change` and `api-addition`. See
  `cargo fallow explain api-removal`.

`-p <name>` keeps the findings of the packages that it names. The command
does not take `--baseline`, `--save-baseline` or `--changed-since`. A rule
that `[workspace.metadata.fallow.rules]` sets to `off` gives no finding.

## Errors

- A ref that git does not know exits 2.
- A shallow clone without the merge base exits 2. The help names the fetch:
  in GitHub Actions, set `fetch-depth: 0` in actions/checkout.

## Limits

The command does not judge a type change behind a re-export, an added or a
removed trait implementation, an auto trait, the meaning of a bound,
`#[non_exhaustive]` or the MSRV. It is not a full semver check. A change of
the type of a tuple field and a trait method that loses its default body give
no finding. `git archive` follows `export-ignore` in `.gitattributes`, so a
file with that attribute is missing from the base tree, and its items show
as `added`.
