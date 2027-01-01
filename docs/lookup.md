# Inspect a change before you edit

Use `inspect` to see the code that a change can affect. Use `guard` to check
where a new file can go. Use [`trace`](trace.md) to follow an import path.

Each command accepts `--manifest-path`, `--quiet`, `--locked`, `--offline`
and `--frozen`. Give file paths relative to the workspace root.
The output formats are `human` and `json`. A successful lookup exits 0,
even when the report has findings. Invalid input or an execution error
gives exit code 2 and the usual [error document](output.md) in JSON.

## Inspect a file or symbol

```bash
cargo fallow inspect --file src/store.rs
cargo fallow inspect --symbol my_crate::store::Store::save
cargo fallow inspect --symbol src/store.rs:Store::save --format json --quiet
```

Select one file or symbol. Give the crate name and the item path, or
give the file and a name after a single colon. For a method, include
the type to distinguish methods with the same name. Use the file form
if several files declare the same Rust path.

The JSON report has the `kind` `inspect`. It includes these fields.

- `file` and `symbol` identify the selection. For a file, `symbol` is null.
- `items` lists the declarations in source order. Each item lists its
  [references](trace.md) in `uses`. Check `class` for the precision of a reference.
- `complexity` gives the cyclomatic and cognitive counts for each function
  and closure, including those below the limits.
- `hotspots` gives the [hotspot](check.md) of the file, if it qualifies.
  A symbol shares the hotspot of its file. Insufficient Git history gives an empty list.
- `findings` lists active findings from the combined checks. A match can
  occur at the primary location or at a related location, such as a clone.
  The checks apply rule levels, suppression comments and the baseline.
  For a symbol, the command selects locations that overlap its source lines.

A file outside the module tree can have an unused file finding.
The module graph has no items or references for that file.

## Compute pre-edit impact closure

```bash
cargo fallow inspect --impact-closure src/store.rs
cargo fallow inspect --impact-closure crates/core/src/lib.rs --format json --quiet
```

The command walks reverse import and path edges from the target file.
A `mod` declaration without references produces no import edge.
It reports direct importers at depth 1 and transitive importers at deeper hops.
The JSON report has the `kind` `impact-closure`.
It lists `direct_importers`, `transitive_importers`, `affected_packages`, `total_affected_files`, and `max_depth`.
An unknown file exits 2.

## Run structured graph queries

```bash
cargo fallow inspect --query graph.packages --format json --quiet
cargo fallow inspect --query '{"op":"graph.modules","params":{"package":"core"}}' --format json --quiet
cargo fallow inspect --query '[{"op":"graph.importers","params":{"file":"crates/core/src/lib.rs"}}]' --format json --quiet
```

Pass one JSON query object, a JSON array of query objects, or a bare operation name.
Supported read-only operations are `graph.packages`, `graph.modules`, `graph.edges`, `graph.importers`, `graph.imports`, and `graph.items`.
The JSON report has the `kind` `graph-query` with one entry per operation in `results`.
An unknown operation or invalid parameter exits 2.

## Check the rules for file paths

```bash
cargo fallow guard src/store.rs src/store/cache.rs
cargo fallow guard src/store/new.rs --format json --quiet
```

The command reads the [boundary rules](structure.md) in the root
`Cargo.toml`. It does not create files or require a module declaration.
The JSON report has the `kind` `guard`. The `files` list follows the argument order.
Each entry has a `path`, an `exists` flag, a `package`, the `modules` and
the applicable `rules`. An empty list means no active rule applies.

For a declared file, the command checks each package that uses the file.
The `package` field is null if the file has no package or more than one package.
The command reads inline modules and `#[path]` attributes.

For a proposed file, the command checks whether Cargo can discover a new target.
For example, `tests/store.rs` starts a test crate when the package permits test discovery.
Otherwise the command infers the module from the nearest target directory.
Both `src/store/cache.rs` and `src/store/cache/mod.rs` suggest
`crate::store::cache`. A later `#[path]` attribute can change that path.

The rules cover crate dependencies, source patterns, module paths, item
paths, glob re-exports and `cfg` builds. Each rule shows its kind, severity
and configuration. Crate rules expand groups into package names.
The command omits rules with level `off`. Run `cargo fallow architecture`
after the edit to check the actual code.
