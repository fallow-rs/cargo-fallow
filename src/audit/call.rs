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

/// The findings of one source text, by the offset of the finding.
type Offsets = BTreeMap<usize, Place>;

#[derive(Default)]
struct Found {
    calls: BTreeMap<Place, Call>,
    /// The arguments of each macro that has a finding.
    macros: BTreeMap<usize, Arguments>,
}

/// The arguments of a macro.
struct Arguments {
    text: String,
    /// The place of the first comma in `text`.
    comma: Option<usize>,
    offsets: Offsets,
}

/// The code around the arguments of a macro that makes them Rust code: as the
/// arguments of a function, or as statements.
const WRAPPERS: [(&str, &str); 2] = [("fn f(){g(", ")}"), ("fn f(){", "}")];

/// The call at each place of a Rust file. A file that does not parse has none,
/// and neither has a macro with a syntax of its own.
pub(super) fn calls(source: &str, places: &BTreeSet<Place>) -> BTreeMap<Place, Call> {
    let parsed = with_parsed(source, Edition::CURRENT, |file, text| {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        let offset = |(line, column): Place| {
            let start = *starts.get(usize::try_from(line).ok()?.checked_sub(1)?)?;
            let skipped = usize::try_from(column).ok()?.checked_sub(1)?;
            let (index, _) = text[start..].char_indices().nth(skipped)?;
            Some(start + index)
        };
        let offsets: Offsets = places
            .iter()
            .filter_map(|place| Some((offset(*place)?, *place)))
            .collect();
        let functions: BTreeMap<Place, String> = offsets
            .iter()
            .filter_map(|(offset, place)| Some((*place, function(file.syntax(), *offset)?)))
            .collect();
        (functions, find(file.syntax(), &offsets))
    });
    let Ok((mut functions, found)) = parsed else {
        return BTreeMap::new();
    };
    let mut calls = found.calls;
    // A macro can have macros in its arguments.
    let mut macros: Vec<Arguments> = found.macros.into_values().collect();
    while let Some(arguments) = macros.pop() {
        let found = read(&arguments).unwrap_or_default();
        calls.extend(found.calls);
        macros.extend(found.macros.into_values());
    }
    for (place, call) in &mut calls {
        call.function = functions.remove(place).unwrap_or_default();
    }
    calls
}

/// Reads the arguments of one macro, with one parse for all its findings.
fn read(arguments: &Arguments) -> Option<Found> {
    let parse = |before: &str, source: &str, after: &str| {
        let text = format!("{before}{source}{after}");
        let offsets = arguments
            .offsets
            .iter()
            .map(|(offset, place)| (before.len() + offset, *place))
            .collect();
        with_parsed(&text, Edition::CURRENT, |file, _| {
            find(file.syntax(), &offsets)
        })
        .ok()
    };
    let source = &arguments.text;
    WRAPPERS
        .iter()
        .find_map(|(before, after)| parse(before, source, after))
        .or_else(|| {
            // `matches!(value, pattern if guard)` is an arm of a `match`. The
            // brace has the width of the comma, so each offset stays the same.
            let mut source = source.clone();
            let comma = arguments.comma?;
            source.replace_range(comma..=comma, "{");
            parse("fn f(){match ", &source, "=>{}}}")
        })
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

/// The call at each offset, or the macro that has the offset in its arguments.
fn find(root: &SyntaxNode, offsets: &Offsets) -> Found {
    let mut found = Found::default();
    for (&offset, &place) in offsets {
        let token = TextSize::try_from(offset)
            .ok()
            .and_then(|at| root.token_at_offset(at).right_biased());
        let Some(token) = token else { continue };
        let trees = token.parent_ancestors();
        let tree = trees.filter(|node| node.kind() == SyntaxKind::TOKEN_TREE);
        if let Some(tree) = tree.last() {
            let start = usize::from(tree.text_range().start()) + 1;
            let arguments = found.macros.entry(start).or_insert_with(|| {
                let text = tree.text().to_string();
                let inner = text.get(1..text.len().saturating_sub(1));
                let mut tokens = tree.children_with_tokens();
                let comma = tokens.find(|token| token.kind() == SyntaxKind::COMMA);
                Arguments {
                    text: inner.unwrap_or_default().to_owned(),
                    comma: comma.map(|comma| usize::from(comma.text_range().start()) - start),
                    offsets: Offsets::new(),
                }
            });
            if let Some(offset) = offset.checked_sub(start) {
                arguments.offsets.insert(offset, place);
            }
        } else if let Some(call) = call(&token) {
            found.calls.insert(place, call);
        }
    }
    found
}

/// The call that starts at `token`, with no function name.
fn call(token: &SyntaxToken) -> Option<Call> {
    let at = token.text_range().start();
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
    Some(Call {
        receiver: join(before),
        text: join(after),
        function: String::new(),
    })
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
            (
                "matches!(g(\"é\", 1), Some(x) if x < b.unwrap())",
                ".unwrap",
                "b",
                ".unwrap()",
            ),
            // A macro can have a syntax of its own.
            ("g!(=> a.f(1) =>)", ".f", "", ""),
        ] {
            let expected = (!call.is_empty()).then(|| (receiver.to_owned(), call.to_owned()));
            assert_eq!(parts(text, needle), expected, "{text}");
        }
    }
}
