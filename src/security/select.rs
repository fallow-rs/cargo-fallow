//! Code that runs only when the data names a weak hash: the program then reads
//! an old value, and does not choose the hash.

use std::cell::RefCell;

use ra_ap_syntax::ast;
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxNode};
use rustc_hash::FxHashMap;

use crate::security::flow::leaves;
use crate::security::names::{is_password, words};

/// The conditions and patterns of a file that the check read, and whether each
/// one names a weak hash.
#[derive(Default)]
pub struct Selectors {
    patterns: RefCell<FxHashMap<SyntaxNode, bool>>,
    conditions: RefCell<FxHashMap<SyntaxNode, bool>>,
    /// The answer for all guards before a statement in its block.
    guards: RefCell<FxHashMap<SyntaxNode, bool>>,
}

impl Selectors {
    /// True for code in an arm of a `match`, in a branch of an `if`, on the right
    /// side of `&&` or `||`, or after a guard that leaves the function, when the
    /// pattern or the condition names a weak hash.
    pub fn select(&self, code: &SyntaxNode) -> bool {
        code.ancestors()
            .take_while(|node| !ast::Fn::can_cast(node.kind()))
            .any(|node| self.selects_in(&node, code) || self.is_guarded(&node))
    }

    fn selects_in(&self, node: &SyntaxNode, code: &SyntaxNode) -> bool {
        let is_before = |part: &SyntaxNode| !part.text_range().contains_range(code.text_range());
        let (pattern, condition) = selector(node);
        pattern
            .filter(is_before)
            .is_some_and(|part| self.is_weak_pattern(part))
            || condition
                .filter(is_before)
                .is_some_and(|part| self.is_weak_condition(part))
    }

    fn is_weak_pattern(&self, pattern: SyntaxNode) -> bool {
        let mut known = self.patterns.borrow_mut();
        *known.entry(pattern).or_insert_with_key(names_an_algorithm)
    }

    /// A chain of `&&` keeps the answer for each of its starts, so a long chain
    /// costs its length once.
    fn is_weak_condition(&self, condition: SyntaxNode) -> bool {
        let mut known = self.conditions.borrow_mut();
        let mut chain = Vec::new();
        let mut part = condition;
        let mut found = loop {
            if let Some(&found) = known.get(&part) {
                break found;
            }
            let Some((left, right)) = logic_parts(&part) else {
                let found = names_an_algorithm(&part);
                known.insert(part, found);
                break found;
            };
            chain.push((part, right));
            part = left;
        };
        for (part, right) in chain.into_iter().rev() {
            found = found || names_an_algorithm(&right);
            known.insert(part, found);
        }
        found
    }

    /// True when a guard such as `if scheme != "md5" { return .. }` is before
    /// `node` in its block.
    fn is_guarded(&self, node: &SyntaxNode) -> bool {
        let in_block = node
            .parent()
            .is_some_and(|parent| ast::StmtList::can_cast(parent.kind()));
        if !in_block {
            return false;
        }
        let mut open = Vec::new();
        let mut next = Some(node.clone());
        let mut found = false;
        while let Some(statement) = next {
            if let Some(&known) = self.guards.borrow().get(&statement) {
                found = known;
                break;
            }
            next = statement.prev_sibling();
            open.push(statement);
        }
        for statement in open.into_iter().rev() {
            let before = statement.prev_sibling().and_then(|before| guard(&before));
            found = found || before.is_some_and(|condition| self.is_weak_condition(condition));
            self.guards.borrow_mut().insert(statement, found);
        }
        found
    }
}

/// The condition of an `if` that leaves the function or the loop.
fn guard(statement: &SyntaxNode) -> Option<SyntaxNode> {
    let ast::Expr::IfExpr(branch) = ast::ExprStmt::cast(statement.clone())
        .and_then(|statement| statement.expr())
        .or_else(|| ast::Expr::cast(statement.clone()))?
    else {
        return None;
    };
    let then = ast::Expr::BlockExpr(branch.then_branch()?);
    leaves(&then, true).then(|| branch.condition().map(|found| found.syntax().clone()))?
}

/// The pattern and the condition that select the code in `node`.
fn selector(node: &SyntaxNode) -> (Option<SyntaxNode>, Option<SyntaxNode>) {
    if let Some(arm) = ast::MatchArm::cast(node.clone()) {
        let guard = arm.guard().map(|guard| guard.syntax().clone());
        return (arm.pat().map(|pat| pat.syntax().clone()), guard);
    }
    if let Some((left, _)) = logic_parts(node) {
        return (None, Some(left));
    }
    let condition = ast::IfExpr::cast(node.clone()).and_then(|found| found.condition());
    (None, condition.map(|found| found.syntax().clone()))
}

/// The two sides of `&&` or `||`.
fn logic_parts(node: &SyntaxNode) -> Option<(SyntaxNode, SyntaxNode)> {
    let bin = ast::BinExpr::cast(node.clone())?;
    matches!(bin.op_kind(), Some(ast::BinaryOp::LogicOp(_))).then_some(())?;
    Some((bin.lhs()?.syntax().clone(), bin.rhs()?.syntax().clone()))
}

/// True for a condition or a pattern with an algorithm as a value: `Scheme::Md5`,
/// `"md5"` or `is_md5`. A digest such as `Md5::digest(..)` is no such value, and
/// neither is an SQL query or a column such as `password_md5`.
fn names_an_algorithm(condition: &SyntaxNode) -> bool {
    let tokens = condition.descendants_with_tokens();
    tokens.filter_map(NodeOrToken::into_token).any(|token| {
        let text = token.text();
        let is_value = match token.kind() {
            SyntaxKind::STRING => true,
            SyntaxKind::IDENT => {
                let is_flag = ["is_", "use_", "uses_"]
                    .iter()
                    .any(|start| text.starts_with(start));
                let next = token.next_token().map(|next| next.kind());
                is_flag
                    || (text.starts_with(char::is_uppercase)
                        && !matches!(next, Some(SyntaxKind::COLON2)))
            }
            _ => false,
        };
        is_value
            && !text.contains(char::is_whitespace)
            && !is_password(text)
            && names_a_weak_hash(text)
    })
}

fn names_a_weak_hash(text: &str) -> bool {
    words(text)
        .iter()
        .any(|word| matches!(word.as_str(), "md5" | "sha" | "sha1"))
}
