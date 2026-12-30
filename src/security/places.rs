//! What the syntax says about a place, for example `user.password`: how code
//! uses a reference to it, and which condition says that it is empty.

use ra_ap_syntax::ast::{self, HasArgList, HasName, LiteralKind};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxNode};
use rustc_hash::FxHashSet;

use crate::attrs::plain_name;
use crate::security::flow::{is_macro, pattern_names, place, plain, root, variable};

/// Methods that only read their receiver, or that keep its content.
const READS: [&str; 42] = [
    "as_bytes",
    "as_deref",
    "as_encoded_bytes",
    "as_ref",
    "as_slice",
    "as_str",
    "bytes",
    "capacity",
    "chars",
    "clone",
    "cloned",
    "contains",
    "count",
    "ends_with",
    "eq",
    "eq_ignore_ascii_case",
    "expose_secret",
    "first",
    "get",
    "is_empty",
    "is_err",
    "is_none",
    "is_ok",
    "is_some",
    "iter",
    "last",
    "len",
    "lines",
    "parse",
    "reserve",
    "reserve_exact",
    "shrink_to_fit",
    "split",
    "split_whitespace",
    "starts_with",
    "to_lowercase",
    "to_owned",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "to_vec",
    "trim",
];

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
        ast::Expr::MethodCallExpr(call) => {
            let name = call.name_ref().map_or_default(|name| plain(&name));
            READS.contains(&name.as_str()) || appends(call) || removes(call)
        }
        ast::Expr::BinExpr(bin) => {
            // `other = reference` gives the reference another name.
            let assigns = matches!(
                bin.op_kind(),
                Some(ast::BinaryOp::Assignment { op: None }) | None
            );
            !assigns || bin.lhs().as_ref() == Some(expr)
        }
        ast::Expr::RefExpr(_)
        | ast::Expr::PrefixExpr(_)
        | ast::Expr::IndexExpr(_)
        | ast::Expr::IfExpr(_)
        | ast::Expr::WhileExpr(_) => true,
        _ => false,
    }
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
    let mut changed: FxHashSet<String> = FxHashSet::default();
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
                let empty = tested_as_empty(&part).filter(|empty| {
                    place(empty).is_some_and(|name| !changed.contains(root(&name)))
                });
                places.extend(empty);
                changed.extend(changed_names(part.syntax()));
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

/// The variables that a part of a condition makes, writes to or gives away.
fn changed_names(part: &SyntaxNode) -> Vec<String> {
    let mut names = Vec::new();
    for node in part.descendants() {
        if let Some(pat) = ast::Pat::cast(node.clone()) {
            names.extend(pattern_names(&pat));
        } else if let Some(path) = ast::PathExpr::cast(node) {
            names.extend(variable(&ast::Expr::PathExpr(path.clone())).filter(|_| !is_read(&path)));
        }
    }
    names
}

/// True for a variable that is only the receiver of a method that reads.
fn is_read(path: &ast::PathExpr) -> bool {
    let place = path.syntax().ancestors().find(|node| {
        !ast::PathExpr::can_cast(node.kind()) && !ast::FieldExpr::can_cast(node.kind())
    });
    let call = place.and_then(ast::MethodCallExpr::cast);
    call.and_then(|call| call.name_ref())
        .is_some_and(|name| READS.contains(&name.text()))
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

/// True for a call that removes the old value of its receiver.
pub fn removes(call: &ast::MethodCallExpr) -> bool {
    let first = call.arg_list().and_then(|list| list.args().next());
    let is_zero = first.is_some_and(|arg| match arg {
        ast::Expr::Literal(literal) => match literal.kind() {
            LiteralKind::IntNumber(number) => number.value().is_ok_and(|value| value == 0),
            _ => false,
        },
        _ => false,
    });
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
