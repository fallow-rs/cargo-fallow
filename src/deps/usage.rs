//! The crate names that the code of each package uses, from the module graph.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rustc_hash::FxHashSet;

use crate::graph::expansion::expansions;
use crate::graph::extract::{Origin, RefKind};
use crate::graph::includes::include_macros;
use crate::graph::resolve::{Resolver, visible_crates};
use crate::graph::{CrateId, CrateKind, Graph, ModuleId, Ref};
use crate::modules::list_rust_files;

/// The part of a package that uses a name. The labels are the names in the
/// `used_by` list of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Context {
    /// The code of a library, a proc-macro library or a binary, outside test
    /// code.
    Lib,
    /// See [`Context::Lib`].
    ProcMacro,
    /// See [`Context::Lib`].
    Bin,
    /// `#[cfg(test)]` code and `#[test]` functions of a library or a binary.
    UnitTest,
    /// A code block in the documentation of a library.
    Doctest,
    /// An integration test.
    Test,
    /// A bench.
    Bench,
    /// An example.
    Example,
    /// The build script.
    Build,
}

impl Context {
    /// The label in the report.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lib => "lib",
            Self::ProcMacro => "proc-macro",
            Self::Bin => "bin",
            Self::UnitTest => "unit-test",
            Self::Doctest => "doctest",
            Self::Test => "test",
            Self::Bench => "bench",
            Self::Example => "example",
            Self::Build => "build-script",
        }
    }

    /// True for the code that `[dependencies]` serves and `[dev-dependencies]`
    /// does not.
    pub const fn is_production(self) -> bool {
        matches!(self, Self::Lib | Self::ProcMacro | Self::Bin)
    }

    /// True for the code that `[dev-dependencies]` serves.
    pub const fn is_test(self) -> bool {
        matches!(
            self,
            Self::UnitTest | Self::Doctest | Self::Test | Self::Bench | Self::Example
        )
    }
}

/// The names that the code of one package uses.
#[derive(Debug, Clone, Default)]
pub struct PackageUsage {
    /// The first segment of each path and import, with the contexts that use it.
    pub names: BTreeMap<String, BTreeSet<Context>>,
    /// The contexts with an `include!` call that the graph cannot read, or a
    /// call of a macro with an `include!`. Its code can use the names in
    /// [`PackageUsage::generated`], or any name when the package has no build
    /// script.
    pub included: BTreeSet<Context>,
    /// The names that the code of the build script can write: each `name::`
    /// in the text of its files, also in strings. `None` when the package has
    /// no build script.
    pub generated: Option<BTreeSet<String>>,
    /// The first segment of each attribute path and of each macro call path in
    /// the place of an item, for example `krate` of `#[krate::name]` or
    /// `krate::name!(..);`, with the contexts of the calls. A one-name call,
    /// for example `#[name]` or `name!(..);`, adds each crate outside the
    /// workspace that an import in scope can bring the name from.
    pub invoked: BTreeMap<String, BTreeSet<Context>>,
    /// The names in the files of the `tests` folder, for a package with a
    /// compile-test harness. The scan also covers files that no target declares.
    pub compile_tests: BTreeSet<String>,
    /// The names in the output of the workspace proc-macros that the package can
    /// call, keyed by the crate that gives it the macro.
    pub outputs: BTreeMap<String, BTreeSet<String>>,
}

impl PackageUsage {
    /// The contexts that use `name`, with each `include!` context that can use it.
    pub fn contexts(&self, name: &str) -> BTreeSet<Context> {
        let mut contexts = self.names.get(name).cloned().unwrap_or_default();
        // The output of a derive or macro crate names its runtime crate, for
        // example `serde_derive` output names `serde`.
        for macro_crate in self.macro_crates(name) {
            if let Some(used) = self.names.get(&macro_crate) {
                contexts.extend(used.iter().copied());
            }
        }
        if self.can_generate(name) {
            contexts.extend(self.included.iter().copied());
        }
        contexts
    }

    /// The macro crates whose output names the crate `name`: by their name, or by
    /// the tokens of a workspace proc-macro, also through another macro crate.
    pub fn macro_crates(&self, name: &str) -> Vec<String> {
        let mut crates = BTreeSet::new();
        let mut visited = BTreeSet::from([name.to_owned()]);
        let mut queue = vec![name.to_owned()];
        while let Some(target) = queue.pop() {
            for macro_crate in macro_crates(&target) {
                let in_output = self
                    .outputs
                    .values()
                    .any(|names| names.contains(&macro_crate));
                if in_output && visited.insert(macro_crate.clone()) {
                    queue.push(macro_crate.clone());
                }
                crates.insert(macro_crate);
            }
            for krate in self.output_writers(&target) {
                if visited.insert(krate.to_owned()) {
                    queue.push(krate.to_owned());
                }
                crates.insert(krate.to_owned());
            }
        }
        crates.into_iter().collect()
    }

    fn output_writers<'a>(&'a self, target: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.outputs
            .iter()
            .filter(move |(_, names)| names.contains(target))
            .map(|(krate, _)| krate.as_str())
    }

    /// True when the code of an `include!` call that the graph cannot read
    /// can name `name`.
    pub fn can_generate(&self, name: &str) -> bool {
        self.generated
            .as_ref()
            .is_none_or(|names| names.contains(name))
    }
}

/// The macro crates whose output names the crate `name`, for example
/// `serde_derive` for `serde`.
fn macro_crates(name: &str) -> impl Iterator<Item = String> + '_ {
    MACRO_SUFFIXES
        .iter()
        .map(move |suffix| format!("{name}{suffix}"))
        .chain(
            MACRO_PAIRS
                .iter()
                .filter(move |(_, runtime)| *runtime == name)
                .map(|(macro_crate, _)| (*macro_crate).to_owned()),
        )
}

/// The suffixes of a macro crate whose output uses the crate without the suffix,
/// for example `tracing_attributes` and `tracing`.
const MACRO_SUFFIXES: [&str; 7] = [
    "_derive",
    "_derives",
    "_macro",
    "_macros",
    "_impl",
    "_internal",
    "_attributes",
];

/// Macro crates whose output uses a runtime crate with a different name, as
/// `(macro crate, runtime crate)`. The documentation of each macro crate
/// tells the user to add the runtime crate. A pair that is not here needs an
/// entry in the `ignored` list.
const MACRO_PAIRS: [(&str, &str); 2] = [("num_derive", "num_traits"), ("serde_repr", "serde")];

/// One place in the code of a package that names a crate.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    /// The file, relative to the workspace root.
    pub file: String,
    /// The one-based line, or `None` when the place is not known.
    pub line: Option<u32>,
    /// The part of the package.
    pub context: Context,
    /// How the code names the crate: `import`, `path`, `macro-tokens`,
    /// `attribute`, `doc-code`, `macro-crate`, or `include` for an `include!`
    /// call that the graph cannot read or a call of a macro with an `include!`.
    pub via: &'static str,
    /// The crate name in the code.
    pub name: String,
}

/// The places in the code of `package` whose first path segment is one of
/// `names`. With `include` true, each `include!` call that the graph cannot
/// read and each call of a macro with an `include!` is a place too, because
/// its code can name each crate.
pub fn sites(graph: &Graph, package: &str, names: &[String], include: bool) -> Vec<Site> {
    let includes = if include {
        include_macros(graph)
    } else {
        FxHashSet::default()
    };
    let macros = macro_names(graph);
    let path_of = |file: crate::graph::FileId| {
        usize::try_from(file)
            .ok()
            .and_then(|file| graph.paths.get(file))
            .cloned()
            .unwrap_or_default()
    };
    let wanted = |name: &str| {
        let name = name.strip_prefix("r#").unwrap_or(name);
        names.iter().find(|wanted| *wanted == name).cloned()
    };
    let mut found = Vec::new();
    for import in &graph.imports {
        let krate = &graph.crates[import.krate];
        if krate.package != package {
            continue;
        }
        let Some(context) = context_of(krate.kind, is_test_module(graph, import.module), false)
        else {
            continue;
        };
        if let Some(name) = import.path.first().and_then(|first| wanted(first)) {
            found.push(Site {
                file: path_of(import.file),
                line: (import.line > 0).then_some(import.line),
                context,
                via: "import",
                name,
            });
        }
    }
    for reference in &graph.refs {
        let krate = &graph.crates[reference.krate];
        if krate.package != package {
            continue;
        }
        let Some(context) = ref_context(graph, krate.kind, reference) else {
            continue;
        };
        let named = ref_site(reference, &includes, &wanted);
        let written = macro_site(graph, &macros, reference, names);
        let both = named
            .into_iter()
            .chain(written.map(|name| (name, "macro-crate")));
        found.extend(both.map(|(name, via)| Site {
            file: path_of(reference.file),
            line: (reference.line > 0).then_some(reference.line),
            context,
            via,
            name,
        }));
    }
    found.sort();
    found.dedup();
    found
}

/// The crate of an exported macro that writes one of `names` into the crate with
/// the call, when `reference` calls such a macro.
fn macro_site(
    graph: &Graph,
    macros: &BTreeMap<&str, BTreeSet<(&str, CrateId)>>,
    reference: &Ref,
    names: &[String],
) -> Option<String> {
    let written = macros.get(called_macro(reference)?)?;
    let visible = visible_crates(graph, reference.krate, reference.origin == Origin::Doc);
    written
        .iter()
        .find(|(first, owner)| names.iter().any(|name| name == first) && visible.contains(owner))
        .map(|&(_, owner)| graph.crates[owner].name.clone())
}

/// The usage context of a reference, or `None` when no rule counts it.
fn ref_context(graph: &Graph, kind: CrateKind, reference: &Ref) -> Option<Context> {
    let test = reference.test_only || is_test_module(graph, reference.module);
    context_of(kind, test, reference.origin == Origin::Doc)
}

/// The wanted crate name of a reference and the way the reference names it.
/// Each macro call whose name is in `includes` is a site too.
fn ref_site(
    reference: &Ref,
    includes: &FxHashSet<&str>,
    wanted: &impl Fn(&str) -> Option<String>,
) -> Option<(String, &'static str)> {
    if reference.origin == Origin::Pattern {
        return None;
    }
    match &reference.kind {
        RefKind::Path { segments, .. } | RefKind::RecordField { segments, .. } => {
            let name = segments.first().and_then(|first| wanted(first))?;
            Some((name, via_of(reference.origin)))
        }
        RefKind::Macro(name) if includes.contains(name.as_str()) => Some((name.clone(), "include")),
        _ => None,
    }
}

/// The name of the way that a path of `origin` names a crate.
const fn via_of(origin: Origin) -> &'static str {
    match origin {
        Origin::Body | Origin::Signature | Origin::Pattern => "path",
        Origin::Macro | Origin::PublicMacro => "macro-tokens",
        Origin::Attr => "attribute",
        Origin::Doc => "doc-code",
        Origin::DocLink => "doc-link",
    }
}

/// Adds the use of one reference to the usage of `package`.
fn add_ref(
    usage: &mut BTreeMap<String, PackageUsage>,
    package: &str,
    reference: &Ref,
    context: Context,
    includes: &FxHashSet<&str>,
) {
    if reference.origin == Origin::Pattern {
        return;
    }
    match &reference.kind {
        RefKind::Path { segments, .. } | RefKind::RecordField { segments, .. } => {
            if let Some(first) = segments.first() {
                add(usage, package, first, context);
                if reference.invocation {
                    add_invoked(usage, package, first, invoked_context(reference, context));
                }
            }
        }
        RefKind::Macro(name) if includes.contains(name.as_str()) => {
            usage
                .entry(package.to_owned())
                .or_default()
                .included
                .insert(context);
        }
        RefKind::Macro(_)
        | RefKind::Attribute(_)
        | RefKind::Method(_)
        | RefKind::Field(_)
        | RefKind::Member(_) => {}
    }
}

/// The one name of an attribute, or of a macro call in the place of an item,
/// that an import can bring into scope from another crate.
fn single_invocation(reference: &Ref) -> Option<&str> {
    match &reference.kind {
        RefKind::Attribute(name) => Some(name),
        RefKind::Macro(name) if reference.invocation && name != "include" => Some(name),
        _ => None,
    }
}

/// Adds the crates outside the workspace whose attribute or item macro a
/// one-name call can be, for example `#[name]` after `use krate::prelude::*;`.
fn add_single_invocations(graph: &Graph, usage: &mut BTreeMap<String, PackageUsage>) {
    let loaded = macro_use_crates(graph);
    let mut resolver: Option<Resolver<'_>> = None;
    for reference in &graph.refs {
        let Some(name) = single_invocation(reference) else {
            continue;
        };
        let krate = &graph.crates[reference.krate];
        let Some(context) = ref_context(graph, krate.kind, reference) else {
            continue;
        };
        let resolver = resolver.get_or_insert_with(|| Resolver::new(graph));
        let context = invoked_context(reference, context);
        let origins = resolver.outside_origins(reference.module, name);
        let from_macro_use = loaded.get(&reference.krate).into_iter().flatten();
        for origin in origins.iter().chain(from_macro_use) {
            add_invoked(usage, &krate.package, origin, context);
        }
    }
}

/// The crates outside the workspace that `#[macro_use] extern crate` loads,
/// for each crate. Their macros are in scope by one name in the whole crate.
fn macro_use_crates(graph: &Graph) -> BTreeMap<CrateId, Vec<String>> {
    let mut loaded: BTreeMap<CrateId, Vec<String>> = BTreeMap::new();
    for import in graph.imports.iter().filter(|import| import.macro_use) {
        let [name] = import.path.as_slice() else {
            continue;
        };
        let outside = graph.crates[import.krate]
            .externs
            .iter()
            .any(|entry| entry.target.is_none() && entry.name == *name);
        if outside {
            loaded.entry(import.krate).or_default().push(name.clone());
        }
    }
    loaded
}

/// The usage of each package, keyed by package name. `root` is the
/// workspace root, for the files of the build scripts.
pub fn collect(graph: &Graph, root: &Path) -> BTreeMap<String, PackageUsage> {
    let mut usage: BTreeMap<String, PackageUsage> = BTreeMap::new();
    for krate in &graph.crates {
        usage.entry(krate.package.clone()).or_default();
    }
    for (package, names) in build_script_names(graph, root) {
        usage.entry(package).or_default().generated = Some(names);
    }
    for import in &graph.imports {
        let krate = &graph.crates[import.krate];
        let Some(context) = context_of(krate.kind, is_test_module(graph, import.module), false)
        else {
            continue;
        };
        if let Some(first) = import.path.first() {
            add(&mut usage, &krate.package, first, context);
        }
    }
    let includes = include_macros(graph);
    for reference in &graph.refs {
        let krate = &graph.crates[reference.krate];
        if let Some(context) = ref_context(graph, krate.kind, reference) {
            add_ref(&mut usage, &krate.package, reference, context, &includes);
        }
    }
    add_outputs(graph, &mut usage);
    add_macro_names(graph, &mut usage);
    add_single_invocations(graph, &mut usage);
    usage
}

/// Adds the names in the output of each workspace proc-macro to the packages that
/// can call the macro. The output is code of the crate with the call.
fn add_outputs(graph: &Graph, usage: &mut BTreeMap<String, PackageUsage>) {
    let written = output_names(graph);
    if written.is_empty() {
        return;
    }
    for (krate, expansion) in expansions(graph) {
        let Some(names) = written.get(&krate) else {
            continue;
        };
        for caller in expansion.callers.iter().map(|&id| &graph.crates[id]) {
            let used = usage.entry(caller.package.clone()).or_default();
            for entry in &caller.externs {
                if entry
                    .target
                    .is_some_and(|id| expansion.sources.contains(&id))
                {
                    let output = used.outputs.entry(entry.name.clone()).or_default();
                    output.extend(names.iter().cloned());
                }
            }
        }
    }
}

/// The first name of each path in the output tokens of each crate. The tests of a
/// proc-macro crate do not run the macro in a caller, so their tokens do not count.
fn output_names(graph: &Graph) -> BTreeMap<CrateId, BTreeSet<String>> {
    let mut written: BTreeMap<CrateId, BTreeSet<String>> = BTreeMap::new();
    for reference in &graph.refs {
        if reference.output
            && !reference.test_only
            && !is_test_module(graph, reference.module)
            && let RefKind::Path { segments, .. } = &reference.kind
        {
            let names = written.entry(reference.krate).or_default();
            names.extend(segments.first().cloned());
        }
    }
    written
}

/// The names that each exported macro of the workspace writes into the crate with
/// the call: the first name of each path in the tokens of the definition, with the
/// crate of the definition. The names of a second macro that the tokens call count
/// too. The match is by name, so it can only give too much credit.
fn macro_names(graph: &Graph) -> BTreeMap<&str, BTreeSet<(&str, CrateId)>> {
    let mut names: BTreeMap<&str, BTreeSet<(&str, CrateId)>> = BTreeMap::new();
    let mut calls = BTreeSet::new();
    for reference in &graph.refs {
        if let RefKind::Path { segments, .. } = &reference.kind
            && let (Some(first), Some(last)) = (segments.first(), segments.last())
            && let Some(owner) = reference.owner.map(|owner| &graph.items[owner])
            && owner.flags.macro_export
        {
            let written = names.entry(owner.name.as_str()).or_default();
            written.insert((first.as_str(), owner.krate));
            calls.insert((owner.name.as_str(), last.as_str()));
        }
    }
    calls.retain(|(_, called)| names.contains_key(called));
    loop {
        let before = names.clone();
        for &(name, called) in &calls {
            names.entry(name).or_default().extend(&before[called]);
        }
        if names == before {
            return names;
        }
    }
}

/// The name of the macro that a reference can call. In the tokens of another
/// macro and in documentation code, the graph has a path in place of a call.
fn called_macro(reference: &Ref) -> Option<&str> {
    match (&reference.kind, reference.origin) {
        (RefKind::Macro(name), _) => Some(name),
        (RefKind::Path { segments, .. }, Origin::Macro | Origin::PublicMacro | Origin::Doc) => {
            segments.last().map(String::as_str)
        }
        _ => None,
    }
}

/// Adds the names of [`macro_names`] to each package that calls the macro, in the
/// context of the call. Without `$crate`, such a name is a crate of the caller. A
/// macro of a crate that the caller cannot reach is another macro.
fn add_macro_names(graph: &Graph, usage: &mut BTreeMap<String, PackageUsage>) {
    let macros = macro_names(graph);
    let mut calls = BTreeSet::new();
    for reference in &graph.refs {
        let krate = &graph.crates[reference.krate];
        if let Some(name) = called_macro(reference)
            && macros.contains_key(name)
            && let Some(context) = ref_context(graph, krate.kind, reference)
        {
            let doc = reference.origin == Origin::Doc;
            calls.insert((reference.krate, doc, name, context));
        }
    }
    let mut visible = BTreeMap::new();
    for (krate, doc, name, context) in calls {
        let seen = visible
            .entry((krate, doc))
            .or_insert_with(|| visible_crates(graph, krate, doc));
        for (written, owner) in &macros[name] {
            if seen.contains(owner) {
                add(usage, &graph.crates[krate].package, written, context);
            }
        }
    }
}

/// The names that the build script of each package can write into generated
/// code: each `name::` in the text of its files, also in strings. Keyed by
/// package name. A package without a build script has no entry.
pub fn build_script_names(graph: &Graph, root: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, krate) in graph.crates.iter().enumerate() {
        if krate.kind != CrateKind::Build {
            continue;
        }
        let files: BTreeSet<&str> = graph
            .items
            .iter()
            .filter(|item| item.krate == id)
            .map(|item| item.file.as_str())
            .collect();
        let package = names.entry(krate.package.clone()).or_default();
        for file in files {
            if let Ok(text) = fs::read_to_string(root.join(file)) {
                package.extend(path_prefixes(&text));
            }
        }
    }
    names
}

/// Each `name::` in the text of the `.rs` files in the `tests` folder of the
/// package at `package`.
pub fn compile_test_names(package: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    list_rust_files(package, Path::new("tests"), &mut files);
    files
        .iter()
        .filter_map(|file| fs::read_to_string(package.join(file)).ok())
        .flat_map(|text| path_prefixes(&text))
        .collect()
}

/// Each identifier that `::` follows in the text. A lexical scan, so it also
/// sees the paths in strings and comments. Extra names only give more credit.
fn path_prefixes(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut start: Option<usize> = None;
    for (index, byte) in bytes.iter().enumerate() {
        if byte.is_ascii_alphanumeric() || *byte == b'_' {
            start.get_or_insert(index);
            continue;
        }
        if let Some(begin) = start.take()
            && text[index..].starts_with("::")
            && !bytes[begin].is_ascii_digit()
        {
            names.insert(text[begin..index].to_owned());
        }
    }
    names
}

fn add(usage: &mut BTreeMap<String, PackageUsage>, package: &str, name: &str, context: Context) {
    let name = name.strip_prefix("r#").unwrap_or(name);
    if matches!(name, "crate" | "self" | "super" | "Self" | "$crate") {
        return;
    }
    usage
        .entry(package.to_owned())
        .or_default()
        .names
        .entry(name.to_owned())
        .or_default()
        .insert(context);
}

/// The context of a macro call. Code under a condition such as
/// `all(test, feature = "x")` exists only in a test build, also when the
/// usage of names counts it as the code of the library.
fn invoked_context(reference: &Ref, context: Context) -> Context {
    if context.is_production() && reference.cfg.iter().any(|cfg| requires_test(cfg)) {
        Context::UnitTest
    } else {
        context
    }
}

/// True when a `cfg` condition with no whitespace holds only in a test build:
/// `test`, or `all(..)` with such a part.
fn requires_test(condition: &str) -> bool {
    condition == "test"
        || condition
            .strip_prefix("all(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|list| {
                crate::attrs::split_list(list)
                    .into_iter()
                    .any(requires_test)
            })
}

fn add_invoked(
    usage: &mut BTreeMap<String, PackageUsage>,
    package: &str,
    name: &str,
    context: Context,
) {
    let name = name.strip_prefix("r#").unwrap_or(name);
    usage
        .entry(package.to_owned())
        .or_default()
        .invoked
        .entry(name.to_owned())
        .or_default()
        .insert(context);
}

/// The context of code in a crate of `kind`. `doc` marks a code block in the
/// documentation. rustdoc tests only the code blocks of a library, so the
/// documentation of another crate kind has no context.
const fn context_of(kind: CrateKind, test: bool, doc: bool) -> Option<Context> {
    let context = match kind {
        CrateKind::Lib | CrateKind::ProcMacro if doc => Context::Doctest,
        _ if doc => return None,
        CrateKind::Build => Context::Build,
        CrateKind::Test => Context::Test,
        CrateKind::Bench => Context::Bench,
        CrateKind::Example => Context::Example,
        _ if test => Context::UnitTest,
        CrateKind::Lib => Context::Lib,
        CrateKind::ProcMacro => Context::ProcMacro,
        CrateKind::Bin => Context::Bin,
    };
    Some(context)
}

/// True when the module or a parent module exists only in test builds.
fn is_test_module(graph: &Graph, module: ModuleId) -> bool {
    let mut current = Some(module);
    while let Some(id) = current {
        if graph.modules[id]
            .item
            .is_some_and(|item| graph.items[item].test_only)
        {
            return true;
        }
        current = graph.modules[id].parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_holds_only_in_a_test_build_when_each_build_needs_test() {
        for condition in [
            "test",
            "all(test,feature=\"a\")",
            "all(unix,all(test,windows))",
        ] {
            assert!(requires_test(condition), "{condition}");
        }
        for condition in [
            "unix",
            "any(test,unix)",
            "not(test)",
            "all(unix,feature=\"test\")",
        ] {
            assert!(!requires_test(condition), "{condition}");
        }
    }

    #[test]
    fn path_prefixes_are_found_in_code_and_strings() {
        let found =
            path_prefixes("use std::fs;\nlet s = \"pub fn g() { alpha::f(); ::beta::X }\"; 1::x");
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(found, ["alpha", "beta", "std"]);
    }

    fn usage_of(names: &[(&str, Context)]) -> PackageUsage {
        let mut usage = PackageUsage::default();
        for (name, context) in names {
            usage
                .names
                .entry((*name).to_owned())
                .or_default()
                .insert(*context);
        }
        usage
    }

    #[test]
    fn macro_crate_suffixes_give_credit_to_the_runtime_crate() {
        for suffix in [
            "_derive",
            "_derives",
            "_macro",
            "_macros",
            "_impl",
            "_internal",
            "_attributes",
        ] {
            let usage = usage_of(&[(&format!("alpha{suffix}"), Context::Lib)]);
            assert_eq!(
                usage.contexts("alpha"),
                BTreeSet::from([Context::Lib]),
                "{suffix}"
            );
        }
    }

    #[test]
    fn known_macro_crate_pairs_give_credit_to_the_runtime_crate() {
        let usage = usage_of(&[("num_derive", Context::Lib), ("serde_repr", Context::Test)]);
        assert_eq!(usage.contexts("num_traits"), BTreeSet::from([Context::Lib]));
        assert_eq!(usage.contexts("serde"), BTreeSet::from([Context::Test]));
        assert!(usage.contexts("alpha").is_empty());
    }

    #[test]
    fn documentation_of_a_crate_that_rustdoc_does_not_test_gives_no_credit() {
        for kind in [
            CrateKind::Bin,
            CrateKind::Test,
            CrateKind::Bench,
            CrateKind::Example,
            CrateKind::Build,
        ] {
            assert_eq!(context_of(kind, false, true), None, "{kind:?}");
        }
        assert_eq!(
            context_of(CrateKind::Lib, false, true),
            Some(Context::Doctest)
        );
        assert_eq!(
            context_of(CrateKind::Bin, true, false),
            Some(Context::UnitTest)
        );
    }

    #[test]
    fn pattern_ref_does_not_credit_a_crate_name() {
        let make_ref = |origin| Ref {
            krate: 0,
            module: 0,
            owner: None,
            kind: RefKind::Path {
                segments: vec!["ext".to_owned()],
                global: false,
            },
            origin,
            test_only: false,
            under_cfg: false,
            file: 0,
            line: 1,
            cfg: Vec::new(),
            output: false,
            invocation: false,
            included: false,
        };
        let wanted = |name: &str| (name == "ext").then(|| name.to_owned());
        let pattern = make_ref(Origin::Pattern);
        assert_eq!(ref_site(&pattern, &FxHashSet::default(), &wanted), None);
        let mut usage = BTreeMap::new();
        add_ref(
            &mut usage,
            "app",
            &pattern,
            Context::Lib,
            &FxHashSet::default(),
        );
        assert!(usage.is_empty());

        let body = make_ref(Origin::Body);
        assert_eq!(
            ref_site(&body, &FxHashSet::default(), &wanted),
            Some(("ext".to_owned(), "path"))
        );
        add_ref(
            &mut usage,
            "app",
            &body,
            Context::Lib,
            &FxHashSet::default(),
        );
        assert!(usage["app"].contexts("ext").contains(&Context::Lib));
    }
}
