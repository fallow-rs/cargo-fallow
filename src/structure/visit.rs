//! One pass over the source files of the workspace for a check that needs one
//! value per file.
//!
//! The files parse in parallel through [`SourceSet`], and the walk in
//! [`crate::modules`] then gives the packages and the test state of each file.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, AstToken, NodeOrToken};

use crate::attrs::plain_name;
use crate::macro_modules::folder_files;
use crate::modules::{
    MAX_INLINE_FOLDERS, ModuleDecl, SkippedFile, TargetRoot, Visit, children, walk,
};
use crate::parse::{Edition, ParseOutcome, with_parsed};
use crate::source_set::{Failure, SourceSet, has_generated_marker, is_generated};
use crate::structure::cfg::{Builds, Condition, builds_of, conditions_around, file_conditions};
use crate::structure::source::{Needs, Skipped, SourceFacts, parse_reason, source_facts_of};
use crate::workspace::{Member, Workspace, parse_edition};

/// One source file with the value of the check.
pub struct Visited<T> {
    /// The path relative to the workspace root, with `/` separators.
    pub path: String,
    /// The indexes in `Workspace::members` of the packages that compile the file.
    pub members: Vec<usize>,
    /// True when each target that compiles the file is a test, a bench, an
    /// example or a build script, or when only a test build has the file.
    pub support: bool,
    /// True when the file has a generator header or an `@generated` marker.
    pub generated: bool,
    /// The condition of the module declarations on the way to the file.
    pub around: Condition,
    file: Arc<Result<Loaded<T>, Failure>>,
}

impl<T> Visited<T> {
    /// The value that the check read from the file.
    pub fn value(&self) -> Option<&T> {
        self.file.as_ref().as_ref().ok().map(|file| &file.value)
    }

    /// The texts of the file that tell Cargo about a `cfg`.
    pub fn cargo_cfgs(&self) -> &[String] {
        let file = self.file.as_ref().as_ref();
        file.map_or(&[], |file| &file.cargo_cfgs)
    }
}

struct Loaded<T> {
    facts: SourceFacts,
    /// The module declarations with a condition.
    limited: Vec<Limited>,
    generated: bool,
    /// The texts that tell Cargo about a `cfg`, for example
    /// `cargo::rustc-cfg=feature="full"` in a build script.
    cargo_cfgs: Vec<String>,
    value: T,
}

/// The string literals of a file that tell Cargo about a `cfg`.
fn cargo_cfgs(file: &ast::SourceFile, text: &str) -> Vec<String> {
    let is_wanted = |text: &str| text.contains("rustc-cfg") || text.contains("rustc-check-cfg");
    if !is_wanted(text) {
        return Vec::new();
    }
    file.syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter_map(ast::String::cast)
        .filter_map(|text| text.value().ok().map(|value| value.into_owned()))
        .filter(|value| is_wanted(value))
        .collect()
}

/// The files of the workspace, sorted by path, and the files with no value.
pub struct Sources<T> {
    /// The files that parsed.
    pub files: Vec<Visited<T>>,
    /// The files that the walk reached but could not use.
    pub skipped: Vec<Skipped>,
    set: SourceSet<Loaded<T>>,
}

impl<T> Sources<T> {
    /// The parse outcome of one file.
    pub fn outcome(&self, path: &str, edition: Edition) -> Result<ParseOutcome, Failure> {
        match self.set.get(path, edition).as_ref() {
            Ok(_) => Ok(ParseOutcome::Parsed),
            Err(failure) => Err(failure.clone()),
        }
    }
}

/// Reads one value from one parsed file.
pub type Extract<T> = fn(&ast::SourceFile, &str, Edition) -> T;

/// A module declaration with a condition.
struct Limited {
    decl: ModuleDecl,
    /// The builds that have the declaration.
    builds: Builds,
    /// The conditions on the declaration and around it.
    condition: Condition,
}

/// The condition of each declaration that [`ModuleDecl::for_module`] gives, in
/// its order: each folder of the inline modules with each file.
fn path_conditions(module: &ast::Module) -> Vec<Condition> {
    let mut chain: Vec<ast::Module> = module
        .syntax()
        .ancestors()
        .filter_map(ast::Module::cast)
        .collect();
    chain.reverse();
    chain.iter().fold(vec![always()], |outer, module| {
        let files = file_conditions(module);
        outer
            .iter()
            .take(MAX_INLINE_FOLDERS)
            .flat_map(|folder| files.iter().map(|file| folder.clone().and(file.clone())))
            .collect()
    })
}

/// The module declarations of a file with a condition, for example
/// `#[cfg(any())] mod old;`. Two declarations can give one name to two files,
/// so the file is a part of each entry.
fn limited_modules(file: &ast::SourceFile) -> Vec<Limited> {
    let mut found: Vec<Limited> = Vec::new();
    for module in file.syntax().descendants().filter_map(ast::Module::cast) {
        let Some(name) = module.name().filter(|_| module.item_list().is_none()) else {
            continue;
        };
        let builds = builds_of(module.syntax());
        let condition = Condition::All(conditions_around(module.syntax(), None));
        let mut inline_path: Vec<String> = module
            .syntax()
            .ancestors()
            .skip(1)
            .filter_map(ast::Module::cast)
            .filter_map(|outer| Some(plain_name(&outer.name()?)))
            .collect();
        inline_path.reverse();
        let plain = ModuleDecl {
            name: plain_name(&name),
            inline_path,
            inline_folder: None,
            path_attr: None,
            under_cfg: false,
            cfg_off: false,
            test_only: false,
        };
        let choices = path_conditions(&module);
        for (decl, choice) in plain.for_module(&module).into_iter().zip(choices) {
            let condition = condition.clone().and(choice);
            match found.iter_mut().find(|row| is_same(&row.decl, &decl)) {
                Some(row) => {
                    row.builds = builds.max(row.builds);
                    row.condition = row.condition.clone().or(condition);
                }
                None => found.push(Limited {
                    decl,
                    builds,
                    condition,
                }),
            }
        }
    }
    found.retain(|row| row.condition != always());
    found
}

/// The module declarations that load each file of one member.
struct Declarations {
    /// The condition of a build of each target root.
    roots: BTreeMap<String, Condition>,
    /// For each file, the files that declare it, with the condition of the
    /// declaration.
    parents: BTreeMap<String, Vec<(String, Condition)>>,
}

impl Declarations {
    /// The target roots of a member. Cargo builds a target only with the
    /// features in its `required-features`.
    fn of(member: &Member) -> Self {
        let mut roots: BTreeMap<String, Condition> = BTreeMap::new();
        for target in &member.targets {
            let names = target.required_features.iter();
            let needs = names
                .filter(|name| !name.contains('/'))
                .map(|name| Condition::Atom(format!("feature=\"{name}\"")))
                .fold(always(), Condition::and);
            let old = roots.remove(&target.src_path);
            let all = old.map_or_else(|| needs.clone(), |old| old.or(needs.clone()));
            roots.insert(target.src_path.clone(), all);
        }
        Self {
            roots,
            parents: BTreeMap::new(),
        }
    }

    /// Records the declarations of one file.
    fn add<T>(&mut self, root: &Path, visit: &Visit, file: &Loaded<T>, decls: &[ModuleDecl]) {
        for decl in decls {
            let own = file.limited.iter().find(|row| is_same(&row.decl, decl));
            let own = own.map_or_else(always, |row| row.condition.clone());
            for child in children(root, visit, std::slice::from_ref(decl)).flatten() {
                let place = (visit.path.clone(), own.clone());
                self.parents.entry(child.path).or_default().push(place);
            }
        }
    }

    /// The condition of the builds that have a file. `below` has the files on
    /// the way to it. A file in a cycle has no known condition.
    fn condition<'a>(&'a self, path: &'a str, below: &mut Vec<&'a str>) -> Condition {
        if below.contains(&path) {
            return always();
        }
        let root = self.roots.get(path).cloned();
        let mut found = root.unwrap_or(Condition::Constant(false));
        if found == always() {
            return found;
        }
        below.push(path);
        for (parent, own) in self.parents.get(path).into_iter().flatten() {
            found = found.or(self.condition(parent, below).and(own.clone()));
            if found == always() {
                break;
            }
        }
        below.pop();
        found
    }
}

/// The condition that each build meets.
const fn always() -> Condition {
    Condition::All(Vec::new())
}

/// True when two declarations load the same file.
fn is_same(one: &ModuleDecl, other: &ModuleDecl) -> bool {
    one.name == other.name
        && one.inline_path == other.inline_path
        && one.inline_folder == other.inline_folder
        && one.path_attr == other.path_attr
}

/// Reads each file that a target of the workspace compiles.
pub fn files<T: Send + Sync + 'static>(workspace: &Workspace, extract: Extract<T>) -> Sources<T> {
    let root = workspace.root.as_std_path();
    let set: SourceSet<Loaded<T>> = SourceSet::new(
        root,
        Box::new(move |_, edition, text| {
            let generated = is_generated(text) || has_generated_marker(text);
            with_parsed(text, edition, |file, text| Loaded {
                facts: source_facts_of(file, text, edition, Needs::default(), true).0,
                limited: limited_modules(file),
                generated,
                cargo_cfgs: cargo_cfgs(file, text),
                value: extract(file, text, edition),
            })
        }),
    );
    let modules = |visit: &Visit, file: &Loaded<T>, skipped: &mut Vec<SkippedFile>| {
        let mut modules = file.facts.modules.clone();
        modules.retain_mut(|module| {
            let builds = file
                .limited
                .iter()
                .find(|row| is_same(&row.decl, module))
                .map(|row| row.builds);
            module.test_only |= builds == Some(Builds::Tests);
            builds != Some(Builds::None)
        });
        for folder in &file.facts.module_folders {
            modules.extend(folder_files(root, visit, folder, skipped));
        }
        modules
    };
    let roots: Vec<TargetRoot> = workspace.members.iter().flat_map(target_roots).collect();
    set.warm(&roots, |visit, file| modules(visit, file, &mut Vec::new()));
    let mut found: BTreeMap<String, Visited<T>> = BTreeMap::new();
    let mut skipped: Vec<Skipped> = Vec::new();
    for (index, member) in workspace.members.iter().enumerate() {
        let mut declarations = Declarations::of(member);
        let walked = walk(root, &target_roots(member), |visit, unread| {
            let file = set.get(&visit.path, visit.edition);
            let (support, mut decls): (bool, Vec<ModuleDecl>) = match file.as_ref() {
                Ok(data) => (
                    visit.test_only || data.facts.test_item,
                    modules(visit, data, unread),
                ),
                Err(Failure::Read(error)) => return Err(format!("cannot read the file: {error}")),
                Err(Failure::Parse(outcome)) => return Err(parse_reason(*outcome)),
            };
            for decl in &mut decls {
                decl.test_only |= support;
            }
            if let Ok(data) = file.as_ref() {
                declarations.add(root, visit, data, &decls);
            }
            let generated = file.as_ref().as_ref().is_ok_and(|data| data.generated);
            Ok(((visit.path.clone(), support, generated, file), decls))
        });
        skipped.extend(walked.skipped.into_iter().map(|file| Skipped {
            path: file.path,
            reason: file.reason,
        }));
        for (path, support, generated, file) in walked.files {
            let around = declarations.condition(&path, &mut Vec::new());
            let entry = found.entry(path.clone()).or_insert_with(|| Visited {
                path,
                members: Vec::new(),
                support: true,
                generated,
                around: Condition::Constant(false),
                file,
            });
            entry.around =
                std::mem::replace(&mut entry.around, Condition::Constant(false)).or(around);
            entry.members.push(index);
            entry.support &= support;
        }
    }
    skipped.sort();
    skipped.dedup();
    Sources {
        files: found.into_values().collect(),
        skipped,
        set,
    }
}

fn target_roots(member: &Member) -> Vec<TargetRoot> {
    member
        .targets
        .iter()
        .map(|target| TargetRoot {
            path: target.src_path.clone(),
            edition: parse_edition(&target.edition),
            test_only: target
                .kind
                .iter()
                .any(|kind| matches!(kind.as_str(), "test" | "bench" | "example" | "custom-build")),
        })
        .collect()
}
