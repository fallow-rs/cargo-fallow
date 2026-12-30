//! `visibility --trace <crate>::<path>`: each use and each credit that keeps
//! one item, and the verdict of the fast mode.

pub mod inspect;

use std::fmt::Write as _;

use serde::Serialize;

use super::{Finding, Options, Surface, analyze_with_context, skip_generated};
use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::extract::{Binding, ItemKind, Origin};
use crate::graph::refs::RefForm;
use crate::graph::resolve::{Class, Credit, Source};
use crate::graph::{CrateKind, Graph, ItemId, crate_name};

/// The `kind` of the trace document.
pub const KIND: &str = "visibility-trace";

/// The trace of one item path. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct VisibilityTrace {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the trace shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `visibility-trace`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The value of `--trace`.
    pub trace: String,
    /// The items with this path. A path can name more than one item, for
    /// example a library and a binary with the same crate name, or two items
    /// under different `cfg` conditions.
    pub items: Vec<TracedItem>,
}

/// One traced item.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct TracedItem {
    /// The item path from the crate root.
    pub path: String,
    /// The crate name.
    #[serde(rename = "crate")]
    pub krate: String,
    /// The package.
    pub package: String,
    /// The target kind of the crate.
    pub crate_kind: &'static str,
    /// The item kind.
    pub item_kind: &'static str,
    /// The written visibility. An empty text means private.
    pub visibility: String,
    /// The file, relative to the workspace root.
    pub file: String,
    /// The one-based line of the name.
    pub line: u32,
    /// True when another crate can name the item.
    pub exported: bool,
    /// True when a use or a hold keeps the item.
    pub is_used: bool,
    /// The finding kinds of the item in the fast mode.
    pub findings: Vec<&'static str>,
    /// The finding kinds that only an untyped credit or a gap of the graph
    /// stops. `--precise` mode does not decide a kind when `holds` has
    /// `graph-gap`.
    pub undecided: Vec<&'static str>,
    /// The facts other than a use that keep the item or its visibility, for
    /// example `glob-reexport` or `trait-impl`.
    pub holds: Vec<&'static str>,
    /// Each place in code that gives the item a credit, sorted by file and
    /// line. A use inside the item itself and the `use` item of a re-export
    /// are not in the list.
    pub uses: Vec<TracedUse>,
    /// A one-line summary of the verdict.
    pub reason: String,
}

/// One place in code that gives a credit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct TracedUse {
    /// The file, relative to the workspace root.
    pub file: String,
    /// The one-based line, or `None` when the place is not known, for a code
    /// block of an included Markdown file. For macro tokens, the line where
    /// the macro call starts. For an attribute, the line of the attribute.
    /// For a documentation code block, the first code line of the block.
    pub line: Option<u32>,
    /// How the code names the item.
    #[schemars(extend("enum" = [
        "import", "glob-import", "path", "name-match", "method-name",
        "field-name", "member-name", "record-field", "macro-call",
        "macro-tokens", "attribute", "doc-code", "doc-link"
    ]))]
    pub credit: &'static str,
    /// How sure the credit is: `exact`, `fallback` (the path did not resolve,
    /// so each item with the name gets credit) or `untyped` (the syntax cannot
    /// decide the type).
    #[schemars(extend("enum" = ["exact", "fallback", "untyped"]))]
    pub class: &'static str,
    /// The crate name of the code.
    #[serde(rename = "crate")]
    pub krate: String,
    /// The target kind of the crate of the code.
    pub crate_kind: &'static str,
    /// True in test code.
    pub test_only: bool,
    /// True when a `cfg` that can be off is on the code.
    pub under_cfg: bool,
}

/// Traces the items that `target` names. `target` is the crate name, `::`
/// and the item path, as the `crate` and `item` fields of a finding give them.
/// `kinds` are the finding kinds of the run: the trace gives no verdict of
/// another kind. An empty list keeps each kind.
pub fn trace(
    graph: &Graph,
    options: &Options,
    kinds: &[super::FindingKind],
    target: &str,
) -> Result<VisibilityTrace, CliError> {
    let items = matching_items(graph, &options.root, target)?;
    let (mut analysis, credits, surface) = analyze_with_context(graph, options);
    skip_generated(graph, &mut analysis);
    analysis.retain_kinds(kinds);
    let kinds = |list: &[Finding], item: ItemId| -> Vec<&'static str> {
        list.iter()
            .filter(|finding| finding.item == item)
            .map(|finding| finding.kind.label())
            .collect()
    };
    let items = items
        .into_iter()
        .map(|item| {
            let entry = &graph.items[item];
            let krate = &graph.crates[entry.krate];
            let uses = uses_of(graph, &credits.for_item(item), item);
            let holds = holds_of(graph, &surface, item, &analysis.opaque);
            let findings = kinds(&analysis.findings, item);
            let undecided = kinds(&analysis.undecided, item);
            let candidate =
                surface.public_candidate(graph, item) || super::restricted_candidate(entry);
            let reason = reason(&findings, &undecided, candidate, uses.len(), &holds);
            TracedItem {
                path: graph.item_path(item),
                krate: krate.name.clone(),
                package: krate.package.clone(),
                crate_kind: krate.kind.label(),
                item_kind: entry.kind.label(),
                visibility: super::report::written(&entry.vis, entry.kind),
                file: graph.item_file(entry).to_owned(),
                line: entry.line,
                exported: surface.exported(item),
                is_used: !uses.is_empty() || !holds.is_empty(),
                findings,
                undecided,
                holds,
                uses,
                reason,
            }
        })
        .collect();
    Ok(VisibilityTrace {
        protocol_version: crate::report::PROTOCOL_VERSION,
        schema_version: crate::trace::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        kind: KIND,
        language: "rust",
        trace: target.to_owned(),
        items,
    })
}

/// The items that `target` names, or an input error when it names none.
fn matching_items(
    graph: &Graph,
    root: &std::path::Path,
    target: &str,
) -> Result<Vec<ItemId>, CliError> {
    let not_found = || {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{target}` names no item of the workspace"),
        )
        .with_help(
            "Give the crate name, `::` and the item path, for example \
             `my_crate::module::Type::method`. The `crate` and `item` fields of a \
             finding give them.",
        )
    };
    let (file, krate, path) = if let Some((base, name)) = target.split_once(".rs:") {
        (
            Some(crate::trace::relative(root, &format!("{base}.rs"))?),
            None,
            name,
        )
    } else if let Some((krate, path)) = target.split_once("::") {
        (None, Some(crate_name(krate)), path)
    } else {
        return Err(not_found());
    };
    let items: Vec<ItemId> = (0..graph.items.len())
        .filter(|&item| {
            let entry = &graph.items[item];
            if entry.kind == ItemKind::Impl {
                return false;
            }
            if let Some(file) = &file {
                if graph.item_file(entry) != file {
                    return false;
                }
                let full = graph.item_path(item);
                return full == path || full.strip_suffix(path).is_some_and(|p| p.ends_with("::"));
            }
            Some(&graph.crates[entry.krate].name) == krate.as_ref() && graph.item_path(item) == path
        })
        .collect();
    if items.is_empty() {
        return Err(not_found());
    }
    Ok(items)
}

/// The places that give `item` a credit, without duplicates.
fn uses_of(graph: &Graph, credits: &[Credit], item: ItemId) -> Vec<TracedUse> {
    let mut uses: Vec<TracedUse> = credits
        .iter()
        .filter(|credit| credit.item == item && credit.owner != Some(item))
        // A named `pub use` resolves to its own item too. That is not a use.
        .filter(|credit| {
            !matches!(credit.source, Source::Import(index) if graph.imports[index].item == Some(item))
        })
        .map(|credit| {
            let (file, line) = place(graph, credit.source);
            let krate = &graph.crates[credit.krate];
            TracedUse {
                file,
                line,
                credit: credit_label(graph, credit),
                class: class_label(credit.class),
                krate: krate.name.clone(),
                crate_kind: krate.kind.label(),
                test_only: credit.test_only || module_is_test(graph, credit),
                under_cfg: credit.under_cfg,
            }
        })
        .collect();
    uses.sort();
    uses.dedup();
    uses
}

/// True when the code of the credit is in a test module or a test crate.
fn module_is_test(graph: &Graph, credit: &Credit) -> bool {
    if matches!(
        graph.crates[credit.krate].kind,
        CrateKind::Test | CrateKind::Bench | CrateKind::Example
    ) {
        return true;
    }
    let mut current = Some(credit.module);
    while let Some(module) = current {
        if graph.modules[module]
            .item
            .is_some_and(|item| graph.items[item].test_only)
        {
            return true;
        }
        current = graph.modules[module].parent;
    }
    credit
        .owner
        .is_some_and(|owner| graph.items[owner].test_only || graph.items[owner].flags.test_fn)
}

/// The file and the line of the code of a credit.
fn place(graph: &Graph, source: Source) -> (String, Option<u32>) {
    let (file, line) = match source {
        Source::Import(index) => (graph.imports[index].file, graph.imports[index].line),
        Source::Ref(index) => (graph.reference(index).file, graph.reference(index).line),
    };
    let path = usize::try_from(file)
        .ok()
        .and_then(|file| graph.paths.get(file))
        .cloned()
        .unwrap_or_default();
    (path, (line > 0).then_some(line))
}

/// How the code of a credit names the item.
fn credit_label(graph: &Graph, credit: &Credit) -> &'static str {
    let reference = match credit.source {
        Source::Import(index) => {
            return if graph.imports[index].binding == Binding::Glob {
                "glob-import"
            } else {
                "import"
            };
        }
        Source::Ref(index) => graph.reference(index),
    };
    match reference.origin {
        Origin::Doc => return "doc-code",
        Origin::DocLink => return "doc-link",
        Origin::Attr => return "attribute",
        Origin::Macro | Origin::PublicMacro if reference.form() != RefForm::Macro => {
            return "macro-tokens";
        }
        _ => {}
    }
    match reference.form() {
        RefForm::Path if credit.class == Class::Exact => "path",
        RefForm::Path => "name-match",
        RefForm::Method => "method-name",
        RefForm::Field => "field-name",
        RefForm::Member => "member-name",
        RefForm::RecordField => "record-field",
        RefForm::Macro => "macro-call",
        RefForm::Attribute => "attribute",
    }
}

const fn class_label(class: Class) -> &'static str {
    match class {
        Class::Exact => "exact",
        Class::Fallback => "fallback",
        Class::Untyped => "untyped",
    }
}

/// The facts other than a use that keep the item or its visibility.
fn holds_of(
    graph: &Graph,
    surface: &Surface,
    item: ItemId,
    opaque: &[Finding],
) -> Vec<&'static str> {
    let entry = &graph.items[item];
    let krate = &graph.crates[entry.krate];
    let main = entry.name == "main"
        && entry.kind == ItemKind::Function
        && entry.parent.is_none()
        && entry.module == krate.root_module;
    let derived = entry.kind == ItemKind::Field
        && entry
            .parent
            .is_some_and(|parent| super::live::derived(graph, parent));
    let reexports = entry.kind == ItemKind::Module
        && entry
            .child_module
            .is_some_and(|module| surface.modules_with_reexports.contains(&module));
    let facts = [
        (surface.excluded.contains(&entry.krate), "excluded-crate"),
        (
            !surface.excluded.contains(&entry.krate) && surface.api.contains(&entry.krate),
            "published-crate",
        ),
        (surface.glob_exported.contains(&item), "glob-reexport"),
        (reexports, "module-with-reexports"),
        (entry.flags.macro_export, "macro-export"),
        (surface.macro_covered[item], "attribute-macro"),
        (entry.flags.in_macro, "macro-module"),
        (super::only_doc_tests(graph, item), "doc-test-item"),
        (surface.dead_allowed[item], "allow-dead-code"),
        (entry.flags.external, "external-symbol"),
        (entry.flags.trait_impl, "trait-impl"),
        (entry.flags.trait_item, "trait-item"),
        (entry.flags.proc_macro, "proc-macro"),
        (entry.flags.test_fn, "test-function"),
        (derived, "derive"),
        (main, "main-function"),
        (
            graph.generated_files.contains(graph.item_file(entry)),
            "generated-file",
        ),
        (
            opaque.iter().any(|finding| finding.item == item),
            "graph-gap",
        ),
    ];
    facts
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, label)| label)
        .collect()
}

fn reason(
    findings: &[&'static str],
    undecided: &[&'static str],
    candidate: bool,
    uses: usize,
    holds: &[&'static str],
) -> String {
    match findings.first() {
        Some(&"dead-public") => return "dead-public: no code reaches the item".to_owned(),
        Some(kind) => return format!("{kind}: the item can have a smaller visibility"),
        None => {}
    }
    if let Some(kind) = undecided.first() {
        if holds.contains(&"graph-gap") {
            return format!("undecided {kind}: code that the graph does not have can use the item");
        }
        return format!(
            "undecided {kind}: only an untyped credit keeps the item. Run `--precise` to decide it"
        );
    }
    if !candidate && holds.is_empty() {
        return "no rule judges the item: other crates cannot name it, and its visibility is \
                not restricted"
            .to_owned();
    }
    match (uses, holds.first()) {
        (0, None) => "kept: the item is not a candidate of a rule".to_owned(),
        (0, Some(hold)) => format!("kept: {hold}"),
        (1, _) => "kept: 1 use".to_owned(),
        (count, _) => format!("kept: {count} uses"),
    }
}

impl VisibilityTrace {
    /// The trace as text for a person.
    pub fn human(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(
            text,
            "cargo fallow dead-code --trace {}",
            printable(&self.trace)
        );
        for item in &self.items {
            write_item(&mut text, item);
        }
        text
    }
}

/// Writes the heading, the reason, the holds and the uses of one item.
fn write_item(text: &mut String, item: &TracedItem) {
    let visibility = if item.visibility.is_empty() {
        "private"
    } else {
        item.visibility.as_str()
    };
    let _ = writeln!(
        text,
        "\n{}::{} ({} {} in {} of `{}`) at {}:{}",
        printable(&item.krate),
        printable(&item.path),
        printable(visibility),
        item.item_kind,
        item.crate_kind,
        printable(&item.package),
        printable(&item.file),
        item.line
    );
    let _ = writeln!(text, "  {}", printable(&item.reason));
    if !item.holds.is_empty() {
        let _ = writeln!(text, "  holds: {}", printable(&item.holds.join(", ")));
    }
    if item.uses.is_empty() {
        let _ = writeln!(text, "  no use in the workspace");
    }
    for entry in &item.uses {
        write_use(text, entry);
    }
}

/// Writes one use line with its class and its notes.
fn write_use(text: &mut String, entry: &TracedUse) {
    let mut notes = vec![entry.class];
    if entry.test_only {
        notes.push("test");
    }
    if entry.under_cfg {
        notes.push("cfg");
    }
    let _ = writeln!(
        text,
        "  {}:{} {} in {} `{}` ({})",
        printable(&entry.file),
        crate::trace::line_text(entry.line),
        entry.credit,
        entry.crate_kind,
        printable(&entry.krate),
        notes.join(", ")
    );
}
