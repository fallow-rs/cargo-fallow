//! Boundary rules for existing and proposed workspace paths.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use super::{Kind, Names, Settings, package_of, used_paths};
use crate::console::printable;
use crate::error::CliError;
use crate::modules::{is_rust_file, matches_prefix, parent};
use crate::rules::{Level, Rules};
use crate::structure::config::{self, SourceScope};
use crate::structure::source;
use crate::workspace::{Member, Workspace};

/// The rules for each path in argument order.
#[derive(Serialize, schemars::JsonSchema)]
pub struct GuardReport<'a> {
    kind: &'static str,
    language: &'static str,
    version: &'static str,
    files: Vec<GuardFile<'a>>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct GuardFile<'a> {
    path: String,
    exists: bool,
    package: Option<String>,
    modules: Vec<String>,
    rules: Vec<GuardRule<'a>>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct GuardRule<'a> {
    #[schemars(extend("enum" = ["warn", "error"]))]
    severity: &'static str,
    #[serde(flatten)]
    policy: Policy<'a>,
}

/// Each rule retains its manifest fields, including exceptions.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Policy<'a> {
    CrateDependency(config::CrateRule),
    SourcePattern(&'a config::SourceRule),
    ModulePath(&'a config::ModuleRule),
    ItemPath(&'a config::ItemRule),
    GlobReexport(&'a config::ReexportRule),
    CfgPath(&'a config::CfgRule),
}

impl Policy<'_> {
    fn key(&self) -> (&str, Kind) {
        match self {
            Self::CrateDependency(r) => (&r.rule, Kind::CrateDependency),
            Self::SourcePattern(r) => (&r.rule, Kind::SourcePattern),
            Self::ModulePath(r) => (&r.rule, Kind::ModulePath),
            Self::ItemPath(r) => (&r.rule, Kind::ItemPath),
            Self::GlobReexport(r) => (&r.rule, Kind::GlobReexport),
            Self::CfgPath(r) => (&r.rule, Kind::CfgPath),
        }
    }

    fn limits(&self, path: &str) -> String {
        let limits = |deny: &[String], allow: &[String]| {
            let mut text = format!("deny {}", deny.join(", "));
            if !allow.is_empty() {
                let _ = write!(text, ", allow {}", allow.join(", "));
            }
            text
        };
        match self {
            Self::CrateDependency(r) => {
                let mut text = limits(&r.deny, &r.allow);
                if let Some(kinds) = &r.kinds {
                    let kinds: Vec<_> = kinds.iter().copied().map(super::kind_name).collect();
                    let _ = write!(text, " for {} dependencies", kinds.join(", "));
                }
                text
            }
            Self::ModulePath(r) => {
                format!("{} from {}", limits(&r.deny, &r.allow), r.from.join(", "))
            }
            Self::SourcePattern(r) => {
                let mut text = limits(&r.deny, &[]);
                if r.scope == SourceScope::Production {
                    text.push_str(" in production code");
                }
                if let Some(entry) = r
                    .allow
                    .iter()
                    .find(|e| super::sources::normalize(&e.path) == path)
                {
                    let _ = write!(text, ", allow {} matches", entry.max);
                    if !entry.require.is_empty() {
                        let _ = write!(text, ", require {}", entry.require.join(", "));
                    }
                }
                text
            }
            Self::ItemPath(r) => {
                let mut text = limits(&r.deny, &[]);
                if !r.allow_via.is_empty() {
                    let _ = write!(text, ", allow via {}", r.allow_via.join(", "));
                }
                text
            }
            Self::GlobReexport(r) => limits(&r.deny, &[]),
            Self::CfgPath(r) => format!("check builds {:?}", r.builds),
        }
    }
}

impl GuardReport<'_> {
    /// A summary of the restrictions on each path.
    pub fn human(&self) -> String {
        let mut text = String::new();
        for file in &self.files {
            let state = if file.exists { "existing" } else { "proposed" };
            let _ = writeln!(text, "{} ({state})", printable(&file.path));
            if file.rules.is_empty() {
                text.push_str("  No boundary rules apply.\n");
            }
            for rule in &file.rules {
                let (name, kind) = rule.policy.key();
                let _ = writeln!(
                    text,
                    "  {} {} ({}): {}",
                    rule.severity,
                    printable(name),
                    kind.as_str(),
                    printable(&rule.policy.limits(&file.path))
                );
            }
        }
        text
    }
}

/// A file can belong to several targets, including targets outside its folder.
type Owners = BTreeMap<String, BTreeSet<Vec<String>>>;

fn declared(workspace: &Workspace, paths: &BTreeSet<&str>) -> BTreeMap<String, Owners> {
    let root = workspace.root.as_std_path();
    let mut found = BTreeMap::new();
    if paths.is_empty() {
        return found;
    }
    for member in &workspace.members {
        for walk in super::sources::parallel_map(&member.targets, |target| used_paths(root, target))
        {
            for file in walk.files {
                let Some(path) = crate::modules::normalize(Path::new(&file.path)) else {
                    continue;
                };
                if paths.contains(path.as_str()) {
                    found
                        .entry(path)
                        .or_insert_with(Owners::new)
                        .entry(member.name.clone())
                        .or_default()
                        .extend(file.modules.into_iter().map(|m| m.path));
                }
            }
        }
    }
    found
}

/// The Cargo option that controls discovery of a new target root.
fn discovery(path: &str) -> Option<&'static str> {
    if path == "src/lib.rs" {
        return Some("autolib");
    }
    if path == "src/main.rs" {
        return Some("autobins");
    }
    if path == "build.rs" {
        return Some("build");
    }
    ["src/bin/", "examples/", "tests/", "benches/"]
        .into_iter()
        .zip(["autobins", "autoexamples", "autotests", "autobenches"])
        .find_map(|(dir, option)| {
            let tail = path.strip_prefix(dir)?;
            let name = tail.strip_suffix("/main.rs").unwrap_or(tail);
            (!name.contains('/') && !name.starts_with('.')).then_some(option)
        })
}

fn new_target(root: &Path, member: &Member, file: &str) -> Option<&'static str> {
    let relative = Path::new(file)
        .strip_prefix(parent(&member.manifest_path))
        .ok()?;
    let option = discovery(relative.to_str()?)?;
    let text = std::fs::read_to_string(root.join(&member.manifest_path)).ok()?;
    let manifest = toml_edit::Document::parse(&text).ok()?;
    let setting = manifest.get("package")?.get(option);
    if setting.and_then(toml_edit::Item::as_bool) == Some(false)
        || setting.and_then(toml_edit::Item::as_str).is_some()
        || option == "autolib" && manifest.contains_key("lib")
    {
        return None;
    }
    Some(option)
}

/// Use the nearest target directory when the module tree does not yet
/// contain the file. Both `name.rs` and `name/mod.rs` declare `name`.
fn proposed(member: &Member, file: &str) -> Option<Vec<String>> {
    let mut module = vec!["crate".to_owned()];
    if member.targets.iter().any(|target| target.src_path == file) {
        return Some(module);
    }
    let dir = member
        .targets
        .iter()
        .map(|target| parent(&target.src_path))
        .filter(|dir| Path::new(file).starts_with(dir))
        .max_by_key(|dir| dir.len())?;
    let relative = Path::new(file).strip_prefix(dir).ok()?.with_extension("");
    let mut segments: Vec<_> = relative
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    if segments.last().is_some_and(|s| s == "mod") {
        segments.pop();
    }
    module.extend(segments);
    Some(module)
}

struct Context<'a> {
    settings: &'a Settings,
    modules: Vec<(&'a config::ModuleRule, super::RulePaths)>,
    names: Names<'a>,
    levels: Rules,
    tests: BTreeSet<String>,
    pruned: rustc_hash::FxHashSet<String>,
}

impl<'a> Context<'a> {
    fn active(&self, policy: Policy<'a>) -> Option<GuardRule<'a>> {
        let (name, kind) = policy.key();
        let severity = match self.levels.level(&[name, kind.as_str(), "boundaries"]) {
            Some(Level::Off) => return None,
            Some(Level::Warn) => "warn",
            _ => "error",
        };
        Some(GuardRule { severity, policy })
    }

    fn source_applies(&self, path: &str, rule: &config::SourceRule) -> bool {
        let file = Path::new(path);
        if rule.scope == SourceScope::Production && self.tests.contains(path) {
            return false;
        }
        !matches_prefix(path, &rule.exclude)
            && rule.paths.iter().any(|prefix| {
                let Ok(relative) = file.strip_prefix(super::sources::normalize(prefix)) else {
                    return false;
                };
                !relative.iter().any(|part| part == ".git")
                    && !self
                        .pruned
                        .iter()
                        .any(|dir| file.starts_with(dir) && !Path::new(prefix).starts_with(dir))
            })
    }

    fn crate_rules(&self, owners: &Owners) -> Result<Vec<GuardRule<'a>>, CliError> {
        let mut rules = Vec::new();
        for r in &self.settings.crates {
            let from = self.names.expand(&r.rule, &r.from)?;
            let expand = |values: &[String]| {
                self.names
                    .expand(&r.rule, values)
                    .map(|v| v.into_iter().collect())
            };
            let deny = expand(&r.deny)?;
            let allow = expand(&r.allow)?;
            if owners.keys().any(|package| from.contains(package)) {
                rules.extend(self.active(Policy::CrateDependency(config::CrateRule {
                    from: from.into_iter().collect(),
                    deny,
                    allow,
                    ..r.clone()
                })));
            }
        }
        Ok(rules)
    }

    fn rules(&self, path: &str, owners: &Owners) -> Result<Vec<GuardRule<'a>>, CliError> {
        let mut rules = self.crate_rules(owners)?;
        if !is_rust_file(path) {
            return Ok(rules);
        }
        let mut add = |policy| rules.extend(self.active(policy));
        let applies = |rule: &str, from: &[String]| {
            self.names
                .expand(rule, from)
                .map(|set| owners.keys().any(|package| set.contains(package)))
        };
        for rule in self
            .settings
            .sources
            .iter()
            .filter(|r| self.source_applies(path, r))
        {
            add(Policy::SourcePattern(rule));
        }
        for (r, paths) in &self.modules {
            if let Some(modules) = owners.get(&r.package)
                && paths
                    .from
                    .iter()
                    .any(|prefix| modules.iter().any(|m| m.starts_with(prefix)))
            {
                add(Policy::ModulePath(r));
            }
        }
        for r in &self.settings.items {
            if applies(&r.rule, &r.from)? {
                add(Policy::ItemPath(r));
            }
        }
        for r in &self.settings.reexports {
            if applies(&r.rule, &r.from)? {
                add(Policy::GlobReexport(r));
            }
        }
        if !owners.is_empty() {
            for r in &self.settings.cfg {
                add(Policy::CfgPath(r));
            }
        }
        Ok(rules)
    }
}

fn inferred(workspace: &Workspace, path: &str, tests: &mut BTreeSet<String>) -> Owners {
    let package = package_of(workspace, path);
    let Some(member) = workspace.members.iter().find(|m| m.name == package) else {
        return Owners::new();
    };
    let mut modules = BTreeSet::new();
    if is_rust_file(path) {
        if let Some(option) = new_target(workspace.root.as_std_path(), member, path) {
            if option == "autotests" {
                tests.insert(path.to_owned());
            }
            modules.insert(vec!["crate".to_owned()]);
        } else {
            modules.extend(proposed(member, path));
        }
    }
    BTreeMap::from([(package, modules)])
}

impl<'a> Context<'a> {
    fn new(workspace: &'a Workspace, settings: &'a Settings) -> Result<Self, CliError> {
        super::cfg::check_rules(&settings.cfg)?;
        for rule in &settings.sources {
            super::check_patterns(rule)?;
        }
        let mut modules = Vec::new();
        for rule in &settings.modules {
            if let Some((_, paths)) = super::module_inputs(workspace, rule)? {
                modules.push((rule, paths));
            }
        }
        let tests = if settings
            .sources
            .iter()
            .any(|r| r.scope == SourceScope::Production)
        {
            source::load(workspace, source::Needs::default())
                .files
                .into_iter()
                .filter(|file| file.test_only)
                .map(|file| file.path)
                .collect()
        } else {
            BTreeSet::new()
        };
        Ok(Self {
            settings,
            modules,
            tests,
            pruned: super::pruned_target_dirs(workspace),
            names: Names::new(workspace, &settings.groups)?,
            levels: Rules::load(workspace, &crate::scope::boundary_rules_of(workspace))?,
        })
    }
}

/// Looks up rules without validating the existence of proposed modules.
pub fn guard<'a>(
    workspace: &'a Workspace,
    settings: &'a Settings,
    paths: &[String],
) -> Result<GuardReport<'a>, CliError> {
    let mut context = Context::new(workspace, settings)?;
    let root = workspace.root.as_std_path();
    let paths = paths
        .iter()
        .map(|value| crate::trace::relative(root, value))
        .collect::<Result<Vec<_>, _>>()?;
    let existing = paths
        .iter()
        .map(String::as_str)
        .filter(|path| is_rust_file(path) && root.join(path).is_file())
        .collect();
    let declared = declared(workspace, &existing);
    let mut files = Vec::new();
    for path in paths {
        let owners = declared
            .get(&path)
            .cloned()
            .unwrap_or_else(|| inferred(workspace, &path, &mut context.tests));
        let rules = context.rules(&path, &owners)?;
        let modules: BTreeSet<_> = owners.values().flatten().map(|m| m.join("::")).collect();
        files.push(GuardFile {
            exists: root.join(&path).is_file(),
            path,
            rules,
            package: owners.keys().next().filter(|_| owners.len() == 1).cloned(),
            modules: modules.into_iter().collect(),
        });
    }
    Ok(GuardReport {
        kind: "guard",
        version: crate::report::TOOL_VERSION,
        language: "rust",
        files,
    })
}
