//! The call at the place of a finding, to tell two calls of one rule apart.
//!
//! The id of a finding on a call uses [`Call::function`] and [`Call::key`], so
//! code above the call, a line move and a new format do not change the id.

use std::collections::{BTreeMap, BTreeSet};

use ra_ap_syntax::ast::{self, AstNode as _, AstToken as _};
use ra_ap_syntax::{
    Direction, Edition, NodeOrToken, SyntaxKind, SyntaxNode, SyntaxToken, TextSize, WalkEvent,
};

use crate::attrs::item_path;
use crate::finding::Call;
use crate::parse::with_parsed;

/// The place of a finding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    /// The line, from 1.
    pub line: u32,
    /// The column, from 1.
    pub column: u32,
    /// The name that the call has on the line, for a finding that knows only the
    /// line.
    pub name: Option<String>,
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

/// The most elements on each side of a token that [`statement_key`] reads.
const MAX_STATEMENT: usize = 64;

/// The most commas of one macro that [`read`] tries as the end of the first
/// argument. Each one costs a parse.
const MAX_FIRST_COMMAS: usize = 8;

/// The call at each place of a Rust file. A file that does not parse has none.
/// A finding in a macro with a syntax of its own has only its function and the
/// tokens around it, and a finding in a comment only its function and its line.
pub fn calls(source: &str, places: &BTreeSet<Place>) -> BTreeMap<Place, Call> {
    let parsed = with_parsed(source, Edition::CURRENT, |file, text| {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        let line_at = |line: u32| {
            let start = *starts.get(usize::try_from(line).ok()?.checked_sub(1)?)?;
            Some((start, text[start..].lines().next().unwrap_or_default()))
        };
        let offset = |place: &Place| {
            let (start, line) = line_at(place.line)?;
            if let Some(name) = &place.name {
                return Some(start + word(line, name)?);
            }
            let skipped = usize::try_from(place.column).ok()?.checked_sub(1)?;
            let (index, _) = line.char_indices().nth(skipped)?;
            Some(start + index)
        };
        let offsets: Offsets = places
            .iter()
            .filter_map(|place| Some((offset(place)?, place.clone())))
            .collect();
        let lines: BTreeMap<Place, Call> = places
            .iter()
            .filter_map(|place| {
                let (start, line) = line_at(place.line)?;
                let indent = line.len() - line.trim_start().len();
                let at = offset(place).unwrap_or(start + indent);
                let token = TextSize::try_from(at)
                    .ok()
                    .and_then(|at| file.syntax().token_at_offset(at).right_biased());
                let line_key = || line.split_whitespace().collect::<Vec<_>>().join(" ");
                let call = Call {
                    function: token
                        .as_ref()
                        .and_then(SyntaxToken::parent)
                        .map_or_default(|node| item_path(&node)),
                    key: token
                        .as_ref()
                        .and_then(statement_key)
                        .unwrap_or_else(line_key),
                    ..Call::default()
                };
                Some((place.clone(), call))
            })
            .collect();
        (lines, find(file.syntax(), &offsets))
    });
    let Ok((mut calls, found)) = parsed else {
        return BTreeMap::new();
    };
    let mut known = found.calls;
    // A macro can have macros in its arguments.
    let mut macros: Vec<Arguments> = found.macros.into_values().collect();
    while let Some(arguments) = macros.pop() {
        let found = read(&arguments).unwrap_or_default();
        known.extend(found.calls);
        macros.extend(found.macros.into_values());
    }
    for (place, call) in known {
        if let Some(found) = calls.get_mut(&place) {
            let function = std::mem::take(&mut found.function);
            *found = Call { function, ..call };
        }
    }
    calls
}

/// The offset of `name` in a line, as a whole word.
fn word(line: &str, name: &str) -> Option<usize> {
    let is_part = |c: char| c == '_' || c.is_alphanumeric();
    line.match_indices(name)
        .map(|(at, _)| at)
        .find(|&at| !line[..at].ends_with(is_part) && !line[at + name.len()..].starts_with(is_part))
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
            .map(|(offset, place)| (before.len() + moved(*offset), place.clone()))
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

/// The call at each offset, or the macro that has the offset in its arguments.
fn find(root: &SyntaxNode, offsets: &Offsets) -> Found {
    let mut found = Found::default();
    for (&offset, place) in offsets {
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
                arguments.offsets.insert(offset, place.clone());
            }
        } else if let Some(call) = call(&token) {
            found.calls.insert(place.clone(), call);
        }
    }
    found
}

/// The call that starts at `token`, with no function name.
fn call(token: &SyntaxToken) -> Option<Call> {
    let at = token.text_range().start();
    let node = call_node(token)?;
    let tokens: Vec<SyntaxToken> = node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let (before, after) =
        tokens.split_at(tokens.partition_point(|token| token.text_range().start() < at));
    Some(Call {
        receiver: join(before),
        text: join(after),
        function: String::new(),
        key: key(&node),
    })
}

/// The whole path, call or other smallest node around `token`. A comment has
/// none.
fn call_node(token: &SyntaxToken) -> Option<SyntaxNode> {
    if token.kind().is_trivia() {
        return None;
    }
    let mut node = token.parent()?;
    while let Some(parent) = node.parent().filter(|parent| extends(&node, parent)) {
        node = parent;
    }
    Some(node)
}

/// The [`Call::key`] of the call at `offset`, with an empty text for each string,
/// because a string can hold a secret. The arguments of a macro have no key.
pub fn key_without_strings(root: &SyntaxNode, offset: TextSize) -> String {
    let token = root.token_at_offset(offset).right_biased();
    token
        .and_then(|token| call_node(&token))
        .filter(|node| node.kind() != SyntaxKind::TOKEN_TREE)
        .map_or_default(|node| {
            let tokens = key_tokens(&node);
            join_with(&tokens, |token| {
                if ast::AnyString::can_cast(token.kind()) {
                    "\"\""
                } else {
                    token.text()
                }
            })
        })
}

/// The tokens of a node without the code in braces and without the bodies of
/// closures. An edit of such code does not make another call.
pub fn key(node: &SyntaxNode) -> String {
    join(&key_tokens(node))
}

/// The key of a token in the arguments of a macro that do not parse as code:
/// the tokens between two separators, without the code in braces.
fn statement_key(token: &SyntaxToken) -> Option<String> {
    let in_macro = token.parent()?.kind() == SyntaxKind::TOKEN_TREE;
    if token.kind().is_trivia() || !in_macro {
        return None;
    }
    let side = |direction| {
        token
            .siblings_with_tokens(direction)
            .skip(1)
            .take(MAX_STATEMENT)
            .take_while(|element| !is_separator(element.kind()))
    };
    let mut elements: Vec<_> = side(Direction::Prev).collect();
    elements.reverse();
    elements.push(NodeOrToken::Token(token.clone()));
    elements.extend(side(Direction::Next));
    let tokens: Vec<SyntaxToken> = elements
        .into_iter()
        .flat_map(|element| match element {
            NodeOrToken::Node(node) if is_body(&node) => Vec::new(),
            NodeOrToken::Node(node) => key_tokens(&node),
            NodeOrToken::Token(token) if token.kind().is_trivia() => Vec::new(),
            NodeOrToken::Token(token) => vec![token],
        })
        .collect();
    Some(join(&tokens))
}

/// True for a token that starts or ends a statement or an argument in a macro.
fn is_separator(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::COMMA
            | SyntaxKind::SEMICOLON
            | SyntaxKind::L_CURLY
            | SyntaxKind::R_CURLY
            | SyntaxKind::L_PAREN
            | SyntaxKind::R_PAREN
            | SyntaxKind::L_BRACK
            | SyntaxKind::R_BRACK
    )
}

fn key_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    let mut tokens = Vec::new();
    let mut walk = node.preorder_with_tokens();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Token(token)) if !token.kind().is_trivia() => {
                tokens.push(token);
            }
            // The call itself can be the whole body of a closure.
            WalkEvent::Enter(NodeOrToken::Node(inner)) if inner != *node && is_body(&inner) => {
                walk.skip_subtree();
            }
            _ => {}
        }
    }
    tokens
}

/// True for a node in braces and for the body of a closure.
fn is_body(node: &SyntaxNode) -> bool {
    let is_closure = |parent: SyntaxNode| parent.kind() == SyntaxKind::CLOSURE_EXPR;
    node.first_token()
        .is_some_and(|token| token.kind() == SyntaxKind::L_CURLY)
        || (ast::Expr::can_cast(node.kind()) && node.parent().is_some_and(is_closure))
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
    join_with(tokens, SyntaxToken::text)
}

fn join_with(tokens: &[SyntaxToken], text: impl Fn(&SyntaxToken) -> &str) -> String {
    let mut joined = String::new();
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1).map(SyntaxToken::kind);
        let trailing = token.kind() == SyntaxKind::COMMA
            && matches!(
                next,
                Some(
                    SyntaxKind::R_PAREN
                        | SyntaxKind::R_BRACK
                        | SyntaxKind::R_CURLY
                        | SyntaxKind::R_ANGLE
                )
            );
        if !trailing {
            joined.push_str(text(token));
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
        let place = place(&source, source.rfind(needle)?)?;
        let call = calls(&source, &BTreeSet::from([place.clone()])).remove(&place)?;
        let plain = |text: &str| text.replace(' ', "");
        Some((plain(&call.receiver), plain(&call.text)))
    }

    /// The key of the first `g!` of a source text.
    fn key_of(source: &str) -> Option<String> {
        let place = place(source, source.find("g!")?)?;
        let call = calls(source, &BTreeSet::from([place.clone()])).remove(&place)?;
        Some(call.key)
    }

    fn place(source: &str, at: usize) -> Option<Place> {
        let before = &source[..at];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next()?.chars().count() + 1;
        Some(Place {
            line: line.try_into().ok()?,
            column: column.try_into().ok()?,
            name: None,
        })
    }

    #[test]
    fn a_call_in_a_closure_has_the_same_key_with_and_without_braces() {
        assert_eq!(
            key_of("fn f() { h(|| g!(1)); }"),
            Some("g ! ( 1 ) ".to_owned())
        );
        assert_eq!(
            key_of("fn f() { h(|| { g!(1) }); }"),
            Some("g ! ( 1 ) ".to_owned())
        );
    }

    #[test]
    fn a_call_in_a_macro_that_is_no_code_has_a_key_without_format() {
        let key = Some("let x = g ! ( $ a , b ) ");
        let one = "macro_rules! m { ($a:expr) => { h($a); let x = g!($a, b); i() }; }";
        let more =
            "macro_rules! m {\n($a:expr) => {\nh($a);\nlet x =\ng!(\n$a,\nb,\n);\ni()\n};\n}";
        assert_eq!(key_of(one).as_deref(), key);
        assert_eq!(key_of(more).as_deref(), key);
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
            let expected = Some((receiver.to_owned(), call.to_owned()));
            assert_eq!(parts(text, needle), expected, "{text}");
        }
    }
}
