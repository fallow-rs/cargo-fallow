//! Cleared-complexity analysis for `audit`.
//!
//! When a function that exceeded the cognitive complexity limit in the base
//! commit drops below the limit in the working tree, this module measures
//! `expanded_cognitive`: the function's own cognitive complexity plus the
//! cognitive complexity of single-use private helper functions in the same
//! lexical scope, transitively up to a bounded depth.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ra_ap_syntax::ast::{self, HasName, HasVisibility};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};
use serde::Serialize;

use super::cache::BaseComplexity;
use crate::check::report::CheckReport;
use crate::parse::{Edition, with_parsed};
use crate::structure::complexity::{self, Function};
use crate::structure::source::LineIndex;

/// Maximum transitive helper inlining depth.
const MAX_INLINE_DEPTH: usize = 4;

/// A complexity finding cleared between the base commit and the working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ClearedComplexity {
    /// Workspace-relative file path in the working tree.
    pub path: String,
    /// Function or method name.
    pub name: String,
    /// One-based line of the function name in the working tree.
    pub line: u32,
    /// Cognitive complexity in the base commit.
    pub base_cognitive: u32,
    /// Cognitive complexity of the function alone in the working tree.
    pub head_cognitive: u32,
    /// Cognitive complexity including transitive single-use private helpers.
    pub expanded_cognitive: u32,
    /// Names of single-use private helpers counted in `expanded_cognitive`.
    pub inlined_helpers: Vec<String>,
    /// True when `expanded_cognitive` still exceeds the configured cognitive limit.
    pub exceeds_limit: bool,
}

/// Extracts cognitive complexity findings from a `CheckReport`'s `complexity`
/// section. Cyclomatic-only and CRAP-only findings are excluded.
pub(super) fn extract_complexity(report: &CheckReport) -> Vec<BaseComplexity> {
    let Some(findings) = report
        .sections
        .get("complexity")
        .and_then(|section| section.get("findings"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    findings
        .iter()
        .filter_map(|item| {
            let exceeded = item.get("exceeded")?.as_str()?;
            if !matches!(exceeded, "cognitive" | "both" | "cognitive_crap" | "all") {
                return None;
            }
            let path = item.get("path")?.as_str()?.to_owned();
            let name = item.get("name")?.as_str()?.to_owned();
            let line = u32::try_from(item.get("line")?.as_u64()?).ok()?;
            let cognitive = u32::try_from(item.get("cognitive")?.as_u64()?).ok()?;
            Some(BaseComplexity {
                path,
                name,
                line,
                cognitive,
            })
        })
        .collect()
}

/// Analyzes base cognitive complexity findings that cleared in the working tree.
pub(super) fn analyze(
    base_complexity: &[BaseComplexity],
    head_complexity: &[BaseComplexity],
    head_root: &Path,
    renames: &BTreeMap<String, String>,
    changed_files: &BTreeSet<String>,
    max_cognitive: u32,
) -> Vec<ClearedComplexity> {
    if base_complexity.is_empty() {
        return Vec::new();
    }
    let reverse_renames: BTreeMap<&str, &str> = renames
        .iter()
        .map(|(head_path, base_path)| (base_path.as_str(), head_path.as_str()))
        .collect();
    let active_head: BTreeSet<(&str, &str)> = head_complexity
        .iter()
        .map(|entry| (entry.path.as_str(), entry.name.as_str()))
        .collect();

    let mut base_name_counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for entry in base_complexity {
        let head_path = reverse_renames
            .get(entry.path.as_str())
            .copied()
            .unwrap_or(entry.path.as_str());
        *base_name_counts
            .entry((head_path, entry.name.as_str()))
            .or_default() += 1;
    }

    let mut by_file: BTreeMap<&str, Vec<&BaseComplexity>> = BTreeMap::new();
    for entry in base_complexity {
        if entry.cognitive <= max_cognitive {
            continue;
        }
        let head_path = reverse_renames
            .get(entry.path.as_str())
            .copied()
            .unwrap_or(entry.path.as_str());
        if !changed_files.contains(head_path) {
            continue;
        }
        if active_head.contains(&(head_path, entry.name.as_str())) {
            continue;
        }
        if base_name_counts
            .get(&(head_path, entry.name.as_str()))
            .copied()
            != Some(1)
        {
            continue;
        }
        by_file.entry(head_path).or_default().push(entry);
    }

    let mut cleared = Vec::new();
    for (head_path, entries) in by_file {
        let Ok(text) = fs::read_to_string(head_root.join(head_path)) else {
            continue;
        };
        cleared.extend(analyze_file(head_path, &text, &entries, max_cognitive));
    }
    cleared.sort_by(|a, b| (&a.path, a.line, &a.name).cmp(&(&b.path, b.line, &b.name)));
    cleared
}

fn analyze_file(
    path: &str,
    text: &str,
    base_entries: &[&BaseComplexity],
    max_cognitive: u32,
) -> Vec<ClearedComplexity> {
    let Ok(file_info) = with_parsed(text, Edition::CURRENT, |parsed, source| {
        let root = parsed.syntax();
        let index = LineIndex::new(source);
        let functions = complexity::functions(root, &index);
        collect_file_functions(root, &index, &functions)
    }) else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for base in base_entries {
        if base.cognitive <= max_cognitive {
            continue;
        }
        let Some(target_idx) = file_info.find_unique_by_name(&base.name) else {
            continue;
        };
        let target = &file_info.functions[target_idx];
        // Require an actual cognitive complexity reduction below the threshold
        // so unchanged suppressed functions are never reported as cleared.
        if target.cognitive >= base.cognitive || target.cognitive > max_cognitive {
            continue;
        }
        let (expanded, inlined_helpers) = file_info.expand(target_idx);
        results.push(ClearedComplexity {
            path: path.to_owned(),
            name: target.name.clone(),
            line: target.line,
            base_cognitive: base.cognitive,
            head_cognitive: target.cognitive,
            expanded_cognitive: expanded,
            inlined_helpers,
            exceeds_limit: expanded > max_cognitive,
        });
    }
    results
}

/// Canonical lexical key for a function: `(inline_module_path, name)`.
/// Free functions in different inline modules get distinct keys.
type ScopedKey = (Vec<String>, String);

struct FnNode {
    /// Display name matching `structure::complexity::Function::name`.
    name: String,
    /// Unqualified function name (without `Type::` prefix).
    short_name: String,
    /// Enclosing inline module path.
    mod_scope: Vec<String>,
    /// One-based line of the function name.
    line: u32,
    /// Cognitive complexity of the function alone.
    cognitive: u32,
    /// True when the function is private (no visibility qualifier) and not a test.
    is_private_helper: bool,
    /// Same-module scoped keys referenced by this function's body.
    callees: Vec<ScopedKey>,
}

struct FileFunctions {
    functions: Vec<FnNode>,
    /// Indices of private helpers by `(mod_scope, name)`. Only unique names in a
    /// scope are eligible.
    unique_helpers: BTreeMap<ScopedKey, usize>,
    /// Total references to each `(mod_scope, name)` across all functions in the file.
    total_uses: BTreeMap<ScopedKey, usize>,
    /// Identifier names appearing inside any macro token tree in the file.
    macro_idents: BTreeSet<String>,
}

impl FileFunctions {
    /// Finds the unique function in the file with display `name`. Returns `None`
    /// when missing or ambiguous (multiple functions share `name` across modules).
    fn find_unique_by_name(&self, name: &str) -> Option<usize> {
        let mut matches = self
            .functions
            .iter()
            .enumerate()
            .filter(|(_, func)| func.name == name)
            .map(|(idx, _)| idx);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    /// Computes `(expanded_cognitive, inlined_helper_names)` by transitively
    /// adding single-use private helpers in the same lexical scope up to
    /// [`MAX_INLINE_DEPTH`].
    fn expand(&self, start: usize) -> (u32, Vec<String>) {
        let mut total = self.functions[start].cognitive;
        let mut visited = BTreeSet::from([start]);
        let mut inlined = Vec::new();
        self.walk_helpers(start, 0, &mut visited, &mut total, &mut inlined);
        (total, inlined)
    }

    fn walk_helpers(
        &self,
        current: usize,
        depth: usize,
        visited: &mut BTreeSet<usize>,
        total: &mut u32,
        inlined: &mut Vec<String>,
    ) {
        if depth >= MAX_INLINE_DEPTH {
            return;
        }
        for callee in &self.functions[current].callees {
            let Some(&helper_idx) = self.unique_helpers.get(callee) else {
                continue;
            };
            let helper = &self.functions[helper_idx];
            if self.macro_idents.contains(&helper.short_name) {
                continue;
            }
            if self.total_uses.get(callee).copied().unwrap_or(0) != 1 {
                continue;
            }
            if !visited.insert(helper_idx) {
                continue;
            }
            *total = total.saturating_add(helper.cognitive);
            inlined.push(helper.name.clone());
            self.walk_helpers(helper_idx, depth + 1, visited, total, inlined);
        }
    }
}

fn collect_file_functions(
    root: &SyntaxNode,
    index: &LineIndex<'_>,
    metrics: &[Function],
) -> FileFunctions {
    let metric_map: BTreeMap<(&str, u32), &Function> = metrics
        .iter()
        .map(|func| ((func.name.as_str(), func.line), func))
        .collect();
    let mut collector = AstCollector {
        index,
        metric_map,
        mod_scope: Vec::new(),
        owners: Vec::new(),
        functions: Vec::new(),
        macro_idents: BTreeSet::new(),
    };
    collector.walk(root);

    let mut helper_counts: BTreeMap<ScopedKey, usize> = BTreeMap::new();
    let mut total_uses: BTreeMap<ScopedKey, usize> = BTreeMap::new();
    for func in &collector.functions {
        let key = (func.mod_scope.clone(), func.name.clone());
        if func.is_private_helper {
            *helper_counts.entry(key).or_default() += 1;
        }
        for callee in &func.callees {
            *total_uses.entry(callee.clone()).or_default() += 1;
        }
    }
    let unique_helpers = collector
        .functions
        .iter()
        .enumerate()
        .filter_map(|(idx, func)| {
            let key = (func.mod_scope.clone(), func.name.clone());
            (func.is_private_helper && helper_counts.get(&key).copied() == Some(1))
                .then_some((key, idx))
        })
        .collect();

    FileFunctions {
        functions: collector.functions,
        unique_helpers,
        total_uses,
        macro_idents: collector.macro_idents,
    }
}

struct AstCollector<'a, 'b> {
    index: &'a LineIndex<'b>,
    metric_map: BTreeMap<(&'a str, u32), &'a Function>,
    mod_scope: Vec<String>,
    owners: Vec<String>,
    functions: Vec<FnNode>,
    macro_idents: BTreeSet<String>,
}

impl AstCollector<'_, '_> {
    fn walk(&mut self, node: &SyntaxNode) {
        match node.kind() {
            SyntaxKind::FN => self.visit_fn(node),
            SyntaxKind::MODULE => {
                let mod_name = ast::Module::cast(node.clone())
                    .and_then(|item| item.name())
                    .map(|name| crate::attrs::plain_name(&name));
                if let Some(name) = mod_name {
                    self.mod_scope.push(name);
                    for child in node.children() {
                        self.walk(&child);
                    }
                    self.mod_scope.pop();
                } else {
                    for child in node.children() {
                        self.walk(&child);
                    }
                }
            }
            SyntaxKind::IMPL | SyntaxKind::TRAIT => {
                self.owners.push(owner_name(node));
                for child in node.children() {
                    self.walk(&child);
                }
                self.owners.pop();
            }
            SyntaxKind::MACRO_CALL => {
                collect_macro_idents(node, &mut self.macro_idents);
            }
            _ => {
                for child in node.children() {
                    self.walk(&child);
                }
            }
        }
    }

    fn visit_fn(&mut self, node: &SyntaxNode) {
        let Some(item) = ast::Fn::cast(node.clone()) else {
            return;
        };
        let Some(body) = item.body() else {
            return;
        };
        let short_name = item
            .name()
            .map_or_else(String::new, |name| crate::attrs::plain_name(&name));
        let owner = self.owners.last().filter(|text| !text.is_empty()).cloned();
        let name = match &owner {
            Some(owner) => format!("{owner}::{short_name}"),
            None => short_name.clone(),
        };
        let start = item.name().map_or_else(
            || node.text_range().start(),
            |name| name.syntax().text_range().start(),
        );
        let (line, _) = self.index.position(start);
        let metric = self.metric_map.get(&(name.as_str(), line)).copied();
        let cognitive = metric.map_or(0, |func| func.cognitive);
        let is_test = metric.is_some_and(|func| func.test);
        let is_private_helper = item.visibility().is_none() && !is_test;

        let mut locals = BTreeSet::new();
        collect_local_bindings(&item, &mut locals);

        let mut callees = Vec::new();
        let mut ctx = CalleeCtx {
            mod_scope: &self.mod_scope,
            owner: owner.as_deref(),
            locals: &locals,
            callees: &mut callees,
            macro_idents: &mut self.macro_idents,
        };
        collect_callees(body.syntax(), &mut ctx);

        self.functions.push(FnNode {
            name,
            short_name,
            mod_scope: self.mod_scope.clone(),
            line,
            cognitive,
            is_private_helper,
            callees,
        });

        // Walk nested items inside the body without inheriting the outer `impl` owner.
        let saved = std::mem::take(&mut self.owners);
        self.walk(body.syntax());
        self.owners = saved;
    }
}

struct CalleeCtx<'a> {
    mod_scope: &'a [String],
    owner: Option<&'a str>,
    locals: &'a BTreeSet<String>,
    callees: &'a mut Vec<ScopedKey>,
    macro_idents: &'a mut BTreeSet<String>,
}

/// Collects parameter and pattern binding names declared inside `item` so local
/// variables are never mistaken for private helper functions.
fn collect_local_bindings(item: &ast::Fn, locals: &mut BTreeSet<String>) {
    if let Some(params) = item.param_list() {
        collect_ident_pats(params.syntax(), locals);
    }
    if let Some(body) = item.body() {
        collect_ident_pats(body.syntax(), locals);
    }
}

fn collect_ident_pats(node: &SyntaxNode, locals: &mut BTreeSet<String>) {
    if matches!(
        node.kind(),
        SyntaxKind::FN | SyntaxKind::IMPL | SyntaxKind::TRAIT | SyntaxKind::MODULE
    ) {
        return;
    }
    if node.kind() == SyntaxKind::IDENT_PAT
        && let Some(pat) = ast::IdentPat::cast(node.clone())
        && let Some(name) = pat.name()
    {
        locals.insert(crate::attrs::plain_name(&name));
    }
    for child in node.children() {
        collect_ident_pats(&child, locals);
    }
}

/// Collects every function call or function-value reference in `node` within
/// the current lexical scope, skipping nested item definitions and recording
/// identifiers inside macro token trees.
fn collect_callees(node: &SyntaxNode, ctx: &mut CalleeCtx<'_>) {
    match node.kind() {
        SyntaxKind::FN | SyntaxKind::IMPL | SyntaxKind::TRAIT | SyntaxKind::MODULE => return,
        SyntaxKind::MACRO_CALL => {
            collect_macro_idents(node, ctx.macro_idents);
            return;
        }
        SyntaxKind::METHOD_CALL_EXPR => {
            if let Some(call) = ast::MethodCallExpr::cast(node.clone())
                && let Some(owner) = ctx.owner
                && call
                    .receiver()
                    .is_some_and(|recv| recv.syntax().text() == "self")
                && let Some(name) = call.name_ref()
            {
                let method = name.text().to_string();
                let method = method.strip_prefix("r#").unwrap_or(&method);
                ctx.callees
                    .push((ctx.mod_scope.to_vec(), format!("{owner}::{method}")));
            }
        }
        SyntaxKind::PATH_EXPR => {
            if let Some(expr) = ast::PathExpr::cast(node.clone())
                && let Some(path) = expr.path()
                && let Some(target) = path_target(&path, ctx.owner, ctx.locals)
            {
                ctx.callees.push((ctx.mod_scope.to_vec(), target));
            }
            return;
        }
        _ => {}
    }
    for child in node.children() {
        collect_callees(&child, ctx);
    }
}

/// Records all identifier tokens inside a macro call's token tree so helpers
/// invoked inside macros (for example `println!("{}", helper())`) are never
/// misclassified as single-use.
fn collect_macro_idents(node: &SyntaxNode, idents: &mut BTreeSet<String>) {
    for element in node.descendants_with_tokens() {
        if let Some(token) = element.as_token()
            && token.kind() == SyntaxKind::IDENT
        {
            let text = token.text();
            let plain = text.strip_prefix("r#").unwrap_or(text);
            idents.insert(plain.to_owned());
        }
    }
}

/// Resolves a simple path expression (`helper`, `Self::helper`, `Type::helper`)
/// to its canonical function name in the same module, ignoring local variable
/// bindings.
fn path_target(path: &ast::Path, owner: Option<&str>, locals: &BTreeSet<String>) -> Option<String> {
    let segment = path.segment()?;
    let name_ref = segment.name_ref()?;
    let name = name_ref.text().to_string();
    let name = name.strip_prefix("r#").unwrap_or(&name);
    let Some(qualifier) = path.qualifier() else {
        return (!locals.contains(name)).then(|| name.to_owned());
    };
    if qualifier.qualifier().is_some() {
        return None;
    }
    let qual_text = qualifier.syntax().text().to_string();
    let qual = if qual_text == "Self" {
        owner?
    } else {
        qual_text.as_str()
    };
    Some(format!("{qual}::{name}"))
}

fn owner_name(node: &SyntaxNode) -> String {
    let text = if let Some(block) = ast::Impl::cast(node.clone()) {
        block.self_ty().map(|ty| ty.syntax().text().to_string())
    } else {
        ast::Trait::cast(node.clone())
            .and_then(|item| item.name())
            .map(|name| name.text().to_string())
    };
    text.map_or_default(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_use_private_helpers_add_to_expanded_cognitive_and_multi_use_helpers_do_not() {
        let source = r"
pub fn handle(a: bool, b: bool, c: bool, d: bool) -> u32 {
    let x = step_one(a, b);
    let y = shared_helper(c);
    x + y + shared_helper(d)
}

fn step_one(a: bool, b: bool) -> u32 {
    if a {
        if b {
            step_two(a, b)
        } else {
            1
        }
    } else {
        0
    }
}

fn step_two(a: bool, b: bool) -> u32 {
    if a && b {
        10
    } else {
        20
    }
}

fn shared_helper(flag: bool) -> u32 {
    if flag { 1 } else { 0 }
}
";
        let base = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 2,
            cognitive: 18,
        };
        let entries = analyze_file("src/lib.rs", source, &[&base], 5);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.name, "handle");
        assert_eq!(entry.head_cognitive, 0);
        assert_eq!(entry.inlined_helpers, vec!["step_one", "step_two"]);
        assert!(entry.expanded_cognitive > 5, "{entry:?}");
        assert!(entry.exceeds_limit);
    }

    #[test]
    fn genuine_simplification_does_not_exceed_limit() {
        let source = r"
pub fn handle(a: bool) -> u32 {
    if a { 1 } else { 0 }
}
";
        let base = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 2,
            cognitive: 18,
        };
        let entries = analyze_file("src/lib.rs", source, &[&base], 15);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].expanded_cognitive, entries[0].head_cognitive);
        assert!(entries[0].inlined_helpers.is_empty());
        assert!(!entries[0].exceeds_limit);
    }

    #[test]
    fn cyclomatic_only_and_unchanged_suppressed_functions_are_skipped() {
        let source = r"
pub fn handle(a: bool, b: bool, c: bool) -> u32 {
    if a {
        if b {
            if c { 1 } else { 2 }
        } else {
            3
        }
    } else {
        4
    }
}
";
        // Base cognitive below max_cognitive (cyclomatic-only case).
        let cyclomatic_only = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 2,
            cognitive: 2,
        };
        assert!(analyze_file("src/lib.rs", source, &[&cyclomatic_only], 3).is_empty());

        // Unchanged cognitive score (suppressed function case: 9 -> 9).
        let unchanged = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 2,
            cognitive: 9,
        };
        assert!(analyze_file("src/lib.rs", source, &[&unchanged], 5).is_empty());
    }

    #[test]
    fn duplicate_names_across_inline_modules_are_skipped_as_ambiguous() {
        let source = r"
mod first {
    pub fn handle(a: bool) -> u32 {
        if a { 1 } else { 0 }
    }
}
mod second {
    pub fn handle(a: bool) -> u32 {
        if a { 2 } else { 0 }
    }
}
";
        let base = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 3,
            cognitive: 12,
        };
        assert!(analyze_file("src/lib.rs", source, &[&base], 5).is_empty());
    }

    #[test]
    fn local_variable_and_other_module_helper_and_macro_calls_are_excluded() {
        let source = r#"
pub fn handle(flag: bool) -> u32 {
    let helper = if flag { 1 } else { 0 };
    let a = macro_helper(flag);
    println!("{}", macro_helper(!flag));
    helper + a
}

fn macro_helper(flag: bool) -> u32 {
    if flag {
        if !flag { 1 } else { 2 }
    } else {
        3
    }
}

mod other {
    fn helper(a: bool, b: bool) -> u32 {
        if a {
            if b { 1 } else { 2 }
        } else {
            3
        }
    }
}
"#;
        let base = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "handle".to_owned(),
            line: 2,
            cognitive: 18,
        };
        let entries = analyze_file("src/lib.rs", source, &[&base], 5);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].inlined_helpers.is_empty(), "{:?}", entries[0]);
        assert!(!entries[0].exceeds_limit);
    }

    #[test]
    fn cyclic_private_helpers_terminate_cleanly() {
        let source = r"
pub fn entry(x: bool) -> u32 {
    ping(x)
}

fn ping(x: bool) -> u32 {
    if x { pong(false) } else { 0 }
}

fn pong(x: bool) -> u32 {
    if x { ping(false) } else { 1 }
}
";
        let base = BaseComplexity {
            path: "src/lib.rs".to_owned(),
            name: "entry".to_owned(),
            line: 2,
            cognitive: 18,
        };
        let entries = analyze_file("src/lib.rs", source, &[&base], 15);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].exceeds_limit);
    }
}
