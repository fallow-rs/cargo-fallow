//! `deps --trace <dependency>`: each declaration of one dependency, each use
//! site in each target, and its findings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;

use cargo_metadata::DependencyKind;
use ra_ap_parser::LexedStr;
use ra_ap_syntax::SyntaxKind;
use serde::Serialize;

use super::analyze;
use super::manifest::{self, Section};
use super::report::{Finding, SkippedPackage};
use super::usage::{self, Context, Site};
use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::graph::{Graph, crate_name};
use crate::parse::Edition;
use crate::workspace::{self, Workspace};

/// The `kind` of the trace document.
pub const KIND: &str = "deps-trace";

/// The trace of one dependency. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DepsTrace {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the trace shape.
    pub schema_version: u32,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// Always `deps-trace`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// The value of `--trace`.
    pub package_name: String,
    /// True when code of a package that declares the dependency uses it.
    /// `used` of each declaration tells which entry the code uses.
    pub is_used: bool,
    /// The entries in Cargo.toml that declare the dependency, sorted by
    /// manifest and line.
    pub declarations: Vec<Declaration>,
    /// Each place in code that uses the dependency, sorted by package, file
    /// and line.
    pub uses: Vec<TracedSite>,
    /// Concrete reference sites with column, imported names, and source text.
    /// Populated when `--sites` is passed to `trace --dependency`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<DependencySite>,
    /// The findings of the `deps` check for the dependency.
    pub findings: Vec<Finding>,
    /// The declaring packages that the `deps` check does not judge, with the
    /// reason, for example a file that did not parse.
    pub skipped: Vec<SkippedPackage>,
}

/// One entry in Cargo.toml.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[schemars(rename = "DepsTraceDeclaration")]
pub struct Declaration {
    /// The `Cargo.toml` path, relative to the workspace root.
    pub manifest_path: String,
    /// The one-based line of the entry, when the scan found it.
    pub line: Option<u32>,
    /// The package. A `[workspace.dependencies]` entry has none.
    pub package: Option<String>,
    /// The table: `dependencies`, `dev-dependencies`, `build-dependencies` or
    /// `workspace.dependencies`.
    pub section: &'static str,
    /// The platform of a `[target.<platform>.*]` table.
    pub platform: Option<String>,
    /// The key in Cargo.toml: the dependency name or its rename.
    pub key: String,
    /// The crate name in code, when the resolve gives it.
    pub code_name: Option<String>,
    /// True for an optional dependency.
    pub optional: bool,
    /// True when code of the package of the entry uses the dependency: the
    /// build script for a build entry, another part for another entry. A
    /// `[workspace.dependencies]` entry is used when a member inherits it.
    pub used: bool,
}

/// One place in code.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct TracedSite {
    /// The package of the code.
    pub package: String,
    /// The file, relative to the workspace root.
    pub file: String,
    /// The one-based line, or `None` when the place is not known. For macro
    /// tokens, the line where the macro call starts. For an attribute, the
    /// line of the attribute. For a documentation code block, the first code
    /// line of the block.
    pub line: Option<u32>,
    /// The part of the package, as in the `used_by` list of a finding.
    #[schemars(extend("enum" = [
        "lib", "proc-macro", "bin", "unit-test", "doctest", "test", "bench",
        "example", "build-script"
    ]))]
    pub context: &'static str,
    /// How the code uses the dependency.
    #[schemars(extend("enum" = [
        "import", "path", "macro-tokens", "attribute", "doc-code", "doc-link", "macro-crate",
        "include"
    ]))]
    pub via: &'static str,
    /// The crate name in the code. For `macro-crate`, the name of the macro
    /// crate whose output uses the dependency.
    pub name: String,
}

/// One concrete reference site of a dependency, emitted with `--sites`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct DependencySite {
    /// The workspace package containing the reference.
    pub package: String,
    /// The workspace-relative file path.
    pub path: String,
    /// The one-based line number.
    pub line: u32,
    /// The one-based column number on `line`.
    pub col: u32,
    /// The part of the package (`lib`, `bin`, `test`, etc.).
    pub context: &'static str,
    /// How the code uses the dependency (`import`, `path`, etc.).
    pub via: &'static str,
    /// Imported names or path tails referenced at this site.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_names: Vec<String>,
    /// Trimmed source line at `line`.
    pub text: String,
}

/// Traces the dependency `target`: a key in Cargo.toml or a package name.
pub fn trace(
    workspace: &Workspace,
    metadata: &cargo_metadata::Metadata,
    module_graph: &Graph,
    target: &str,
    include_sites: bool,
) -> Result<DepsTrace, CliError> {
    let mut usage = usage::collect(module_graph, workspace.root.as_std_path());
    analyze::add_codegen_names(metadata, &mut usage);
    let matches = |key: &str, name: &str| {
        key == target || name == target || crate_name(key) == crate_name(target)
    };
    let inputs = Inputs {
        metadata,
        module_graph,
        usage: &usage,
    };
    let mut declarations = Vec::new();
    let mut uses = Vec::new();
    let mut inherited: BTreeSet<String> = BTreeSet::new();
    for package in metadata.workspace_packages() {
        let manifest_path = workspace::relative_path(&workspace.root, &package.manifest_path);
        let entries = fs::read_to_string(&package.manifest_path)
            .map_or_default(|text| manifest::entries(&text));
        let mut free = entries.clone();
        for dependency in &package.dependencies {
            let key = dependency.rename.as_deref().unwrap_or(&dependency.name);
            if !matches(key, &dependency.name) {
                continue;
            }
            let (declaration, sites) =
                declaration_of(&inputs, package, dependency, &mut free, &manifest_path);
            uses.extend(sites);
            declarations.push(declaration);
        }
        inherited.extend(
            entries
                .iter()
                .filter(|entry| entry.inherits)
                .map(|entry| entry.key.clone()),
        );
    }
    declarations.extend(workspace_declarations(
        workspace,
        &|key| matches(key, key),
        &inherited,
    ));
    if declarations.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("no Cargo.toml of the workspace declares `{target}`"),
        )
        .with_help("Give the key of the dependency in Cargo.toml or its package name."));
    }
    declarations.sort();
    declarations.dedup();
    uses.sort();
    uses.dedup();
    let analysis = analyze::analyze(workspace, metadata, module_graph);
    let declaring: BTreeSet<&str> = declarations
        .iter()
        .filter_map(|entry| entry.package.as_deref())
        .collect();
    let skipped = analysis
        .skipped
        .iter()
        .filter(|skipped| declaring.contains(skipped.package.as_str()))
        .cloned()
        .collect();
    let mut findings: Vec<Finding> = analysis
        .findings
        .into_iter()
        .filter(|finding| {
            matches(
                &finding.dependency,
                finding
                    .package_name
                    .as_deref()
                    .unwrap_or(&finding.dependency),
            )
        })
        .collect();
    findings.sort_by(|a, b| {
        (&a.manifest_path, a.line, a.rule).cmp(&(&b.manifest_path, b.line, b.rule))
    });
    let sites = if include_sites {
        collect_dependency_sites(workspace, module_graph, &uses)
    } else {
        Vec::new()
    };
    Ok(DepsTrace {
        protocol_version: crate::report::PROTOCOL_VERSION,
        schema_version: crate::trace::SCHEMA_VERSION,
        version: crate::report::TOOL_VERSION,
        kind: KIND,
        language: "rust",
        package_name: target.to_owned(),
        is_used: !uses.is_empty(),
        declarations,
        uses,
        sites,
        findings,
        skipped,
    })
}

/// Enriches each traced use site with 1-based column, imported/referenced names,
/// and the trimmed source line.
fn collect_dependency_sites(
    workspace: &Workspace,
    module_graph: &Graph,
    uses: &[TracedSite],
) -> Vec<DependencySite> {
    let root = workspace.root.as_std_path();
    let mut file_lines: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let names_by_site = collect_site_names(module_graph);

    let mut sites = Vec::new();
    for site in uses {
        let Some(line_no) = site.line else {
            continue;
        };
        let lines = file_lines.entry(site.file.clone()).or_insert_with(|| {
            fs::read_to_string(root.join(&site.file))
                .map_or_default(|text| text.lines().map(str::to_owned).collect())
        });
        let raw_line = usize::try_from(line_no)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|idx| lines.get(idx))
            .map_or_default(String::as_str);
        let graph_names: Vec<String> = names_by_site
            .get(&(
                site.package.as_str(),
                site.file.as_str(),
                line_no,
                site.name.as_str(),
            ))
            .map_or_default(|set| set.iter().cloned().collect());
        let occurrences = token_occurrences(raw_line, &site.name);
        if occurrences.is_empty() {
            sites.push(DependencySite {
                package: site.package.clone(),
                path: site.file.clone(),
                line: line_no,
                col: first_non_space_col(raw_line),
                context: site.context,
                via: site.via,
                imported_names: graph_names,
                text: raw_line.trim().to_owned(),
            });
            continue;
        }
        let multi = occurrences.len() > 1;
        for (col, tail) in occurrences {
            let imported_names = match tail {
                Some(name) if multi || graph_names.is_empty() => vec![name],
                _ => graph_names.clone(),
            };
            sites.push(DependencySite {
                package: site.package.clone(),
                path: site.file.clone(),
                line: line_no,
                col,
                context: site.context,
                via: site.via,
                imported_names,
                text: raw_line.trim().to_owned(),
            });
        }
    }
    sites.sort();
    sites.dedup();
    sites
}

type SiteNameKey<'a> = (&'a str, &'a str, u32, &'a str);

fn collect_site_names(module_graph: &Graph) -> BTreeMap<SiteNameKey<'_>, BTreeSet<String>> {
    let mut names_by_site: BTreeMap<SiteNameKey<'_>, BTreeSet<String>> = BTreeMap::new();
    collect_import_site_names(module_graph, &mut names_by_site);
    collect_ref_site_names(module_graph, &mut names_by_site);
    names_by_site
}

fn collect_import_site_names<'a>(
    module_graph: &'a Graph,
    names_by_site: &mut BTreeMap<SiteNameKey<'a>, BTreeSet<String>>,
) {
    for import in &module_graph.imports {
        let Some(first) = import.path.first() else {
            continue;
        };
        let first = first.strip_prefix("r#").unwrap_or(first);
        let Some(file) = usize::try_from(import.file)
            .ok()
            .and_then(|idx| module_graph.paths.get(idx))
        else {
            continue;
        };
        let package = module_graph.crates[import.krate].package.as_str();
        let entry = names_by_site
            .entry((package, file.as_str(), import.line, first))
            .or_default();
        if import.path.len() > 1 {
            entry.insert(import.path[1..].join("::"));
        } else {
            entry.insert(first.to_owned());
        }
    }
}

fn collect_ref_site_names<'a>(
    module_graph: &'a Graph,
    names_by_site: &mut BTreeMap<SiteNameKey<'a>, BTreeSet<String>>,
) {
    for reference in module_graph.refs() {
        let Some(path) = reference.written_path() else {
            continue;
        };
        let Some(first) = path.first() else {
            continue;
        };
        let first = first.strip_prefix("r#").unwrap_or(first);
        let Some(file) = usize::try_from(reference.file)
            .ok()
            .and_then(|idx| module_graph.paths.get(idx))
        else {
            continue;
        };
        let package = module_graph.crates[reference.krate].package.as_str();
        let entry = names_by_site
            .entry((package, file.as_str(), reference.line, first))
            .or_default();
        if let Some(last) = path.last()
            && last != first
        {
            entry.insert(last.to_owned());
        }
    }
}

/// Finds every exact `IDENT` token occurrence of `name` on `line` that can
/// start a crate path (not preceded by `.` or `<ident>::`), returning
/// `(one_based_col, optional_following_path_tail)`.
fn token_occurrences(line: &str, name: &str) -> Vec<(u32, Option<String>)> {
    let lexed = LexedStr::new(Edition::CURRENT, line);
    let mut found = Vec::new();
    let mut solid_kinds: Vec<SyntaxKind> = Vec::new();
    for index in 0..lexed.len() {
        let kind = lexed.kind(index);
        if matches!(
            kind,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::EOF
        ) {
            continue;
        }
        let raw = lexed.text(index);
        let plain = raw.strip_prefix("r#").unwrap_or(raw);
        let n = solid_kinds.len();
        let after_dot = n >= 1 && solid_kinds[n - 1] == SyntaxKind::DOT;
        let after_ident_colon2 = n >= 3
            && solid_kinds[n - 1] == SyntaxKind::COLON
            && solid_kinds[n - 2] == SyntaxKind::COLON
            && solid_kinds[n - 3] == SyntaxKind::IDENT;
        if kind == SyntaxKind::IDENT && plain == name && !after_dot && !after_ident_colon2 {
            let offset = lexed.text_range(index).start;
            let col = col_of_offset(line, offset);
            let tail = path_tail_after(&lexed, index);
            found.push((col, tail));
        }
        solid_kinds.push(kind);
    }
    found
}

/// Reads the `::seg1::seg2` identifier tail right after token `index`, if any.
fn path_tail_after(lexed: &LexedStr<'_>, mut index: usize) -> Option<String> {
    let mut segments = Vec::new();
    loop {
        let colon1 = next_solid(lexed, index + 1)?;
        if lexed.kind(colon1) != SyntaxKind::COLON {
            break;
        }
        let colon2 = next_solid(lexed, colon1 + 1)?;
        if lexed.kind(colon2) != SyntaxKind::COLON {
            break;
        }
        let seg = next_solid(lexed, colon2 + 1)?;
        if lexed.kind(seg) != SyntaxKind::IDENT {
            break;
        }
        let text = lexed.text(seg);
        segments.push(text.strip_prefix("r#").unwrap_or(text).to_owned());
        index = seg;
    }
    (!segments.is_empty()).then(|| segments.join("::"))
}

fn next_solid(lexed: &LexedStr<'_>, mut index: usize) -> Option<usize> {
    while index < lexed.len() {
        let kind = lexed.kind(index);
        if !matches!(
            kind,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::EOF
        ) {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn first_non_space_col(line: &str) -> u32 {
    let byte_offset = line.find(|ch: char| !ch.is_whitespace()).unwrap_or(0);
    col_of_offset(line, byte_offset)
}

fn col_of_offset(line: &str, byte_offset: usize) -> u32 {
    let chars = line
        .get(..byte_offset)
        .map_or(0, |prefix| prefix.chars().count());
    u32::try_from(chars + 1).unwrap_or(u32::MAX)
}

/// The `[workspace.dependencies]` entries of the root manifest whose key
/// `matches` accepts.
fn workspace_declarations(
    workspace: &Workspace,
    matches: &dyn Fn(&str) -> bool,
    inherited: &BTreeSet<String>,
) -> Vec<Declaration> {
    let root_manifest = workspace.root.join("Cargo.toml");
    let Ok(text) = fs::read_to_string(&root_manifest) else {
        return Vec::new();
    };
    let manifest_path = workspace::relative_path(&workspace.root, &root_manifest);
    manifest::entries(&text)
        .into_iter()
        .filter(|entry| entry.section == Section::Workspace && matches(&entry.key))
        .map(|entry| Declaration {
            manifest_path: manifest_path.clone(),
            line: Some(entry.line),
            package: None,
            section: entry.section.label(),
            platform: None,
            used: inherited.contains(&entry.key),
            key: entry.key,
            code_name: None,
            optional: false,
        })
        .collect()
}

/// The facts of the workspace that each declaration reads.
struct Inputs<'a> {
    metadata: &'a cargo_metadata::Metadata,
    module_graph: &'a Graph,
    usage: &'a BTreeMap<String, usage::PackageUsage>,
}

/// The declaration of one dependency entry of `package`, and the places in
/// the code of the package that use it. Takes the entry out of `entries`.
fn declaration_of(
    inputs: &Inputs<'_>,
    package: &cargo_metadata::Package,
    dependency: &cargo_metadata::Dependency,
    entries: &mut Vec<manifest::Entry>,
    manifest_path: &str,
) -> (Declaration, Vec<TracedSite>) {
    let key = dependency.rename.as_deref().unwrap_or(&dependency.name);
    let section = match dependency.kind {
        DependencyKind::Development => Section::Dev,
        DependencyKind::Build => Section::Build,
        _ => Section::Normal,
    };
    let platform = dependency.target.as_ref().map(ToString::to_string);
    // The check judges only a dependency that the resolve has.
    let code_name = workspace::resolved_packages(inputs.metadata, package, dependency)
        .map(|resolved| analyze::code_name(dependency, &resolved));
    let mut declaration = Declaration {
        manifest_path: manifest_path.to_owned(),
        line: manifest::take_line(entries, |entry| {
            entry.declares(
                section.label(),
                platform.as_deref(),
                key,
                dependency.optional,
            )
        }),
        package: Some(package.name.to_string()),
        section: section.label(),
        platform,
        key: key.to_owned(),
        code_name: code_name.clone(),
        optional: dependency.optional,
        used: false,
    };
    let Some(code_name) = code_name else {
        return (declaration, Vec::new());
    };
    let used = inputs.usage.get(package.name.as_str());
    let mut names = vec![code_name.clone()];
    names.extend(used.map_or_default(|used| used.macro_crates(&code_name)));
    let include = used.is_some_and(|used| used.can_generate(&code_name));
    let sites = usage::sites(inputs.module_graph, &package.name, &names, include);
    // A build entry serves the build script. Another entry serves the other
    // parts.
    declaration.used = sites
        .iter()
        .any(|site| (site.context == Context::Build) == (section == Section::Build));
    let traced = sites
        .into_iter()
        .map(|site| traced_site(&package.name, &code_name, site))
        .collect();
    (declaration, traced)
}

fn traced_site(package: &str, code_name: &str, site: Site) -> TracedSite {
    let via = if site.name == code_name || site.via == "include" {
        site.via
    } else {
        "macro-crate"
    };
    TracedSite {
        package: package.to_owned(),
        file: site.file,
        line: site.line,
        context: site.context.label(),
        via,
        name: site.name,
    }
}

impl DepsTrace {
    /// The trace as text for a person.
    pub fn human(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(
            text,
            "cargo fallow dead-code --trace-dependency {}",
            printable(&self.package_name)
        );
        let _ = writeln!(text, "\ndeclarations:");
        for entry in &self.declarations {
            let owner = entry
                .package
                .as_deref()
                .map_or_else(|| "workspace".to_owned(), |package| format!("`{package}`"));
            let _ = writeln!(
                text,
                "  {}:{} [{}] `{}` in {}{}",
                printable(&entry.manifest_path),
                crate::trace::line_text(entry.line),
                printable(entry.section),
                printable(&entry.key),
                printable(&owner),
                if entry.optional { " (optional)" } else { "" }
            );
        }
        let _ = writeln!(text, "\nuses:");
        if self.uses.is_empty() {
            let _ = writeln!(text, "  no code of a declaring package uses it");
        }
        for site in &self.uses {
            let _ = writeln!(
                text,
                "  {}:{} {} in {} of `{}`",
                printable(&site.file),
                crate::trace::line_text(site.line),
                site.via,
                site.context,
                printable(&site.package)
            );
        }
        if !self.sites.is_empty() {
            let _ = writeln!(text, "\nsites ({}):", self.sites.len());
            for site in &self.sites {
                let names = if site.imported_names.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", site.imported_names.join(", "))
                };
                let _ = writeln!(
                    text,
                    "  {}:{}:{} ({}) {}{}  {}",
                    printable(&site.path),
                    site.line,
                    site.col,
                    printable(&site.package),
                    site.via,
                    printable(&names),
                    printable(&site.text)
                );
            }
        }
        for skipped in &self.skipped {
            let _ = writeln!(
                text,
                "\nthe check does not judge `{}`: {}",
                printable(&skipped.package),
                printable(&skipped.reason)
            );
        }
        if !self.findings.is_empty() {
            let _ = writeln!(text, "\nfindings:");
            for finding in &self.findings {
                let _ = writeln!(
                    text,
                    "  {}:{} {}",
                    printable(&finding.manifest_path),
                    crate::trace::line_text(finding.line),
                    finding.rule.as_str()
                );
            }
        }
        text
    }
}
