//! The imports of one file: the crate path behind each name.

use ra_ap_syntax::ast::{self, HasLoopBody, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::attrs::plain_name;
use crate::graph::extract::{Binding, path_segments};
use crate::graph::use_tree::flatten_use;
use crate::structure::cfg::{Builds, builds_of, is_removed};

/// The names of one module or of one block.
struct NameScope {
    range: TextRange,
    /// The index of the scope around this one.
    parent: Option<usize>,
    /// True for the file and for an inline module. A block sees the names
    /// around it, and a module does not.
    is_module: bool,
    /// True when only a test build has the scope.
    test_only: bool,
    /// True when the module has `use super::*`.
    has_super_glob: bool,
    /// The name of an inline module.
    name: String,
    /// The paths with `*` in an import.
    globs: Vec<Vec<String>>,
    imports: FxHashMap<String, Vec<String>>,
    locals: FxHashSet<String>,
}

/// The imports and the local items of one file, for each module and block.
pub struct Names {
    /// The scopes, sorted by their start, the outer ones first.
    scopes: Vec<NameScope>,
    /// The places where a variable or a parameter hides an import of its name.
    variables: FxHashMap<String, Vec<TextRange>>,
    /// The places where a generic type parameter hides an import of its name.
    type_params: FxHashMap<String, Vec<TextRange>>,
}

impl Names {
    /// Reads the imports and the item names of `file`. An import or an item
    /// for test builds only does not name anything in the code around it.
    pub fn of(file: &ast::SourceFile) -> Self {
        let mut scopes = vec![scope_of(file.syntax())];
        let mut known = FxHashMap::from_iter([(file.syntax().clone(), 0)]);
        for item in file.syntax().descendants().filter_map(ast::Item::cast) {
            if is_removed(item.syntax()) {
                continue;
            }
            let Some(owner) = item.syntax().ancestors().skip(1).find(|node| {
                ast::SourceFile::can_cast(node.kind())
                    || ast::Module::can_cast(node.kind())
                    || ast::BlockExpr::can_cast(node.kind())
            }) else {
                continue;
            };
            let index = *known.entry(owner).or_insert_with_key(|owner| {
                scopes.push(scope_of(owner));
                scopes.len() - 1
            });
            let Some(scope) = scopes.get_mut(index) else {
                continue;
            };
            if let ast::Item::Use(item) = &item {
                scope.add_import(item);
            } else {
                scope.locals.extend(item_name(&item));
            }
        }
        scopes.sort_by_key(|scope| (scope.range.start(), std::cmp::Reverse(scope.range.end())));
        for index in 1..scopes.len() {
            let range = scopes[index].range;
            let mut outer = Some(index - 1);
            while let Some(at) = outer
                && !scopes[at].range.contains_range(range)
            {
                outer = scopes[at].parent;
            }
            scopes[index].parent = outer;
        }
        let variables = variables(file, &scopes);
        let type_params = type_params(file);
        Self {
            scopes,
            variables,
            type_params,
        }
    }

    /// The path with its import in place. A path to a local item or a variable
    /// starts with `crate`, so it never matches the name of a dependency.
    pub fn resolve(&self, path: &ast::Path) -> Vec<String> {
        let (segments, global) = path_segments(path);
        if global {
            return segments;
        }
        let at = path.syntax().text_range().start();
        let is_value = path
            .syntax()
            .parent()
            .is_some_and(|parent| ast::PathExpr::can_cast(parent.kind()));
        let is_hidden = |by: &FxHashMap<String, Vec<TextRange>>| {
            segments
                .first()
                .and_then(|name| by.get(name))
                .is_some_and(|ranges| ranges.iter().any(|range| range.contains(at)))
        };
        if (segments.len() == 1 && is_value && is_hidden(&self.variables))
            || is_hidden(&self.type_params)
        {
            return local(&segments);
        }
        self.expand(segments, self.scope_at(at))
    }

    /// True when `path` names the macro of the standard library or of the crate
    /// with the name of the macro, as far as the imports of the file show.
    pub fn is_known_macro(&self, path: &ast::Path, name: &str) -> bool {
        let (segments, _) = path_segments(path);
        let known = |first: &str| matches!(first, "std" | "core") || first == name;
        match segments.as_slice() {
            [only] => {
                let mut next = Some(self.scope_at(path.syntax().text_range().start()));
                while let Some(scope) = next.and_then(|at| self.scopes.get(at)) {
                    if let Some(import) = scope.imports.get(only) {
                        return import.first().is_some_and(|first| known(first))
                            && import.last().is_some_and(|last| last == name);
                    }
                    next = scope.outer();
                }
                only == name
            }
            [first, .., last] => known(first) && last == name,
            [] => false,
        }
    }

    /// The innermost scope around an offset.
    fn scope_at(&self, at: TextSize) -> usize {
        let after = self
            .scopes
            .partition_point(|scope| scope.range.start() <= at);
        let mut index = after.saturating_sub(1);
        while let Some(scope) = self.scopes.get(index)
            && !scope.range.contains(at)
            && let Some(parent) = scope.parent
        {
            index = parent;
        }
        index
    }

    /// Follows the first segment of `segments`, a path in the scope `start`.
    fn expand(&self, segments: Vec<String>, start: usize) -> Vec<String> {
        let Some((first, rest)) = segments.split_first() else {
            return segments;
        };
        let mut next = Some(start);
        while let Some((index, scope)) = next.and_then(|at| Some((at, self.scopes.get(at)?))) {
            if scope.locals.contains(first) {
                return local(&segments);
            }
            if let Some(import) = scope.imports.get(first) {
                let full: Vec<String> = import.iter().chain(rest).cloned().collect();
                return self.imported(full, index);
            }
            if scope
                .globs
                .iter()
                .any(|glob| self.gives(glob, first, index))
            {
                return local(&segments);
            }
            next = scope.outer();
        }
        segments
    }

    /// True when `use glob::*` in the scope `index` names an inline module of
    /// this file with the item `name`.
    fn gives(&self, glob: &[String], name: &str, index: usize) -> bool {
        let mut module = self.module_around(index);
        for part in glob.iter().filter(|part| *part != "self") {
            if part == "crate" || part == "super" {
                let outer = module.and_then(|at| self.scopes.get(at)?.parent);
                module = if part == "crate" { Some(0) } else { outer };
                continue;
            }
            let inner = |scope: &NameScope| {
                scope.is_module && scope.name == *part && scope.parent == module
            };
            module = self.scopes.iter().position(inner);
            if module.is_none() {
                return false;
            }
        }
        let scope = module.and_then(|at| self.scopes.get(at));
        !glob.is_empty() && scope.is_some_and(|scope| scope.locals.contains(name))
    }

    /// The path of an import in the scope `index`. The first segment names an
    /// item of the parent module after `super`, a local item or a crate.
    fn imported(&self, full: Vec<String>, index: usize) -> Vec<String> {
        let Some(first) = full.first() else {
            return full;
        };
        if first == "super" {
            let parent = self
                .module_around(index)
                .and_then(|module| self.module_around(self.scopes.get(module)?.parent?));
            return match parent {
                Some(parent) => self.expand(full[1..].to_vec(), parent),
                None => full,
            };
        }
        if self.is_local(first, index) {
            return local(&full);
        }
        full
    }

    /// The index of the module that holds the scope `index`, or the scope itself.
    fn module_around(&self, mut index: usize) -> Option<usize> {
        loop {
            let scope = self.scopes.get(index)?;
            if scope.is_module {
                return Some(index);
            }
            index = scope.parent?;
        }
    }

    /// True when a scope from `index` outwards declares the item `name`.
    fn is_local(&self, name: &str, index: usize) -> bool {
        let mut next = self.scopes.get(index);
        while let Some(scope) = next {
            if scope.locals.contains(name) {
                return true;
            }
            next = scope.outer().and_then(|at| self.scopes.get(at));
        }
        false
    }

    /// True when the production code of the file imports from one of `crates`.
    pub fn imports_from(&self, crates: &[&str]) -> bool {
        self.scopes.iter().enumerate().any(|(index, scope)| {
            !scope.test_only
                && scope.imports.values().any(|path| {
                    path.first().is_some_and(|name| {
                        crates.contains(&name.as_str()) && !self.is_local(name, index)
                    })
                })
        })
    }
}

impl NameScope {
    /// The next scope whose names this one can use.
    const fn outer(&self) -> Option<usize> {
        if self.is_module && !self.has_super_glob {
            None
        } else {
            self.parent
        }
    }

    fn add_import(&mut self, item: &ast::Use) {
        let mut flat = Vec::new();
        if let Some(tree) = item.use_tree() {
            flatten_use(&tree, &[], false, &mut flat);
        }
        for (path, _, binding, _) in flat {
            match binding {
                Binding::Name(name) => {
                    self.imports.insert(name, path);
                }
                Binding::Glob if path.len() == 1 && path[0] == "super" => {
                    self.has_super_glob = true;
                }
                Binding::Glob => self.globs.push(path),
                Binding::Underscore => {}
            }
        }
    }
}

fn scope_of(node: &SyntaxNode) -> NameScope {
    NameScope {
        range: node.text_range(),
        parent: None,
        is_module: !ast::BlockExpr::can_cast(node.kind()),
        test_only: builds_of(node) != Builds::Production,
        has_super_glob: false,
        name: ast::Module::cast(node.clone())
            .and_then(|module| module.name())
            .map_or_default(|name| plain_name(&name)),
        globs: Vec::new(),
        imports: FxHashMap::default(),
        locals: FxHashSet::default(),
    }
}

/// The places of the variables and parameters that have the name of an import.
fn variables(file: &ast::SourceFile, scopes: &[NameScope]) -> FxHashMap<String, Vec<TextRange>> {
    let imported: FxHashSet<&String> = scopes
        .iter()
        .flat_map(|scope| scope.imports.keys())
        .collect();
    let mut found: FxHashMap<String, Vec<TextRange>> = FxHashMap::default();
    for ident in file.syntax().descendants().filter_map(ast::IdentPat::cast) {
        let Some(name) = ident.name().map(|name| plain_name(&name)) else {
            continue;
        };
        // A pattern with an upper-case name is a constant or a variant.
        if !name.starts_with(char::is_uppercase)
            && imported.contains(&name)
            && let Some(range) = visible_range(ident.syntax())
        {
            found.entry(name).or_default().push(range);
        }
    }
    found
}

/// The places of the generic type parameters, by name.
fn type_params(file: &ast::SourceFile) -> FxHashMap<String, Vec<TextRange>> {
    let mut found: FxHashMap<String, Vec<TextRange>> = FxHashMap::default();
    for param in file.syntax().descendants().filter_map(ast::TypeParam::cast) {
        // The parameter list is a child of the item with the parameters.
        let owner = param.syntax().ancestors().nth(2);
        if let (Some(name), Some(owner)) = (param.name(), owner) {
            let places = found.entry(plain_name(&name)).or_default();
            places.push(owner.text_range());
        }
    }
    found
}

/// The part of the code that can use the variable of a pattern.
pub fn visible_range(pattern: &SyntaxNode) -> Option<TextRange> {
    let mut around = pattern.ancestors();
    while let Some(node) = around.next() {
        if ast::ParamList::can_cast(node.kind()) || ast::MatchArm::can_cast(node.kind()) {
            // A parameter belongs to the function or the closure of the list.
            let owner = if ast::MatchArm::can_cast(node.kind()) {
                Some(node)
            } else {
                around.next()
            };
            return owner.map(|owner| owner.text_range());
        }
        if ast::LetStmt::can_cast(node.kind()) {
            let block = around.next()?;
            return Some(TextRange::new(
                node.text_range().end(),
                block.text_range().end(),
            ));
        }
        if ast::LetExpr::can_cast(node.kind()) {
            let owner = around.find(|node| {
                ast::IfExpr::can_cast(node.kind())
                    || ast::WhileExpr::can_cast(node.kind())
                    || ast::MatchArm::can_cast(node.kind())
            })?;
            // The `else` of an `if let` does not have the variable.
            let end = ast::IfExpr::cast(owner.clone())
                .and_then(|branch| branch.then_branch())
                .map_or_else(
                    || owner.text_range().end(),
                    |block| block.syntax().text_range().end(),
                );
            let start = node.text_range().end();
            return (start <= end).then(|| TextRange::new(start, end));
        }
        if let Some(found) = ast::ForExpr::cast(node) {
            return Some(found.loop_body()?.syntax().text_range());
        }
    }
    None
}

/// The path of an item of this crate.
fn local(path: &[String]) -> Vec<String> {
    std::iter::once("crate".to_owned())
        .chain(path.iter().cloned())
        .collect()
}

fn item_name(item: &ast::Item) -> Option<String> {
    let name = match item {
        ast::Item::Const(item) => item.name(),
        ast::Item::Enum(item) => item.name(),
        // A method does not bind a name in the file.
        ast::Item::Fn(item)
            if item
                .syntax()
                .parent()
                .is_none_or(|parent| ast::AssocItemList::cast(parent).is_none()) =>
        {
            item.name()
        }
        ast::Item::Module(item) => item.name(),
        ast::Item::Static(item) => item.name(),
        ast::Item::Struct(item) => item.name(),
        ast::Item::Trait(item) => item.name(),
        ast::Item::TypeAlias(item) => item.name(),
        ast::Item::Union(item) => item.name(),
        _ => None,
    }?;
    Some(plain_name(&name))
}
