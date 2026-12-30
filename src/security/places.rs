//! What the syntax says about a place, for example `user.password`: how code
//! uses it, which condition says that it is empty, and which code writes to it
//! through `&mut`.

use ra_ap_syntax::ast::{self, HasArgList, HasName};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxNode, WalkEvent};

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

/// How the code around a reference uses the place behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The code does not change the place.
    Read,
    /// The code is the receiver of a call, the target of an assignment or
    /// behind `&mut`, and the flow can apply the write itself.
    Write,
    /// The code can write anything, now or later.
    Unknown,
}

/// The largest place that starts with `path`, for example `me.password` for the
/// `me` in `me.password.len()`, and how the code uses it.
pub fn access(path: &ast::PathExpr) -> (ast::Expr, Access) {
    let mut expr = ast::Expr::PathExpr(path.clone());
    loop {
        let Some(parent) = expr.syntax().parent() else {
            return (expr, Access::Unknown);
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
            outer => {
                let access = access_of(&expr, &parent, outer);
                return (expr, access);
            }
        }
    }
}

fn access_of(expr: &ast::Expr, parent: &SyntaxNode, outer: Option<ast::Expr>) -> Access {
    match outer {
        Some(ast::Expr::MethodCallExpr(call)) => {
            let name = call.name_ref().map_or_default(|name| plain(&name));
            if READS.contains(&name.as_str()) {
                Access::Read
            } else if appends(&call) || removes(&call) || name == "truncate" {
                Access::Write
            } else {
                Access::Unknown
            }
        }
        Some(ast::Expr::RefExpr(reference)) if reference.mut_token().is_some() => Access::Write,
        Some(ast::Expr::BinExpr(bin)) => match bin.op_kind() {
            Some(ast::BinaryOp::Assignment { .. }) if bin.lhs().as_ref() == Some(expr) => {
                Access::Write
            }
            // `other = reference` gives the reference another name.
            Some(ast::BinaryOp::Assignment { op: None }) => Access::Unknown,
            _ => Access::Read,
        },
        Some(
            ast::Expr::RefExpr(_)
            | ast::Expr::PrefixExpr(_)
            | ast::Expr::CastExpr(_)
            | ast::Expr::IndexExpr(_)
            | ast::Expr::IfExpr(_)
            | ast::Expr::WhileExpr(_),
        ) => Access::Read,
        // The scan makes a call of a macro such as `println!`.
        None if ast::ArgList::can_cast(parent.kind()) => {
            let call = parent.parent().and_then(ast::CallExpr::cast);
            let reads = call.filter(is_macro).is_some_and(|call| {
                let writes = call
                    .expr()
                    .and_then(|callee| variable(&callee))
                    .is_some_and(|name| name.starts_with("write"));
                let first = call.arg_list().and_then(|list| list.args().next());
                !writes || first.as_ref() != Some(expr)
            });
            if reads { Access::Read } else { Access::Unknown }
        }
        _ => Access::Unknown,
    }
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

/// The places that are empty when `condition` is true.
pub fn empty_places(condition: &ast::Expr) -> Vec<ast::Expr> {
    match condition {
        ast::Expr::ParenExpr(inner) => inner.expr().map_or_default(|inner| empty_places(&inner)),
        ast::Expr::BinExpr(bin)
            if bin.op_kind() == Some(ast::BinaryOp::LogicOp(ast::LogicOp::And)) =>
        {
            let sides = [bin.lhs(), bin.rhs()].into_iter().flatten();
            sides.flat_map(|side| empty_places(&side)).collect()
        }
        ast::Expr::MethodCallExpr(call)
            if call
                .name_ref()
                .is_some_and(|name| name.text() == "is_empty") =>
        {
            call.receiver()
                .filter(|to| !has_index(to))
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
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

/// True for a call that removes the old value of its receiver.
pub fn removes(call: &ast::MethodCallExpr) -> bool {
    let first = call.arg_list().and_then(|list| list.args().next());
    let is_zero = first.is_some_and(|arg| arg.syntax().text() == "0");
    call.name_ref().is_some_and(|name| {
        REMOVES.contains(&name.text()) || (name.text() == "truncate" && is_zero)
    })
}

/// True for an append inside `if text.is_empty() { .. }` on the same text: the
/// result can have only the new text.
pub fn fills_empty(call: &ast::MethodCallExpr) -> bool {
    let target = call.receiver().filter(|_| appends(call));
    let Some(target) = target.and_then(|to| place(&to)) else {
        return false;
    };
    let mut inner = call.syntax().clone();
    while let Some(outer) = inner.parent() {
        if let Some(branch) = ast::IfExpr::cast(outer.clone())
            && branch
                .then_branch()
                .is_some_and(|then| *then.syntax() == inner)
            && let Some(condition) = branch.condition()
            && empty_places(&condition)
                .iter()
                .any(|empty| place(empty).as_ref() == Some(&target))
        {
            return true;
        }
        inner = outer;
    }
    false
}

/// The place, the name and `mut` of `let name = &mut place`.
pub struct Borrow {
    /// The name of the reference.
    pub name: String,
    /// The place behind the reference.
    pub place: ast::Expr,
    /// True when the name can get another reference later.
    pub can_move: bool,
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
        can_move: ident.mut_token().is_some(),
    })
}

/// The places behind each `&mut` in a statement, and each argument that `extra`
/// accepts, when the variable is from outside the statement. A `let` in one
/// branch does not hide the variable in another branch.
pub fn lent_places(statement: &SyntaxNode, extra: impl Fn(&ast::Expr) -> bool) -> Vec<ast::Expr> {
    let own = ast::LetStmt::cast(statement.clone())
        .filter(|own| borrowed(own).is_some())
        .and_then(|own| own.initializer());
    let mut inner = InnerNames::default();
    let mut found = Vec::new();
    for event in statement.preorder() {
        let node = match event {
            WalkEvent::Enter(node) => node,
            WalkEvent::Leave(node) => {
                inner.leave(&node);
                continue;
            }
        };
        inner.enter(&node);
        let writes = |expr: &ast::Expr| match expr {
            ast::Expr::RefExpr(reference) => reference.mut_token().is_some(),
            _ => extra(expr),
        };
        let written = ast::Expr::cast(node).filter(writes);
        found.extend(written.filter(|expr| own.as_ref() != Some(expr) && !inner.hide(expr)));
    }
    found
}

/// The names that the code in a statement makes, at one point of a walk.
#[derive(Default)]
struct InnerNames {
    names: Vec<String>,
    /// The number of names before each open scope.
    scopes: Vec<usize>,
}

impl InnerNames {
    fn enter(&mut self, node: &SyntaxNode) {
        if is_scope(node) {
            self.scopes.push(self.names.len());
        }
        // The body of a loop has the names, and the iterable has not.
        let is_body = ast::BlockExpr::can_cast(node.kind());
        let owner = node.parent().filter(|_| is_body);
        if let Some(pat) = owner.and_then(ast::ForExpr::cast).and_then(|a| a.pat()) {
            self.names.extend(pattern_names(&pat));
        }
    }

    fn leave(&mut self, node: &SyntaxNode) {
        if is_scope(node)
            && let Some(start) = self.scopes.pop()
        {
            self.names.truncate(start);
        }
        self.names.extend(bound_after(node));
        // The `else` does not see the names of the condition.
        let branch = node.parent().and_then(ast::IfExpr::cast);
        let then = branch.and_then(|branch| branch.then_branch());
        if then.is_some_and(|then| then.syntax() == node)
            && let Some(&start) = self.scopes.last()
        {
            self.names.truncate(start);
        }
    }

    /// True when `expr` names a variable of the statement, or no variable.
    fn hide(&self, expr: &ast::Expr) -> bool {
        place(expr).is_none_or(|place| self.names.iter().any(|name| name == root(&place)))
    }
}

fn is_scope(node: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    matches!(
        node.kind(),
        K::BLOCK_EXPR
            | K::CLOSURE_EXPR
            | K::FN
            | K::FOR_EXPR
            | K::IF_EXPR
            | K::MATCH_ARM
            | K::WHILE_EXPR
    )
}

/// The names that the code after `node` sees, up to the end of the scope.
fn bound_after(node: &SyntaxNode) -> Vec<String> {
    if let Some(statement) = ast::LetStmt::cast(node.clone()) {
        statement.pat().map_or_default(|pat| pattern_names(&pat))
    } else if let Some(condition) = ast::LetExpr::cast(node.clone()) {
        condition.pat().map_or_default(|pat| pattern_names(&pat))
    } else if let Some(list) = ast::ParamList::cast(node.clone()) {
        let pats = list.params().filter_map(|param| param.pat());
        pats.flat_map(|pat| pattern_names(&pat)).collect()
    } else if let Some(pat) = ast::Pat::cast(node.clone())
        && node
            .parent()
            .is_some_and(|arm| ast::MatchArm::can_cast(arm.kind()))
    {
        pattern_names(&pat)
    } else {
        Vec::new()
    }
}
