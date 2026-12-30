//! The call at the place of a finding, to tell two calls of one rule apart.

use std::collections::{BTreeMap, BTreeSet};

use ra_ap_syntax::{AstNode as _, Edition, SyntaxKind, SyntaxNode, SyntaxToken, TextSize};

use crate::parse::with_parsed;

/// The line and the column of a finding, from 1.
pub(super) type Place = (u32, u32);

/// A call and the expression in front of it, as tokens. A comment, a space and
/// a trailing comma do not count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Call {
    /// For example `a[0]` in `a[0].unwrap()`.
    pub receiver: String,
    /// For example `.unwrap()`.
    pub text: String,
    /// The function that has the call, with its `impl` and its inline modules.
    pub function: String,
}

enum Found {
    Call(Call),
    /// The place is in the arguments of a macro, at an offset of their text.
    Macro(String, usize),
}

/// The code around the arguments of a macro that makes them Rust code: as the
/// arguments of a function, or as statements.
const WRAPPERS: [(&str, &str); 2] = [("fn f(){g(", ")}"), ("fn f(){", "}")];

/// The call at each place of a Rust file. A file that does not parse has none,
/// and neither has a macro with a syntax of its own.
pub(super) fn calls(source: &str, places: &BTreeSet<Place>) -> BTreeMap<Place, Call> {
    let found = with_parsed(source, Edition::CURRENT, |file, text| {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        let offset = |(line, column): Place| {
            let start = *starts.get(usize::try_from(line).ok()?.checked_sub(1)?)?;
            let skipped = usize::try_from(column).ok()?.checked_sub(1)?;
            let (index, _) = text[start..].char_indices().nth(skipped)?;
            Some(start + index)
        };
        let found = |place: &Place| {
            let offset = offset(*place)?;
            let function = function(file.syntax(), offset)?;
            Some((*place, function, find(file.syntax(), offset)?))
        };
        places.iter().filter_map(found).collect::<Vec<_>>()
    });
    found
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(place, function, found)| {
            let call = unwrap_macros(found)?;
            Some((place, Call { function, ..call }))
        })
        .collect()
}

/// Reads the arguments of a macro, and of each macro in them.
fn unwrap_macros(mut found: Found) -> Option<Call> {
    loop {
        let (source, offset) = match found {
            Found::Call(call) => return Some(call),
            Found::Macro(source, offset) => (source, offset),
        };
        found = WRAPPERS.iter().find_map(|(before, after)| {
            let text = format!("{before}{source}{after}");
            with_parsed(&text, Edition::CURRENT, |file, _| {
                find(file.syntax(), before.len() + offset)
            })
            .ok()?
        })?;
    }
}

/// The names of the items around `offset`, the inner one first.
fn function(root: &SyntaxNode, offset: usize) -> Option<String> {
    let at = TextSize::try_from(offset).ok()?;
    let token = root.token_at_offset(at).right_biased()?;
    let names = token.parent_ancestors().filter_map(|node| {
        let mut parts = node.children();
        match node.kind() {
            SyntaxKind::FN | SyntaxKind::MODULE | SyntaxKind::TRAIT => parts
                .find(|part| part.kind() == SyntaxKind::NAME)
                .map(|name| name.text().to_string()),
            SyntaxKind::IMPL => Some(
                parts
                    .take_while(|part| part.kind() != SyntaxKind::ASSOC_ITEM_LIST)
                    .map(|part| part.text().to_string())
                    .collect(),
            ),
            _ => None,
        }
    });
    Some(names.collect::<Vec<String>>().join(" "))
}

fn find(root: &SyntaxNode, offset: usize) -> Option<Found> {
    let at = TextSize::try_from(offset).ok()?;
    let token = root.token_at_offset(at).right_biased()?;
    let trees = token.parent_ancestors();
    if let Some(tree) = trees
        .filter(|node| node.kind() == SyntaxKind::TOKEN_TREE)
        .last()
    {
        let text = tree.text().to_string();
        let inner = text.get(1..text.len().checked_sub(1)?)?;
        let start = usize::from(tree.text_range().start()) + 1;
        return Some(Found::Macro(inner.to_owned(), offset.checked_sub(start)?));
    }
    let mut node = token.parent()?;
    while let Some(parent) = node.parent().filter(|parent| extends(&node, parent)) {
        node = parent;
    }
    let tokens: Vec<SyntaxToken> = node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let (before, after) =
        tokens.split_at(tokens.partition_point(|token| token.text_range().start() < at));
    Some(Found::Call(Call {
        receiver: join(before),
        text: join(after),
        function: String::new(),
    }))
}

/// True when `parent` is the rest of the path or of the call of `node`, and not
/// an expression that only contains it.
fn extends(node: &SyntaxNode, parent: &SyntaxNode) -> bool {
    match parent.kind() {
        SyntaxKind::PATH_SEGMENT
        | SyntaxKind::PATH
        | SyntaxKind::PATH_EXPR
        | SyntaxKind::PATH_TYPE
        | SyntaxKind::MACRO_CALL
        | SyntaxKind::MACRO_EXPR => true,
        SyntaxKind::CALL_EXPR => parent.first_child().as_ref() == Some(node),
        SyntaxKind::METHOD_CALL_EXPR | SyntaxKind::FIELD_EXPR => {
            node.kind() == SyntaxKind::NAME_REF
        }
        _ => false,
    }
}

fn join(tokens: &[SyntaxToken]) -> String {
    let mut joined = String::new();
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1).map(SyntaxToken::kind);
        let trailing = token.kind() == SyntaxKind::COMMA
            && matches!(
                next,
                Some(SyntaxKind::R_PAREN | SyntaxKind::R_BRACK | SyntaxKind::R_CURLY)
            );
        if !trailing {
            joined.push_str(token.text());
            joined.push(' ');
        }
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The receiver and the call at the last `needle` of an expression.
    fn parts(expression: &str, needle: &str) -> Option<(String, String)> {
        let source = format!("async fn f() {{\n{expression};\n}}\n");
        let before = &source[..source.rfind(needle)?];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next()?.chars().count() + 1;
        let place = (line.try_into().ok()?, column.try_into().ok()?);
        let call = calls(&source, &BTreeSet::from([place])).remove(&place)?;
        let plain = |text: &str| text.replace(' ', "");
        Some((plain(&call.receiver), plain(&call.text)))
    }

    #[test]
    fn a_call_has_its_receiver_and_its_arguments() {
        for (text, needle, receiver, call) in [
            (
                "return b[0] /* x */ .unwrap() + 1",
                ".unwrap",
                "b[0]",
                ".unwrap()",
            ),
            (
                "1 + a.await.cast::<fn() -> u8>()?.unwrap(/* x */).len()",
                ".unwrap",
                "a.await.cast::<fn()->u8>()?",
                ".unwrap()",
            ),
            (
                "let x = match y { _ => z }\n.f(r#\"\"}]\"#,\n)",
                ".f",
                "matchy{_=>z}",
                ".f(r#\"\"}]\"#)",
            ),
            (
                "std::array::from_fn::<_, { 1 << 3 }, _>(|i| i * 2).len()",
                "std",
                "",
                "std::array::from_fn::<_,{1<<3},_>(|i|i*2)",
            ),
            // The arguments of a macro are code too, also of a nested one.
            ("g!(\"é\", x = vec![a.f(1); b.f(2)])", ".f", "b", ".f(2)"),
            ("return env!(\"A\")", "env!", "", "env!(\"A\")"),
            // A macro can have a syntax of its own.
            ("g!(=> a.f(1) =>)", ".f", "", ""),
        ] {
            let expected = (!call.is_empty()).then(|| (receiver.to_owned(), call.to_owned()));
            assert_eq!(parts(text, needle), expected, "{text}");
        }
    }
}
