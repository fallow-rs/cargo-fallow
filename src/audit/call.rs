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
    /// The places in `text` of the commas that can end the first argument. With
    /// a guard, a comma before the end is in `<...>`. Without one, only the
    /// first comma is here, so a macro with a syntax of its own costs one parse.
    commas: Vec<usize>,
    /// The place of a comma after the last argument.
    trailing: Option<usize>,
    offsets: Offsets,
}

/// The code around the arguments of a macro that makes them Rust code: as the
/// arguments of a function, or as statements.
const WRAPPERS: [(&str, &str); 2] = [("fn f(){g(", ")}"), ("fn f(){", "}")];

/// The most commas of one macro that [`read`] tries as the end of the first
/// argument. Each one costs a parse.
const MAX_FIRST_COMMAS: usize = 8;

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
    // The code around the arguments, and the comma that it replaces.
    let parse = |before: &str, comma: Option<(usize, &str)>, after: &str| {
        let mut source = arguments.text.clone();
        if let Some(trailing) = arguments.trailing.filter(|_| comma.is_some()) {
            source.replace_range(trailing..=trailing, " ");
        }
        if let Some((at, with)) = comma {
            source.replace_range(at..=at, with);
        }
        let text = format!("{before}{source}{after}");
        let moved = |offset: usize| match comma {
            Some((at, with)) if offset > at => offset + with.len() - 1,
            _ => offset,
        };
        let offsets = arguments
            .offsets
            .iter()
            .map(|(offset, place)| (before.len() + moved(*offset), *place))
            .collect();
        with_parsed(&text, Edition::CURRENT, |file, _| {
            find(file.syntax(), &offsets)
        })
        .ok()
    };
    WRAPPERS
        .iter()
        .find_map(|(before, after)| parse(before, None, after))
        .or_else(|| {
            // `matches!(value, pattern if guard)` is an arm of a `match`. The
            // value is in parentheses, because it can be a struct literal.
            let mut commas = arguments.commas.iter();
            commas.find_map(|&comma| parse("fn f(){match (", Some((comma, "){")), "=>{}}}"))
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
                let mut commas = Vec::new();
                let mut trailing = None;
                let mut guard = None;
                let last = tree.last_token();
                for element in tree.children_with_tokens() {
                    if element.kind() == SyntaxKind::COMMA {
                        trailing = Some(usize::from(element.text_range().start()) - start);
                        commas.extend(trailing);
                    } else if !element.kind().is_trivia() && element.as_token() != last.as_ref() {
                        trailing = None;
                        if element.kind() == SyntaxKind::IF_KW {
                            guard = Some(commas.len());
                        }
                    }
                }
                commas.retain(|comma| Some(*comma) != trailing);
                commas.truncate(guard.unwrap_or(1).clamp(1, MAX_FIRST_COMMAS));
                Arguments {
                    text: inner.unwrap_or_default().to_owned(),
                    commas,
                    trailing,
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
            (
                "matches!(g::<u8, u16>(), Some(x) if b.unwrap() > x, /* y */)",
                ".unwrap",
                "b",
                ".unwrap()",
            ),
            (
                "matches!(L { size: 1 }, L { size } if b.unwrap() > size)",
                ".unwrap",
                "b",
                ".unwrap()",
            ),
            // The `if` of the value is not a guard.
            (
                "matches!(if b.unwrap() > x { a } else { c }, Some(ref x))",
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
