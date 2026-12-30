//! Reads the feature guards and the environment toggles of one parsed file.

use ra_ap_syntax::ast::{self, HasArgList, HasAttrs, HasName};
use ra_ap_syntax::{AstNode, AstToken, NodeOrToken, SyntaxKind, SyntaxNode, TextRange, TextSize};
use rustc_hash::FxHashSet;

use crate::attrs::{item_path, plain_name};
use crate::parse::Edition;
use crate::structure::cfg::{Attribute, Condition, compact, conditions_around, is_feature_name};
use crate::structure::imports::{Names, visible_range};
use crate::structure::source::LineIndex;

/// One `cfg` condition that names a feature.
#[derive(Debug, Clone)]
pub struct Guard {
    /// The condition.
    pub own: Condition,
    /// The conditions of the code around it, in the same file.
    pub around: Vec<Condition>,
    /// The line and the column.
    pub place: (u32, u32),
    /// The function or the other item with the guard, and the condition.
    pub item: String,
    /// True for a `cfg` inside a `cfg_attr` that can be off: the check judges only whether a
    /// build can meet it. A `cfg_attr` that never applies always keeps its item.
    pub is_applied: bool,
    /// True when the check judges only the names in the guard: a guard on
    /// `compile_error!` must be dead in each correct build, and a branch of
    /// `cfg_if!` also depends on the branches before it.
    pub names_only: bool,
    /// The macro that gives the guard, or `None` for an attribute.
    pub by_macro: Option<&'static str>,
}

/// One read of an environment variable with a literal name.
#[derive(Debug, Clone)]
pub struct EnvRead {
    /// The name of the variable.
    pub name: String,
    /// The function or the other item with the read, and what reads the variable.
    pub item: String,
    /// The conditions of the code around it, in the same file.
    pub around: Vec<Condition>,
    /// The line and the column.
    pub place: (u32, u32),
    /// True when the code only asks whether the variable is set, or compares
    /// it with a switch value.
    pub is_switch: bool,
    /// True when the code does not use the value.
    pub is_discarded: bool,
    /// True when the source has the name in plain text, with no escape.
    pub is_plain: bool,
    /// The macro that reads the variable, or `None` for a function call.
    pub by_macro: Option<&'static str>,
}

/// The flags of one file.
#[derive(Debug, Clone, Default)]
pub struct FileFlags {
    /// The guards that the compiler evaluates for this file.
    pub guards: Vec<Guard>,
    /// The environment reads.
    pub reads: Vec<EnvRead>,
    /// The string literals that can name a feature, also in macro tokens.
    pub strings: FxHashSet<String>,
    /// The macros that the file defines.
    pub macros: FxHashSet<String>,
}

/// Reads the string literals that can name a feature.
fn read_strings(file: &ast::SourceFile, found: &mut FileFlags) {
    let values = file
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter_map(ast::String::cast)
        .filter_map(|text| text.value().ok().map(|value| value.into_owned()));
    for value in values {
        if value.len() <= 64
            || value.contains("feature")
            || value.contains("FEATURE")
            || is_feature_name(&value)
        {
            found.strings.insert(value);
        }
    }
}

/// Reads the flags of `file`.
pub fn scan(file: &ast::SourceFile, text: &str, _edition: Edition) -> FileFlags {
    let index = LineIndex::new(text);
    let mut found = FileFlags::default();
    read_strings(file, &mut found);
    let names = Names::of(file);
    for node in file.syntax().descendants() {
        if let Some(attr) = ast::Attr::cast(node.clone()) {
            attribute(&attr, &index, &mut found);
        } else if let Some(call) = ast::MacroCall::cast(node.clone()) {
            macro_call(&call, &names, &index, &mut found);
        } else if let Some(rules) = ast::MacroRules::cast(node.clone()) {
            found
                .macros
                .extend(rules.name().map(|name| plain_name(&name)));
        } else if let Some(call) = ast::CallExpr::cast(node) {
            env_call(&call, &names, &index, &mut found);
        }
    }
    found
}

fn attribute(attr: &ast::Attr, index: &LineIndex<'_>, found: &mut FileFlags) {
    let (Some(attribute), Some(owner)) = (Attribute::of(attr), attr.syntax().parent()) else {
        return;
    };
    let mut push = |own: Condition, judged: bool, is_applied: bool| {
        if own.features().is_empty() {
            return;
        }
        let is_error = owner.kind() != SyntaxKind::SOURCE_FILE && has_compile_error(&owner);
        found.guards.push(Guard {
            item: guard_item(attr.syntax(), &own),
            own,
            around: conditions_around(attr.syntax(), Some(attr)),
            place: index.position(attr.syntax().text_range().start()),
            is_applied,
            names_only: !judged || is_error,
            by_macro: None,
        });
    };
    match attribute {
        Attribute::Cfg(own) => push(own, true, false),
        Attribute::CfgAttr {
            when,
            nested,
            applied,
        } => {
            let can_skip = when != Condition::All(Vec::new());
            push(when, true, false);
            push(Condition::Any(nested), false, false);
            for condition in applied {
                push(condition, true, can_skip);
            }
        }
    }
}

/// The items around a guard and its condition. The other text of an attribute
/// is not about the flag, and it can hold a secret.
fn guard_item(guard: &SyntaxNode, own: &Condition) -> String {
    format!("{}::{own}", item_path(guard))
}

/// True when the code of a node calls `compile_error!`.
fn has_compile_error(node: &SyntaxNode) -> bool {
    let mut tokens = node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .peekable();
    while let Some(token) = tokens.next() {
        if token.text() == "compile_error"
            && tokens
                .peek()
                .is_some_and(|next| next.kind() == SyntaxKind::BANG)
        {
            return true;
        }
    }
    false
}

/// The macros that the check reads.
const MACROS: [&str; 3] = ["cfg", "cfg_if", "option_env"];

fn macro_call(call: &ast::MacroCall, names: &Names, index: &LineIndex<'_>, found: &mut FileFlags) {
    let by_macro = call.path().and_then(|path| {
        MACROS
            .into_iter()
            .find(|name| names.is_known_macro(&path, name))
    });
    let Some(tokens) = call.token_tree() else {
        return;
    };
    let place = index.position(call.syntax().text_range().start());
    match by_macro {
        Some("cfg") => {
            let text = compact(tokens.syntax());
            let inner = text
                .strip_prefix(['(', '[', '{'])
                .and_then(|rest| rest.strip_suffix([')', ']', '}']))
                .unwrap_or(&text);
            let own = Condition::parse(inner);
            if !own.features().is_empty() {
                found.guards.push(Guard {
                    item: guard_item(call.syntax(), &own),
                    own,
                    around: conditions_around(call.syntax(), None),
                    place,
                    is_applied: false,
                    names_only: false,
                    by_macro,
                });
            }
        }
        // The conditions of the branches are direct children. The code in a
        // branch can be a macro for another crate.
        Some("cfg_if") => {
            for tree in tokens.syntax().children().filter_map(ast::TokenTree::cast) {
                let text = compact(tree.syntax());
                if let Some(inner) = text
                    .strip_prefix("[cfg(")
                    .and_then(|rest| rest.strip_suffix(")]"))
                {
                    let own = Condition::parse(inner);
                    if !own.features().is_empty() {
                        found.guards.push(Guard {
                            item: guard_item(tree.syntax(), &own),
                            own,
                            around: Vec::new(),
                            place: index.position(tree.syntax().text_range().start()),
                            is_applied: false,
                            names_only: true,
                            by_macro,
                        });
                    }
                }
            }
        }
        Some("option_env") => {
            if let Some((name, source)) = only_string(&tokens) {
                let node = call
                    .syntax()
                    .parent()
                    .filter(|parent| ast::MacroExpr::can_cast(parent.kind()))
                    .unwrap_or_else(|| call.syntax().clone());
                let read = env_read(name, &source, &node, place, "option_env");
                let read = EnvRead { by_macro, ..read };
                found.reads.push(read);
            }
        }
        _ => {}
    }
}

/// The value and the source of a macro argument that is one string literal.
fn only_string(tokens: &ast::TokenTree) -> Option<(String, String)> {
    let mut parts = tokens
        .syntax()
        .children_with_tokens()
        .filter(|part| !part.kind().is_trivia() && part.kind() != SyntaxKind::COMMA);
    // The first and the last part are the brackets.
    let (_, literal, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    let text = ast::String::cast(literal.into_token()?)?;
    let value = text.value().ok()?.into_owned();
    Some((value, text.text().to_owned()))
}

fn env_call(call: &ast::CallExpr, names: &Names, index: &LineIndex<'_>, found: &mut FileFlags) {
    let Some(ast::Expr::PathExpr(callee)) = call.expr() else {
        return;
    };
    let full = callee
        .path()
        .map_or_default(|path| names.resolve(&path).join("::"));
    if !matches!(full.as_str(), "std::env::var" | "std::env::var_os") {
        return;
    }
    let first = call.arg_list().and_then(|list| list.args().next());
    let Some(ast::Expr::Literal(literal)) = first else {
        return;
    };
    let name = ast::String::cast(literal.token())
        .and_then(|text| text.value().ok().map(|value| value.into_owned()));
    if let Some(name) = name {
        let place = index.position(call.syntax().text_range().start());
        let source = literal.token();
        let read = env_read(name, source.text(), call.syntax(), place, &full);
        found.reads.push(read);
    }
}

fn env_read(
    name: String,
    source: &str,
    node: &SyntaxNode,
    place: (u32, u32),
    reader: &str,
) -> EnvRead {
    EnvRead {
        around: conditions_around(node, None),
        place,
        item: format!("{}::{reader}", item_path(node)),
        is_switch: is_switch(node),
        is_discarded: is_discarded(node),
        is_plain: source.contains(&name),
        by_macro: None,
        name,
    }
}

/// Methods that tell only whether the variable is set.
const PRESENCE: [&str; 4] = ["is_err", "is_none", "is_ok", "is_some"];
/// Methods that keep the text of the variable, and whether it is set.
const SAME: [&str; 6] = ["as_deref", "as_ref", "clone", "cloned", "map_err", "ok"];
/// Methods that keep the text of the variable, or give a text for a variable
/// that is not set.
const SAME_TEXT: [&str; 24] = [
    "as_bytes",
    "as_os_str",
    "as_str",
    "borrow",
    "expect",
    "into",
    "into_owned",
    "into_string",
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_lowercase",
    "to_owned",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "to_vec",
    "trim",
    "trim_end",
    "trim_start",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
];
/// Methods that give the text to a closure.
const GIVES: [&str; 8] = [
    "and_then",
    "filter",
    "is_none_or",
    "is_ok_and",
    "is_some_and",
    "map",
    "map_or",
    "map_or_else",
];

/// What one expression around a read says about the value.
enum Step {
    /// The expression gives the value. The flag is true while the result shows
    /// whether the variable is set.
    Same(bool),
    /// The code decides here whether the variable is a switch.
    Decided(bool),
}

/// True when the calls on the value ask only for its presence, or compare it
/// with a switch value such as `"1"`.
fn is_switch(node: &SyntaxNode) -> bool {
    is_switch_from(node, true)
}

/// The same for a value whose result shows whether the variable is set only
/// when `has_presence` is true.
fn is_switch_from(node: &SyntaxNode, mut has_presence: bool) -> bool {
    let mut current = node.clone();
    while let Some(parent) = current.parent() {
        match step_of(&current, &parent, has_presence) {
            Step::Same(presence) => has_presence = presence,
            Step::Decided(answer) => return answer,
        }
        current = parent;
    }
    false
}

/// What `parent`, the node around `current`, says about the value.
fn step_of(current: &SyntaxNode, parent: &SyntaxNode, has_presence: bool) -> Step {
    if let Some(call) = ast::MethodCallExpr::cast(parent.clone()) {
        method_step(&call, has_presence)
    } else if let Some(bin) = ast::BinExpr::cast(parent.clone()) {
        let is_left = bin.lhs().is_some_and(|left| left.syntax() == current);
        let other = if is_left { bin.rhs() } else { bin.lhs() };
        let is_switch = |other: &ast::Expr| {
            is_switch_value(other)
                || (has_presence && matches!(other.syntax().text().to_string().as_str(), "None"))
        };
        Step::Decided(is_comparison(&bin) && other.is_some_and(|other| is_switch(&other)))
    } else if is_wrapper(parent) {
        Step::Same(has_presence)
    } else if let Some(condition) = ast::LetExpr::cast(parent.clone()) {
        let pats: Vec<ast::Pat> = condition.pat().into_iter().collect();
        Step::Decided(are_switches(&pats, has_presence))
    } else if let Some(found) = ast::MatchExpr::cast(parent.clone()) {
        let arms = found.match_arm_list().into_iter();
        let pats = arms.flat_map(|list| list.arms());
        let pats: Vec<ast::Pat> = pats.filter_map(|arm| arm.pat()).collect();
        Step::Decided(are_switches(&pats, has_presence))
    } else if let Some(statement) = ast::LetStmt::cast(parent.clone()) {
        let pats: Vec<ast::Pat> = statement.pat().into_iter().collect();
        Step::Decided(are_switches(&pats, has_presence))
    } else {
        Step::Decided(false)
    }
}

/// True when the patterns and the code that uses their names ask only whether
/// the value is set, or compare it with a switch value.
fn are_switches(pats: &[ast::Pat], has_presence: bool) -> bool {
    let answers: Option<Vec<bool>> = pats
        .iter()
        .map(|pat| pattern_asks(pat, has_presence))
        .collect();
    answers.is_some_and(|answers| answers.contains(&true))
}

/// What a part of a pattern says about the value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Nothing.
    Silent,
    /// The value is set, or it is not set.
    Shape,
    /// The value is one of a switch.
    Switch,
    /// The code needs the text.
    Text,
}

/// True when a pattern asks for a switch, as `Some(_)`, `Ok("1")` and `Err(_)`
/// do, and false for `_`. The result is `None` when the code needs the text.
fn pattern_asks(pat: &ast::Pat, has_presence: bool) -> Option<bool> {
    let nodes = pat.syntax().descendants();
    let parts: Vec<Part> = nodes
        .filter(|node| !is_in_error(node))
        .map(|node| part_of(&node, pat, has_presence))
        .collect();
    let has = |part: Part| parts.contains(&part);
    (!has(Part::Text)).then(|| has(Part::Switch) || (has(Part::Shape) && has_presence))
}

fn part_of(node: &SyntaxNode, pat: &ast::Pat, has_presence: bool) -> Part {
    if let Some(text) = ast::LiteralPat::cast(node.clone()) {
        let literal = text.literal().map(ast::Expr::Literal);
        if literal.is_some_and(|literal| is_switch_value(&literal)) {
            Part::Switch
        } else {
            Part::Text
        }
    } else if let Some(ident) = ast::IdentPat::cast(node.clone()) {
        name_part(&ident, has_presence, node == pat.syntax())
    } else if ast::TupleStructPat::can_cast(node.kind()) {
        Part::Shape
    } else {
        Part::Silent
    }
}

/// What the name of a pattern says. `is_whole` is true for a name that is the
/// complete pattern.
fn name_part(ident: &ast::IdentPat, has_presence: bool, is_whole: bool) -> Part {
    let name = ident.name().map_or_default(|name| plain_name(&name));
    if name.starts_with(char::is_uppercase) {
        // The text of a constant in `Ok(NAME)` is not known.
        return if is_whole { Part::Shape } else { Part::Text };
    }
    let is_switch = |node: &SyntaxNode| is_switch_from(node, has_presence && is_whole);
    match uses_of(ident) {
        Some(uses) if uses.is_empty() => Part::Silent,
        Some(uses) if uses.iter().all(is_switch) => Part::Switch,
        _ => Part::Text,
    }
}

/// True for a part of `Err(..)`, which has no text of the variable.
fn is_in_error(node: &SyntaxNode) -> bool {
    let around = node.ancestors().skip(1);
    around
        .take_while(|node| ast::Pat::can_cast(node.kind()))
        .filter_map(ast::TupleStructPat::cast)
        .filter_map(|pat| pat.path()?.segment()?.name_ref())
        .any(|name| name.text() == "Err")
}

/// The uses of the variable of a pattern, or `None` when the code can change
/// the variable or read it in the tokens of a macro.
fn uses_of(ident: &ast::IdentPat) -> Option<Vec<SyntaxNode>> {
    if ident.mut_token().is_some() || ident.pat().is_some() {
        return None;
    }
    let name = plain_name(&ident.name()?);
    let range = visible_range(ident.syntax())?;
    let owner = ident
        .syntax()
        .ancestors()
        .find(|node| node.text_range().contains_range(range))?;
    let is_visible = is_visible_in(&owner, &name, range);
    let mut last = None;
    for token in owner
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
    {
        let in_macro = || {
            token
                .parent_ancestors()
                .any(|node| ast::TokenTree::can_cast(node.kind()))
        };
        let names_it = match token.kind() {
            SyntaxKind::IDENT => plain(token.text()) == name && last != Some(SyntaxKind::DOT),
            SyntaxKind::STRING => token.text().contains(&format!("{{{name}")),
            _ => false,
        };
        if names_it && is_visible(token.text_range().start()) && in_macro() {
            return None;
        }
        last = Some(token.kind());
    }
    let uses = owner
        .descendants()
        .filter_map(ast::PathExpr::cast)
        .filter(|path| is_visible(path.syntax().text_range().start()))
        .filter(|path| base_name(&ast::Expr::PathExpr(path.clone())).as_ref() == Some(&name))
        .map(|path| path.syntax().clone())
        .collect();
    Some(uses)
}

/// Tells whether a place in `range` sees the variable `name` that has this
/// range, and not another variable with the name. A `let` that some builds do
/// not have hides nothing in the other builds.
fn is_visible_in(
    owner: &SyntaxNode,
    name: &str,
    range: TextRange,
) -> impl Fn(TextSize) -> bool + use<> {
    let is_in_each_build = |ident: &ast::IdentPat| {
        let statement = ident.syntax().ancestors().find_map(ast::LetStmt::cast);
        !statement.is_some_and(|statement| {
            let mut attrs = statement.attrs().filter_map(|attr| Attribute::of(&attr));
            attrs.any(|attr| attr.condition().is_some())
        })
    };
    let hidden: Vec<TextRange> = variables_named(owner, name)
        .filter(|ident| ident.syntax().text_range().start() >= range.start())
        .filter(is_in_each_build)
        .filter_map(|ident| visible_range(ident.syntax()))
        // `Ok(name) | Err(name)` is one variable.
        .filter(|other| *other != range)
        .collect();
    move |at| range.contains(at) && !hidden.iter().any(|range| range.contains(at))
}

/// The patterns in `node` that make a variable with the name.
fn variables_named(node: &SyntaxNode, name: &str) -> impl Iterator<Item = ast::IdentPat> {
    let idents = node.descendants().filter_map(ast::IdentPat::cast);
    idents.filter(move |ident| ident.name().is_some_and(|own| plain_name(&own) == name))
}

/// A name with no `r#`.
fn plain(name: &str) -> &str {
    name.trim_start_matches("r#")
}

fn method_step(call: &ast::MethodCallExpr, has_presence: bool) -> Step {
    let name = method_name(call);
    let name = name.as_str();
    if PRESENCE.contains(&name) {
        return Step::Decided(has_presence);
    }
    if name == "is_empty" {
        return Step::Decided(true);
    }
    if GIVES.contains(&name) && a_closure_compares(call) {
        return Step::Decided(true);
    }
    if SAME_TEXT.contains(&name) {
        return Step::Same(false);
    }
    if SAME.contains(&name)
        || (name == "map" && a_closure_keeps_the_text(call))
        || (name == "filter" && a_closure_drops_only_empty(call))
    {
        return Step::Same(has_presence);
    }
    // The result of `map` is set when the variable is set, but its text is
    // another one.
    Step::Decided(name == "map" && has_presence && asks_for_presence(call.syntax()))
}

/// True when the next method on `node` asks whether the value is set.
fn asks_for_presence(node: &SyntaxNode) -> bool {
    node.parent()
        .and_then(ast::MethodCallExpr::cast)
        .is_some_and(|call| PRESENCE.contains(&method_name(&call).as_str()))
}

fn method_name(call: &ast::MethodCallExpr) -> String {
    call.name_ref()
        .map_or_default(|name| name.text().to_string())
}

/// True for an expression with the value of its inner expression.
fn is_wrapper(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        SyntaxKind::PAREN_EXPR | SyntaxKind::REF_EXPR | SyntaxKind::TRY_EXPR
    ) || ast::PrefixExpr::cast(node.clone())
        .is_some_and(|prefix| prefix.op_kind() == Some(ast::UnaryOp::Deref))
}

fn is_comparison(bin: &ast::BinExpr) -> bool {
    matches!(
        bin.op_kind(),
        Some(ast::BinaryOp::CmpOp(ast::CmpOp::Eq { .. }))
    )
}

/// True when a closure of the call compares its parameter with a switch value,
/// for example `.is_ok_and(|value| value == "1")`.
fn a_closure_compares(call: &ast::MethodCallExpr) -> bool {
    // Only the last argument gets the value: `map_or_else` has another function
    // for the error.
    let last = call.arg_list().and_then(|list| list.args().last());
    let gets_value = |closure: &ast::ClosureExpr| {
        last.as_ref()
            .is_some_and(|last| last.syntax() == closure.syntax())
    };
    let mut closures = closures(call).filter(|(closure, _)| gets_value(closure));
    closures.any(|(closure, names)| {
        let is_param = |expr: &ast::Expr| has_text_of(expr, &closure, &names);
        closure
            .body()
            .into_iter()
            .flat_map(|body| body.syntax().descendants())
            .filter_map(ast::BinExpr::cast)
            .filter(is_comparison)
            // A closure inside can have a parameter with the same name.
            .filter(|bin| {
                let owner = bin.syntax().ancestors().find_map(ast::ClosureExpr::cast);
                owner.as_ref() == Some(&closure)
            })
            .filter_map(|bin| Some((bin.lhs()?, bin.rhs()?)))
            .any(|(left, right)| {
                (is_param(&left) && is_switch_value(&right))
                    || (is_param(&right) && is_switch_value(&left))
            })
    })
}

/// True when `expr` has the text of a parameter of the closure. A `let` in the
/// body can give the text a new variable, also with the same name.
fn has_text_of(expr: &ast::Expr, closure: &ast::ClosureExpr, params: &[String]) -> bool {
    let (Some(name), Some(body)) = (base_name(expr), closure.body()) else {
        return false;
    };
    let at = expr.syntax().text_range().start();
    let variable = variables_named(body.syntax(), &name)
        .filter(|ident| visible_range(ident.syntax()).is_some_and(|range| range.contains(at)))
        .last();
    let Some(variable) = variable else {
        return params.contains(&name);
    };
    let statement = variable.syntax().parent().and_then(ast::LetStmt::cast);
    let first = statement.and_then(|statement| statement.initializer());
    first.is_some_and(|first| has_text_of(&first, closure, params))
}

/// True when the closure of a `map` gives the text of the variable again.
fn a_closure_keeps_the_text(call: &ast::MethodCallExpr) -> bool {
    closures(call).any(|(closure, names)| {
        let body = closure.body().and_then(|body| base_name(&body));
        body.is_some_and(|name| names.contains(&name))
    })
}

/// True for `.filter(|text| !text.is_empty())`.
fn a_closure_drops_only_empty(call: &ast::MethodCallExpr) -> bool {
    closures(call).any(|(closure, names)| {
        let Some(ast::Expr::PrefixExpr(not)) = closure.body() else {
            return false;
        };
        let Some(ast::Expr::MethodCallExpr(inner)) = not.expr() else {
            return false;
        };
        let name = inner.receiver().and_then(|receiver| base_name(&receiver));
        not.op_kind() == Some(ast::UnaryOp::Not)
            && method_name(&inner) == "is_empty"
            && name.is_some_and(|name| names.contains(&name))
    })
}

/// The closures in the arguments of a call, with the names of the parameters.
fn closures(
    call: &ast::MethodCallExpr,
) -> impl Iterator<Item = (ast::ClosureExpr, Vec<String>)> + use<> {
    let args = call.arg_list().into_iter().flat_map(|list| list.args());
    args.filter_map(|arg| {
        let ast::Expr::ClosureExpr(closure) = arg else {
            return None;
        };
        let names = closure
            .param_list()
            .into_iter()
            .flat_map(|list| list.syntax().descendants())
            .filter_map(ast::IdentPat::cast)
            .filter_map(|ident| Some(plain_name(&ident.name()?)))
            .collect();
        Some((closure, names))
    })
}

/// The variable that gives the text of an expression.
fn base_name(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::PathExpr(path) => Some(
            path.path()?
                .as_single_name_ref()?
                .text()
                .trim_start_matches("r#")
                .to_owned(),
        ),
        ast::Expr::RefExpr(inner) => base_name(&inner.expr()?),
        ast::Expr::ParenExpr(inner) => base_name(&inner.expr()?),
        ast::Expr::PrefixExpr(inner) if inner.op_kind() == Some(ast::UnaryOp::Deref) => {
            base_name(&inner.expr()?)
        }
        ast::Expr::MethodCallExpr(call) => {
            let name = method_name(call);
            let same = [&SAME[..], &SAME_TEXT[..]]
                .concat()
                .contains(&name.as_str());
            base_name(&call.receiver().filter(|_| same)?)
        }
        _ => None,
    }
}

/// True for the text of a switch, also inside `Ok(..)` or `Some(..)`.
fn is_switch_value(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Literal(literal) => ast::String::cast(literal.token())
            .and_then(|text| text.value().ok().map(|value| value.to_ascii_lowercase()))
            .is_some_and(|value| {
                matches!(
                    value.as_str(),
                    "" | "0" | "1" | "true" | "false" | "yes" | "no" | "on" | "off"
                )
            }),
        ast::Expr::RefExpr(inner) => inner.expr().is_some_and(|expr| is_switch_value(&expr)),
        ast::Expr::ParenExpr(inner) => inner.expr().is_some_and(|expr| is_switch_value(&expr)),
        ast::Expr::MethodCallExpr(call) => {
            matches!(
                method_name(call).as_str(),
                "into" | "to_owned" | "to_string"
            ) && call.receiver().is_some_and(|expr| is_switch_value(&expr))
        }
        ast::Expr::CallExpr(call) => {
            let mut args = call.arg_list().into_iter().flat_map(|list| list.args());
            let first = args.next();
            let callee = call
                .expr()
                .map_or_default(|callee| callee.syntax().text().to_string());
            let wraps = ["Some", "Ok", "String::from", "OsStr::new", "OsString::from"]
                .into_iter()
                .any(|name| {
                    let start = callee.strip_suffix(name);
                    start.is_some_and(|start| start.is_empty() || start.ends_with("::"))
                });
            wraps && args.next().is_none() && first.is_some_and(|expr| is_switch_value(&expr))
        }
        _ => false,
    }
}

/// True for `let _ = read;` and for a statement with the read alone, also with
/// methods that only look at the value. `unwrap`, `expect` and `?` stop the
/// program when the variable is not set, so they use the value.
fn is_discarded(node: &SyntaxNode) -> bool {
    let mut current = node.clone();
    loop {
        let Some(parent) = current.parent() else {
            return false;
        };
        if let Some(statement) = ast::LetStmt::cast(parent.clone()) {
            let uses = match statement.pat() {
                Some(ast::Pat::WildcardPat(_)) => return true,
                Some(ast::Pat::IdentPat(ident)) => uses_of(&ident).unwrap_or_default(),
                _ => return false,
            };
            return !uses.is_empty() && uses.iter().all(is_discarded);
        }
        if ast::ExprStmt::can_cast(parent.kind()) {
            return true;
        }
        if !only_looks(&parent) {
            return false;
        }
        current = parent;
    }
}

/// True for a step on a value that has no effect of its own.
fn only_looks(node: &SyntaxNode) -> bool {
    if let Some(bin) = ast::BinExpr::cast(node.clone()) {
        return is_comparison(&bin);
    }
    let Some(call) = ast::MethodCallExpr::cast(node.clone()) else {
        return is_wrapper(node) && node.kind() != SyntaxKind::TRY_EXPR;
    };
    let name = method_name(&call);
    let has_argument = call
        .arg_list()
        .is_some_and(|list| list.args().next().is_some());
    let keeps = [&PRESENCE[..], &SAME[..], &SAME_TEXT[..], &["is_empty"]].concat();
    !has_argument && name != "unwrap" && keeps.contains(&name.as_str())
}
