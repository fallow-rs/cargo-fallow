//! What the syntax says about a place, for example `user.password`: how code
//! uses a reference to it, and which condition says that it is empty.

use ra_ap_syntax::ast::{self, HasArgList, HasName, LiteralKind};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxNode};
use rustc_hash::FxHashSet;

use crate::attrs::plain_name;
use crate::security::flow::{EXPRESSION_MACROS, plain, variable};

/// Methods that only read their receiver, or that keep its content.
const READS: [&str; 28] = [
    "bytes",
    "capacity",
    "char_indices",
    "chars",
    "clone",
    "cloned",
    "cmp",
    "contains",
    "count",
    "ends_with",
    "eq",
    "eq_ignore_ascii_case",
    "expose_secret",
    "find",
    "first",
    "get",
    "insert_str",
    "iter",
    "last",
    "len",
    "lines",
    "ne",
    "parse",
    "repeat",
    "reserve",
    "reserve_exact",
    "rfind",
    "starts_with",
];
/// The first parts of the names of such methods, for example `is_ascii`,
/// `trim_end` and `make_ascii_lowercase`.
const READ_STARTS: [&str; 12] = [
    "as_",
    "has_",
    "is_",
    "make_ascii_",
    "match",
    "rmatch",
    "rsplit",
    "shrink_to",
    "split",
    "strip_",
    "to_",
    "trim",
];

/// True for a method that only reads its receiver, or that keeps its content.
fn reads(call: &ast::MethodCallExpr) -> bool {
    call.name_ref().is_some_and(|name| {
        let name = name.text();
        let has_start = READ_STARTS.iter().any(|start| name.starts_with(start));
        // `as_mut_slice` gives a reference that can write.
        let can_write = name == "split_off" || name.split('_').any(|word| word == "mut");
        let cuts = name == "truncate" && int_argument(call).is_some();
        READS.contains(&name) || (has_start && !can_write) || cuts
    })
}

/// The number in a call with a literal number as its first argument.
fn int_argument(call: &ast::MethodCallExpr) -> Option<u128> {
    let ast::Expr::Literal(literal) = call.arg_list()?.args().next()? else {
        return None;
    };
    match literal.kind() {
        LiteralKind::IntNumber(number) => number.value().ok(),
        _ => None,
    }
}

/// The largest place that starts with the reference `path`, for example
/// `me.password` for the `me` in `me.password.reset()`, when the code around it
/// can write anything to the place, now or later. `None` when the code only
/// reads the place, or when the flow applies the write.
pub fn unknown_use(path: &ast::PathExpr) -> Option<ast::Expr> {
    let mut expr = ast::Expr::PathExpr(path.clone());
    loop {
        let Some(parent) = expr.syntax().parent() else {
            return Some(expr);
        };
        let outer = ast::Expr::cast(parent.clone());
        let is_base = match &outer {
            Some(ast::Expr::FieldExpr(_) | ast::Expr::ParenExpr(_)) => true,
            Some(ast::Expr::IndexExpr(index)) => index.base().as_ref() == Some(&expr),
            Some(ast::Expr::PrefixExpr(prefix)) => prefix.op_kind() == Some(ast::UnaryOp::Deref),
            _ => false,
        };
        match outer {
            Some(outer) if is_base => expr = outer,
            Some(outer) => return (!is_known_use(&expr, &outer)).then_some(expr),
            None => return (!is_macro_input(&expr, &parent)).then_some(expr),
        }
    }
}

/// True when `outer` reads the place `expr`, or writes to it in a way that the
/// flow applies.
fn is_known_use(expr: &ast::Expr, outer: &ast::Expr) -> bool {
    match outer {
        ast::Expr::MethodCallExpr(call) => reads(call) || appends(call) || removes(call),
        ast::Expr::BinExpr(bin) => {
            // `other = reference` gives the reference another name.
            let assigns = matches!(
                bin.op_kind(),
                Some(ast::BinaryOp::Assignment { op: None }) | None
            );
            !assigns || bin.lhs().as_ref() == Some(expr)
        }
        // `let other = &mut reference.field` makes another reference that the flow
        // follows.
        ast::Expr::RefExpr(reference) if reference.mut_token().is_some() => {
            let statement = reference.syntax().parent().and_then(ast::LetStmt::cast);
            let is_whole = matches!(expr, ast::Expr::PathExpr(_) | ast::Expr::ParenExpr(_));
            !is_whole && statement.is_some_and(|statement| borrowed(&statement).is_some())
        }
        ast::Expr::RefExpr(_)
        | ast::Expr::PrefixExpr(_)
        | ast::Expr::IndexExpr(_)
        | ast::Expr::IfExpr(_)
        | ast::Expr::WhileExpr(_) => true,
        _ => false,
    }
}

/// True for the place in `&mut place`.
pub fn is_lent(expr: &ast::Expr) -> bool {
    let reference = expr.syntax().parent().and_then(ast::RefExpr::cast);
    reference.is_some_and(|reference| reference.mut_token().is_some())
}

/// True for an input of a macro such as `println!`, which the scan makes a call.
/// The first argument of `write!` is no input.
fn is_macro_input(expr: &ast::Expr, list: &SyntaxNode) -> bool {
    let call = list.parent().and_then(ast::CallExpr::cast);
    call.filter(is_macro).is_some_and(|call| {
        let writes = call
            .expr()
            .and_then(|callee| variable(&callee))
            .is_some_and(|name| name.starts_with("write"));
        let first = call.arg_list().and_then(|list| list.args().next());
        !writes || first.as_ref() != Some(expr)
    })
}

/// The names, each with the field after it, in the tokens of a macro call.
pub fn macro_places(call: &ast::MacroCall) -> Vec<String> {
    let tokens: Vec<_> = call
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let text = |at: usize| tokens.get(at).map(|token| token.text());
    let name = |at: usize| {
        let token = tokens.get(at)?;
        let is_name = matches!(token.kind(), SyntaxKind::IDENT | SyntaxKind::SELF_KW);
        is_name.then(|| token.text().trim_start_matches("r#").to_owned())
    };
    let mut places = Vec::new();
    for at in 0..tokens.len() {
        if at > 0 && text(at - 1) == Some(".") {
            continue;
        }
        let Some(root) = name(at) else {
            continue;
        };
        let field = name(at + 2)
            .filter(|_| text(at + 1) == Some("."))
            .filter(|_| !matches!(text(at + 3), Some("(" | "::")));
        places.push(match field {
            Some(field) => format!("{root}.{field}"),
            None => root,
        });
    }
    places
}

/// The places that are empty after `condition` is true. A later part of the
/// condition can fill a place, or give its name to another variable.
pub fn empty_places(condition: &ast::Expr) -> Vec<ast::Expr> {
    let mut parts = vec![condition.clone()];
    let mut changed = Changed::default();
    let mut places = Vec::new();
    // The last part comes first.
    while let Some(part) = parts.pop() {
        match &part {
            ast::Expr::ParenExpr(inner) => parts.extend(inner.expr()),
            ast::Expr::BinExpr(bin)
                if bin.op_kind() == Some(ast::BinaryOp::LogicOp(ast::LogicOp::And)) =>
            {
                parts.extend([bin.lhs(), bin.rhs()].into_iter().flatten());
            }
            _ => {
                let empty = tested_as_empty(&part)
                    .filter(|empty| place(empty).is_some_and(|name| !changed.touch(&name)));
                places.extend(empty);
                changed.read(part.syntax());
            }
        }
    }
    places
}

/// The place in `place.is_empty()`.
fn tested_as_empty(test: &ast::Expr) -> Option<ast::Expr> {
    let ast::Expr::MethodCallExpr(call) = test else {
        return None;
    };
    let is_test = call.name_ref()?.text() == "is_empty";
    call.receiver().filter(|to| is_test && !has_index(to))
}

/// The places that a part of a condition makes, writes to or gives away.
#[derive(Default)]
struct Changed {
    places: FxHashSet<String>,
    /// Each value that has one of the places in it.
    around: FxHashSet<String>,
}

impl Changed {
    fn read(&mut self, part: &SyntaxNode) {
        for node in part.descendants() {
            if let Some(ident) = ast::IdentPat::cast(node.clone()) {
                self.places
                    .extend(ident.name().map(|name| plain_name(&name)));
            } else if let Some(path) = ast::PathExpr::cast(node)
                && !is_read(&path)
                && let Some(changed) = place(&largest_field(path))
            {
                self.around.extend(prefixes(&changed).map(str::to_owned));
                self.places.insert(changed);
            }
        }
    }

    /// True when a change can touch `place`.
    fn touch(&self, place: &str) -> bool {
        self.around.contains(place) || prefixes(place).any(|part| self.places.contains(part))
    }
}

/// `user`, `user.name` and `user.name.first` for the last one.
fn prefixes(place: &str) -> impl Iterator<Item = &str> {
    let ends = place.match_indices('.').map(|(at, _)| at);
    ends.chain([place.len()]).map(|end| &place[..end])
}

/// `user.name` for the `user` in `user.name.len()`.
fn largest_field(path: ast::PathExpr) -> ast::Expr {
    let around = path.syntax().ancestors().skip(1);
    let field = around.map_while(ast::FieldExpr::cast).last();
    field.map_or(ast::Expr::PathExpr(path), ast::Expr::FieldExpr)
}

/// True for a variable or a field of it in a part that only reads it.
fn is_read(path: &ast::PathExpr) -> bool {
    let mut outer = path.syntax().ancestors().skip(1);
    let outer = outer.find(|node| !ast::FieldExpr::can_cast(node.kind()));
    match outer.and_then(ast::Expr::cast) {
        Some(ast::Expr::MethodCallExpr(call)) => reads(&call),
        Some(ast::Expr::BinExpr(bin)) => {
            !matches!(bin.op_kind(), Some(ast::BinaryOp::Assignment { .. }) | None)
        }
        Some(ast::Expr::PrefixExpr(prefix)) => prefix.op_kind() == Some(ast::UnaryOp::Not),
        Some(ast::Expr::RefExpr(reference)) => reference.mut_token().is_none(),
        _ => false,
    }
}

/// True for one element of a value, for example `fields[1]`.
pub fn has_index(expr: &ast::Expr) -> bool {
    let mut nodes = expr.syntax().descendants();
    nodes.any(|node| ast::IndexExpr::can_cast(node.kind()))
}

/// Methods that remove the old value of the receiver.
const REMOVES: [&str; 3] = ["clear", "clone_from", "replace_range"];
/// Methods that add a text to the end of the receiver.
const APPENDS: [&str; 4] = ["push_str", "push", "extend", "extend_from_slice"];

/// True for a call that adds a text to the end of its receiver.
pub fn appends(call: &ast::MethodCallExpr) -> bool {
    call.name_ref()
        .is_some_and(|name| APPENDS.contains(&name.text()))
}

/// True for an append that adds one element, for example `names.push(name)`. The
/// new element says nothing about the others.
pub fn adds_element(call: &ast::MethodCallExpr) -> bool {
    let mut first = call.arg_list().and_then(|list| list.args().next());
    while let Some(ast::Expr::RefExpr(inner)) = &first {
        first = inner.expr();
    }
    call.name_ref().is_some_and(|name| match name.text() {
        "push" => !matches!(first, Some(ast::Expr::Literal(_))),
        "extend" => true,
        "extend_from_slice" => matches!(first, Some(ast::Expr::ArrayExpr(_))),
        _ => false,
    })
}

/// True for a call that removes the old value of its receiver.
pub fn removes(call: &ast::MethodCallExpr) -> bool {
    let is_zero = int_argument(call) == Some(0);
    call.name_ref().is_some_and(|name| {
        REMOVES.contains(&name.text()) || (name.text() == "truncate" && is_zero)
    })
}

/// The name and the place of `let name = &mut place`.
pub struct Borrow {
    /// The name of the reference.
    pub name: String,
    /// The place behind the reference.
    pub place: ast::Expr,
}

/// The parts of `let name = &mut place`.
pub fn borrowed(statement: &ast::LetStmt) -> Option<Borrow> {
    let ast::Pat::IdentPat(ident) = statement.pat()? else {
        return None;
    };
    let ast::Expr::RefExpr(reference) = statement.initializer()? else {
        return None;
    };
    reference.mut_token()?;
    Some(Borrow {
        name: plain_name(&ident.name()?),
        place: reference.expr()?,
    })
}

/// The variable in `name` or `(name)`, and not in `*name`.
pub fn whole_variable(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::ParenExpr(inner) => whole_variable(&inner.expr()?),
        ast::Expr::PathExpr(_) => variable(expr),
        _ => None,
    }
}

/// The variable or the field that `expr` names, for example `user.password`.
/// A reference and the value behind it are one place.
pub fn place(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::FieldExpr(field) => {
            let base = place(&field.expr()?)?;
            Some(format!("{base}.{}", plain(&field.name_ref()?)))
        }
        ast::Expr::RefExpr(inner) => place(&inner.expr()?),
        ast::Expr::ParenExpr(inner) => place(&inner.expr()?),
        ast::Expr::IndexExpr(inner) => place(&inner.base()?),
        ast::Expr::PrefixExpr(inner) if inner.op_kind() == Some(ast::UnaryOp::Deref) => {
            place(&inner.expr()?)
        }
        ast::Expr::CastExpr(inner) if matches!(inner.ty(), Some(ast::Type::RefType(_))) => {
            place(&inner.expr()?)
        }
        _ => variable(expr),
    }
}

/// The variable of a place or a key such as `user.password`.
pub fn root(place: &str) -> &str {
    place.split_once('.').map_or(place, |(root, _)| root)
}

/// True for a call that is a macro in the source. The scan puts a space in the
/// place of the `!`.
pub fn is_macro(call: &ast::CallExpr) -> bool {
    call.expr()
        .zip(call.arg_list())
        .is_some_and(|(callee, list)| {
            let name = match &callee {
                ast::Expr::PathExpr(path) => path.path().and_then(|path| path.segment()),
                _ => None,
            };
            let name = name.and_then(|segment| segment.name_ref());
            name.is_some_and(|name| EXPRESSION_MACROS.contains(&name.text()))
                && callee.syntax().text_range().end() < list.syntax().text_range().start()
        })
}
