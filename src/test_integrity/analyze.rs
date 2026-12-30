//! Syntax-tree analysis of test functions and helpers in one source file.
//!
//! Each file is scanned once during the shared parse pass. The facts stay
//! plain data so the syntax tree never leaves the sized parse stack.

use rustc_hash::{FxHashMap, FxHashSet};

use ra_ap_syntax::ast::{self, HasAttrs, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode, WalkEvent};

use crate::attrs::{
    AttrClass, applied_bodies, attributes_of, is_bench_attribute, is_test_attribute,
    start_after_comments,
};
use crate::structure::source::LineIndex;

/// One discarded call or block result inside a test function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardedResult {
    /// The one-based line of the `let _ = ...` or `_ = ...` statement.
    pub line: u32,
    /// The one-based column of the statement.
    pub column: u32,
    /// Short name of the discarded call or expression, for messages and ids.
    pub target: String,
    /// The discarded expression, as [`crate::call::key`] gives it.
    pub text: String,
}

/// Extracted facts for one function or method with a body.
#[derive(Debug, Clone)]
pub struct FnFact {
    /// The function name.
    pub name: String,
    /// Inline module path plus function name (for example `tests::works`).
    pub qual_path: String,
    /// The items around the function, with their `cfg` conditions.
    pub item: String,
    /// One-based line of the function name (matches [`crate::graph::Item::line`]).
    pub line: u32,
    /// One-based column of the function name.
    pub column: u32,
    /// True when the function carries a test attribute (excluding `#[bench]`).
    pub is_test: bool,
    /// True when the function is a non-method function inside a `#[cfg(test)]`
    /// module (or is itself a test function), eligible for same-file propagation.
    same_file_propagatable: bool,
    /// True when the function body has zero statements and no tail expression.
    pub is_empty: bool,
    /// True when the function or a same-file helper performs an assertion.
    pub same_file_assertion: bool,
    /// True when the function or a same-file helper invokes a workspace binary
    /// under test (for example `Command::cargo_bin` or `CARGO_BIN_EXE_`).
    pub same_file_invokes_binary: bool,
    /// Discarded results inside a test function body.
    pub discarded_results: Vec<DiscardedResult>,
    /// Unqualified callee and method names invoked by this function.
    callees: Vec<String>,
}

/// Extracted test-integrity facts for one parsed source file.
#[derive(Debug, Clone, Default)]
pub struct FileTests {
    /// All functions and methods with bodies in the file.
    pub functions: Vec<FnFact>,
    /// Line numbers of `const` or `static` items initialized with
    /// `CARGO_BIN_EXE_` (matching [`crate::graph::Item::line`]).
    pub binary_const_lines: Vec<u32>,
}

/// Extracts test and helper facts from one parsed syntax tree.
pub fn extract(file: &ast::SourceFile, normalized: &str) -> FileTests {
    let lines = LineIndex::new(normalized);
    let mut state = ExtractState::default();

    for event in file.syntax().preorder() {
        match event {
            WalkEvent::Enter(node) => state.enter(node, &lines),
            WalkEvent::Leave(node) => state.leave(node),
        }
    }

    propagate_same_file(&mut state.functions);
    FileTests {
        functions: state.functions,
        binary_const_lines: state.binary_const_lines,
    }
}

#[derive(Default)]
struct ExtractState {
    inline_mods: Vec<String>,
    test_mod_stack: Vec<bool>,
    test_mod_depth: usize,
    impl_depth: usize,
    fn_depth: usize,
    functions: Vec<FnFact>,
    binary_const_lines: Vec<u32>,
}

impl ExtractState {
    fn enter(&mut self, node: SyntaxNode, lines: &LineIndex<'_>) {
        match node.kind() {
            SyntaxKind::MODULE => self.enter_module(&node),
            SyntaxKind::IMPL => self.impl_depth += 1,
            SyntaxKind::FN => self.enter_fn(node, lines),
            SyntaxKind::CONST if self.fn_depth == 0 => self.record_binary_const(node, lines),
            SyntaxKind::STATIC if self.fn_depth == 0 => self.record_binary_static(node, lines),
            _ => {}
        }
    }

    fn leave(&mut self, node: SyntaxNode) {
        match node.kind() {
            SyntaxKind::MODULE => self.leave_module(node),
            SyntaxKind::IMPL => self.impl_depth = self.impl_depth.saturating_sub(1),
            SyntaxKind::FN => self.fn_depth = self.fn_depth.saturating_sub(1),
            _ => {}
        }
    }

    fn enter_module(&mut self, node: &SyntaxNode) {
        if let Some(module) = ast::Module::cast(node.clone())
            && module.item_list().is_some()
            && let Some(name) = module.name()
        {
            let is_test_mod = attributes_of(node) == AttrClass::Test;
            self.inline_mods.push(name.text().to_string());
            self.test_mod_stack.push(is_test_mod);
            if is_test_mod {
                self.test_mod_depth += 1;
            }
        }
    }

    fn leave_module(&mut self, node: SyntaxNode) {
        if ast::Module::cast(node)
            .is_some_and(|module| module.item_list().is_some() && module.name().is_some())
        {
            self.inline_mods.pop();
            if self.test_mod_stack.pop() == Some(true) {
                self.test_mod_depth = self.test_mod_depth.saturating_sub(1);
            }
        }
    }

    fn enter_fn(&mut self, node: SyntaxNode, lines: &LineIndex<'_>) {
        let top_level = self.fn_depth == 0;
        self.fn_depth += 1;
        let in_test_mod = self.test_mod_depth > 0;
        let in_impl = self.impl_depth > 0;
        if top_level
            && let Some(func) = ast::Fn::cast(node)
            && let Some(fact) = analyze_fn(&func, &self.inline_mods, in_test_mod, in_impl, lines)
        {
            self.functions.push(fact);
        }
    }

    fn record_binary_const(&mut self, node: SyntaxNode, lines: &LineIndex<'_>) {
        if let Some(item) = ast::Const::cast(node)
            && let Some(name) = item.name()
            && item.syntax().text().to_string().contains("CARGO_BIN_EXE_")
        {
            let (line, _) = lines.position(name.syntax().text_range().start());
            self.binary_const_lines.push(line);
        }
    }

    fn record_binary_static(&mut self, node: SyntaxNode, lines: &LineIndex<'_>) {
        if let Some(item) = ast::Static::cast(node)
            && let Some(name) = item.name()
            && item.syntax().text().to_string().contains("CARGO_BIN_EXE_")
        {
            let (line, _) = lines.position(name.syntax().text_range().start());
            self.binary_const_lines.push(line);
        }
    }
}

/// Analyzes one function item with a body.
fn analyze_fn(
    func: &ast::Fn,
    inline_mods: &[String],
    in_test_mod: bool,
    in_impl: bool,
    lines: &LineIndex<'_>,
) -> Option<FnFact> {
    let body = func.body()?;
    let name_node = func.name()?;
    let name = name_node.text().to_string();
    let (line, column) = lines.position(name_node.syntax().text_range().start());

    let (is_test, has_should_panic) = read_fn_attrs(func);

    let is_empty = is_empty_block(&body);
    let has_non_unit_return = has_non_unit_ret_type(func);
    // In a `#[should_panic]` test, the panic itself is the check, so discarded
    // results are not flagged.
    let collect_discards = is_test && !has_should_panic;
    let scan = scan_body(body.syntax(), collect_discards, lines);

    // Only a `#[test]` function's return value is checked by the test harness
    // via `Termination`. A regular helper returning a value does not assert.
    let fallible_return_check = is_test && has_non_unit_return && (scan.has_try || !is_empty);
    let direct_assertion =
        (is_test && has_should_panic) || scan.has_assertion || fallible_return_check;

    let qual_path = if inline_mods.is_empty() {
        name.clone()
    } else {
        format!("{}::{name}", inline_mods.join("::"))
    };

    Some(FnFact {
        name,
        qual_path,
        item: crate::attrs::item_path(func.syntax()),
        line,
        column,
        is_test,
        same_file_propagatable: !in_impl && (is_test || in_test_mod),
        is_empty,
        same_file_assertion: direct_assertion,
        same_file_invokes_binary: scan.invokes_binary,
        discarded_results: scan.discarded_results,
        callees: scan.callees,
    })
}

/// Returns `(is_test, has_should_panic)` for the attributes of `func`.
fn read_fn_attrs(func: &ast::Fn) -> (bool, bool) {
    let mut is_test = false;
    let mut has_should_panic = false;
    for attr in func.attrs() {
        for attr_text in applied_bodies(&attr) {
            is_test |= is_non_bench_test_attr(&attr_text);
            has_should_panic |= is_should_panic_attr(&attr_text);
        }
    }
    (is_test, has_should_panic)
}

/// Propagates `same_file_assertion` and `same_file_invokes_binary` across
/// non-method test helper functions in `#[cfg(test)]` modules until a fixed
/// point is reached. Production functions and `impl` methods are excluded so
/// production `debug_assert!` or `Counter::new` never collide with test calls.
fn propagate_same_file(functions: &mut [FnFact]) {
    let mut by_name: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    for (idx, fact) in functions.iter().enumerate() {
        if fact.same_file_propagatable {
            by_name.entry(fact.name.clone()).or_default().push(idx);
        }
    }

    while propagate_round(functions, &by_name) {}
}

fn propagate_round(functions: &mut [FnFact], by_name: &FxHashMap<String, Vec<usize>>) -> bool {
    let mut changed = false;
    for idx in 0..functions.len() {
        if !functions[idx].same_file_propagatable
            || (functions[idx].same_file_assertion && functions[idx].same_file_invokes_binary)
        {
            continue;
        }
        changed |= propagate_fn(functions, idx, by_name);
    }
    changed
}

fn propagate_fn(
    functions: &mut [FnFact],
    idx: usize,
    by_name: &FxHashMap<String, Vec<usize>>,
) -> bool {
    let mut changed = false;
    let callees = functions[idx].callees.clone();
    for callee in &callees {
        if let Some(targets) = by_name.get(callee) {
            for &target in targets {
                changed |= propagate_from_target(functions, idx, target);
            }
        }
    }
    changed
}

fn propagate_from_target(functions: &mut [FnFact], idx: usize, target: usize) -> bool {
    if target == idx {
        return false;
    }
    let assertion_changed =
        functions[target].same_file_assertion && !functions[idx].same_file_assertion;
    if assertion_changed {
        functions[idx].same_file_assertion = true;
    }
    let binary_changed =
        functions[target].same_file_invokes_binary && !functions[idx].same_file_invokes_binary;
    if binary_changed {
        functions[idx].same_file_invokes_binary = true;
    }
    assertion_changed || binary_changed
}

/// True when `attr_text` (whitespace stripped) is a test attribute other than
/// `#[bench]` or `#[test::bench]`.
fn is_non_bench_test_attr(attr_text: &str) -> bool {
    let name = attr_text.split('(').next().unwrap_or(attr_text);
    !is_bench_attribute(name) && is_test_attribute(attr_text)
}

/// True when `attr_text` is `should_panic` or `should_panic(...)`.
fn is_should_panic_attr(attr_text: &str) -> bool {
    let name = attr_text.split('(').next().unwrap_or(attr_text);
    let last = name.rsplit("::").next().unwrap_or(name);
    last == "should_panic"
}

/// True when `body` has zero statements and no tail expression.
fn is_empty_block(body: &ast::BlockExpr) -> bool {
    body.stmt_list()
        .is_none_or(|list| list.statements().next().is_none() && list.tail_expr().is_none())
}

/// True when `func` declares a return type other than `()` or `!`.
fn has_non_unit_ret_type(func: &ast::Fn) -> bool {
    let Some(ret) = func.ret_type() else {
        return false;
    };
    let Some(ty) = ret.ty() else {
        return false;
    };
    let compact: String = ty
        .syntax()
        .text()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    !matches!(compact.as_str(), "()" | "!")
}

#[derive(Default)]
struct BodyScan {
    has_assertion: bool,
    has_try: bool,
    invokes_binary: bool,
    discarded_results: Vec<DiscardedResult>,
    callees: Vec<String>,
}

fn scan_body(body: &SyntaxNode, collect_discards: bool, lines: &LineIndex<'_>) -> BodyScan {
    let mut scan = BodyScan::default();
    let mut seen_callees: FxHashSet<String> = FxHashSet::default();

    for node in body.descendants() {
        scan_node(node, collect_discards, lines, &mut scan, &mut seen_callees);
    }

    scan
}

fn scan_node(
    node: SyntaxNode,
    collect_discards: bool,
    lines: &LineIndex<'_>,
    scan: &mut BodyScan,
    seen_callees: &mut FxHashSet<String>,
) {
    match node.kind() {
        SyntaxKind::TRY_EXPR => scan.has_try = true,
        SyntaxKind::MACRO_CALL => {
            if let Some(call) = ast::MacroCall::cast(node) {
                inspect_macro_call(&call, scan);
            }
        }
        SyntaxKind::METHOD_CALL_EXPR => {
            if let Some(call) = ast::MethodCallExpr::cast(node) {
                inspect_method_call(&call, scan, seen_callees);
            }
        }
        SyntaxKind::CALL_EXPR => {
            if let Some(call) = ast::CallExpr::cast(node) {
                inspect_call_expr(&call, scan, seen_callees);
            }
        }
        SyntaxKind::LET_STMT if collect_discards => {
            if let Some(stmt) = ast::LetStmt::cast(node) {
                inspect_let_discard(&stmt, lines, &mut scan.discarded_results);
            }
        }
        SyntaxKind::BIN_EXPR if collect_discards => {
            if let Some(expr) = ast::BinExpr::cast(node) {
                inspect_assign_discard(&expr, lines, &mut scan.discarded_results);
            }
        }
        _ => {}
    }
}

fn inspect_macro_call(call: &ast::MacroCall, scan: &mut BodyScan) {
    let Some(path) = call.path() else {
        return;
    };
    let Some(last) = last_segment(&path) else {
        return;
    };
    if is_assertion_macro(&last) {
        scan.has_assertion = true;
    }
    if matches!(last.as_str(), "cargo_bin" | "cargo_bin_cmd") {
        scan.invokes_binary = true;
    }
    let Some(tree) = call.token_tree() else {
        return;
    };
    if matches!(last.as_str(), "env" | "option_env")
        && tree.syntax().text().to_string().contains("CARGO_BIN_EXE_")
    {
        scan.invokes_binary = true;
    }
    scan_token_tree(tree.syntax(), scan);
}

/// Scans macro token trees (for example `tokio::select!`, `tokio::join!`,
/// `insta::with_settings!`) for nested assertion macros, assertion method
/// calls, and `cargo_bin!` invocations.
fn scan_token_tree(tree: &SyntaxNode, scan: &mut BodyScan) {
    let mut prev_kind: Option<SyntaxKind> = None;
    let mut prev_ident: Option<String> = None;

    for element in tree.descendants_with_tokens() {
        let Some(token) = element.into_token() else {
            continue;
        };
        let kind = token.kind();
        if is_trivia(kind) {
            continue;
        }
        process_macro_token(kind, token.text(), &mut prev_kind, &mut prev_ident, scan);
    }
}

const fn is_trivia(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::DOC_COMMENT
    )
}

fn process_macro_token(
    kind: SyntaxKind,
    text: &str,
    prev_kind: &mut Option<SyntaxKind>,
    prev_ident: &mut Option<String>,
    scan: &mut BodyScan,
) {
    if kind == SyntaxKind::BANG
        && let Some(ident) = prev_ident.as_deref()
    {
        scan.has_assertion |= is_assertion_macro(ident);
        scan.invokes_binary |= matches!(ident, "cargo_bin" | "cargo_bin_cmd");
    } else if kind == SyntaxKind::IDENT {
        if *prev_kind == Some(SyntaxKind::DOT) && is_assertion_method(text) {
            scan.has_assertion = true;
        }
        *prev_ident = Some(text.to_owned());
    } else {
        *prev_ident = None;
    }
    *prev_kind = Some(kind);
}

fn inspect_method_call(
    call: &ast::MethodCallExpr,
    scan: &mut BodyScan,
    seen_callees: &mut FxHashSet<String>,
) {
    let Some(name_ref) = call.name_ref() else {
        return;
    };
    let name = name_ref.text().to_string();
    if is_assertion_method(&name) {
        scan.has_assertion = true;
    }
    if name == "cargo_bin" {
        scan.invokes_binary = true;
    }
    if seen_callees.insert(name.clone()) {
        scan.callees.push(name);
    }
}

fn inspect_call_expr(
    call: &ast::CallExpr,
    scan: &mut BodyScan,
    seen_callees: &mut FxHashSet<String>,
) {
    let Some(ast::Expr::PathExpr(path_expr)) = call.expr() else {
        return;
    };
    let Some(path) = path_expr.path() else {
        return;
    };
    let Some(last) = last_segment(&path) else {
        return;
    };
    if is_assertion_helper_name(&last) {
        scan.has_assertion = true;
    }
    if matches!(last.as_str(), "cargo_bin" | "current_exe") {
        scan.invokes_binary = true;
    }
    if seen_callees.insert(last.clone()) {
        scan.callees.push(last);
    }
}

fn inspect_let_discard(stmt: &ast::LetStmt, lines: &LineIndex<'_>, out: &mut Vec<DiscardedResult>) {
    let Some(ast::Pat::WildcardPat(_)) = stmt.pat() else {
        return;
    };
    let Some(init) = stmt.initializer() else {
        return;
    };
    if let Some(target) = discarded_target(&init) {
        let (line, column) = lines.position(start_after_comments(stmt.syntax()));
        out.push(DiscardedResult {
            line,
            column,
            target,
            text: crate::call::key(init.syntax()),
        });
    }
}

fn inspect_assign_discard(
    expr: &ast::BinExpr,
    lines: &LineIndex<'_>,
    out: &mut Vec<DiscardedResult>,
) {
    if expr.op_kind() != Some(ast::BinaryOp::Assignment { op: None }) {
        return;
    }
    let Some(ast::Expr::UnderscoreExpr(_)) = expr.lhs() else {
        return;
    };
    let Some(rhs) = expr.rhs() else {
        return;
    };
    if let Some(target) = discarded_target(&rhs) {
        let (line, column) = lines.position(start_after_comments(expr.syntax()));
        out.push(DiscardedResult {
            line,
            column,
            target,
            text: crate::call::key(rhs.syntax()),
        });
    }
}

/// Returns a short label when `expr` is a call, method call, macro call,
/// `await` or block whose result is discarded, excluding benign cleanup and
/// infallible formatting idioms.
fn discarded_target(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::AwaitExpr(await_expr) => await_expr.expr().and_then(|e| discarded_target(&e)),
        ast::Expr::ParenExpr(paren) => paren.expr().and_then(|e| discarded_target(&e)),
        ast::Expr::CallExpr(call) => {
            let name = match call.expr() {
                Some(ast::Expr::PathExpr(path_expr)) => path_expr
                    .path()
                    .and_then(|p| last_segment(&p))
                    .unwrap_or_else(|| "call".to_owned()),
                _ => "call".to_owned(),
            };
            (!is_benign_discard_call(&name)).then_some(name)
        }
        ast::Expr::MethodCallExpr(call) => {
            let name = call
                .name_ref()
                .map_or_else(|| "method".to_owned(), |n| n.text().to_string());
            (!is_benign_discard_method(&name) && !is_assertion_method(&name)).then_some(name)
        }
        ast::Expr::MacroExpr(macro_expr) => {
            let name = macro_expr
                .macro_call()
                .and_then(|c| c.path())
                .and_then(|p| last_segment(&p))
                .unwrap_or_else(|| "macro".to_owned());
            (!is_benign_discard_macro(&name)).then(|| format!("{name}!"))
        }
        ast::Expr::BlockExpr(_) => Some("block".to_owned()),
        _ => None,
    }
}

fn last_segment(path: &ast::Path) -> Option<String> {
    path.segment()
        .and_then(|seg| seg.name_ref())
        .map(|name| name.text().to_string())
}

fn is_assertion_macro(name: &str) -> bool {
    matches!(
        name,
        "assert" | "check" | "panic" | "unreachable" | "todo" | "unimplemented" | "bail" | "ensure"
    ) || name.starts_with("assert_")
        || name.starts_with("debug_assert")
        || name.starts_with("prop_assert")
        || name.starts_with("expect_")
        || name.ends_with("_assert")
        || name.ends_with("_assert_eq")
        || name.ends_with("_assert_ne")
}

fn is_assertion_method(name: &str) -> bool {
    matches!(
        name,
        "unwrap" | "expect" | "unwrap_err" | "expect_err" | "assert" | "debug_assert"
    ) || is_assertion_helper_name(name)
}

fn is_assertion_helper_name(name: &str) -> bool {
    name.starts_with("assert")
        || name.starts_with("check_")
        || name == "check"
        || name.starts_with("verify")
        || name.starts_with("expect_")
        || name.starts_with("ensure_")
        || name.starts_with("must_")
        || name.starts_with("require_")
}

/// Free function calls commonly discarded in test cleanup or setup.
fn is_benign_discard_call(name: &str) -> bool {
    matches!(
        name,
        "remove_file"
            | "remove_dir"
            | "remove_dir_all"
            | "set_var"
            | "remove_var"
            | "drop"
            | "forget"
    )
}

/// Method calls commonly discarded in test teardown or best-effort signaling.
fn is_benign_discard_method(name: &str) -> bool {
    matches!(
        name,
        "kill" | "wait" | "try_wait" | "send" | "try_send" | "close" | "shutdown" | "flush"
    )
}

/// Infallible formatting and string-only macros commonly discarded in tests.
fn is_benign_discard_macro(name: &str) -> bool {
    matches!(name, "write" | "writeln" | "stringify")
}
