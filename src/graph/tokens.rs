//! Names in token streams: macro calls, `macro_rules!` bodies, attributes and
//! code blocks in documentation.
//!
//! The parser keeps these as tokens, not as paths. This module finds each
//! chain `a::b::c` and each single name in the tokens. The graph gives credit
//! to each of them, because the syntax cannot show what the tokens become.

use ra_ap_parser::{LexedStr, SyntaxKind};
use ra_ap_syntax::{
    AstNode, NodeOrToken, SyntaxNode, SyntaxToken, T,
    ast::{self, AstToken},
};
use rustc_hash::FxHashMap;

use crate::parse::{Edition, with_parsed};

/// True when the tokens have `mod #name`, a module with the name of a variable.
pub fn writes_named_module(tree: &SyntaxNode) -> bool {
    let mut last = SyntaxKind::WHITESPACE;
    tree.descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .map(|token| token.kind())
        .filter(|kind| !kind.is_trivia())
        .any(|kind| {
            std::mem::replace(&mut last, kind) == SyntaxKind::MOD_KW && kind == SyntaxKind::POUND
        })
}

/// True when macro tokens can write a `pub` item: they hold the `pub`
/// keyword or a `$name:vis` fragment.
pub fn writes_pub(tree: &SyntaxNode) -> bool {
    let mut after_colon = false;
    for token in tree
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
    {
        match token.kind() {
            SyntaxKind::PUB_KW => return true,
            SyntaxKind::COLON => after_colon = true,
            SyntaxKind::IDENT if after_colon && token.text() == "vis" => return true,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT => {}
            _ => after_colon = false,
        }
    }
    false
}

/// True when macro tokens contain `pub use`.
pub fn writes_pub_use(tree: &SyntaxNode) -> bool {
    let mut after_pub = false;
    for token in tree
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
    {
        match token.kind() {
            SyntaxKind::PUB_KW => after_pub = true,
            SyntaxKind::USE_KW if after_pub => return true,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT => {}
            _ => after_pub = false,
        }
    }
    false
}

/// The value of a token tree with one string literal and an optional trailing
/// comma, for example `("inc.rs")`, `("inc.rs",)` or `{"inc.rs"}`.
pub fn single_string(tree: &ast::TokenTree) -> Option<String> {
    let mut tokens = tree
        .syntax()
        .children_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| {
            !token.kind().is_trivia()
                && !matches!(
                    token.kind(),
                    SyntaxKind::L_PAREN
                        | SyntaxKind::R_PAREN
                        | SyntaxKind::L_CURLY
                        | SyntaxKind::R_CURLY
                        | SyntaxKind::L_BRACK
                        | SyntaxKind::R_BRACK
                )
        });
    let token = tokens.next()?;
    let trailing = tokens.next();
    let valid_end = trailing.is_none()
        || (trailing.is_some_and(|tok| tok.kind() == SyntaxKind::COMMA) && tokens.next().is_none());
    if !valid_end || tree.syntax().children().next().is_some() {
        return None;
    }
    let literal = ast::String::cast(token)?;
    let value = literal.value().ok()?.into_owned();
    Some(value)
}

/// A name or a path that a token stream contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenPath {
    /// The segments. A `$crate` segment becomes `crate`.
    pub segments: Vec<String>,
    /// True when the chain starts with `::`.
    pub global: bool,
    /// True for a single name that can be a field or a method. The name is
    /// after `.`, or before `:`, `,` or `}` as in a struct expression. It can
    /// also be after `::` when the tokens do not name the head of the path,
    /// as in `<$t>::name`.
    pub member: bool,
    /// For a field name in a struct expression `Path { field: .. }`, the path
    /// of the struct.
    pub record: Option<Vec<String>>,
    /// True for the path of a struct expression with a base, as in
    /// `Path { field, ..base }`. The base needs each field of the struct.
    pub spread: bool,
    /// True for a chain after `#`. In `quote!` tokens, `#name` is a variable
    /// of the code that builds the tokens, not a name in the output.
    pub interpolated: bool,
    /// True for a chain in the tokens of a nested call of an output macro,
    /// for example `quote! { .. }` in the tokens of `vec![..]`.
    pub quoted: bool,
    /// True for a name that the tokens define and do not use: the name after
    /// `fn`, `struct`, `enum`, `trait`, `type`, `const`, `static` or `mod`, a
    /// parameter, a field declaration or a variant declaration.
    pub defined: bool,
    /// True for a member name before `(`: a method call `.name(..)` or a
    /// call `<$t>::name(..)`.
    pub call: bool,
    /// True for a single name in a `::{..}` group, as in `use a::{b, c}`.
    /// The name is no field and no method.
    pub grouped: bool,
}

/// The macros whose tokens are the output of a proc-macro. The output goes
/// into the crate that calls the proc-macro.
pub const OUTPUT_MACROS: &[&str] = &[
    "quote",
    "quote_spanned",
    "parse_quote",
    "parse_quote_spanned",
];

/// A keyword before the name of an item that the tokens define.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keyword {
    Fn,
    Struct,
    Enum,
    /// `trait`, `type`, `const`, `static` or `mod`.
    Item,
    Mut,
}

/// A token with only the facts that the scan needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    Ident(&'a str),
    Colon,
    Dollar,
    Pound,
    Bang,
    Semi,
    Star,
    Minus,
    Lt,
    Gt,
    Keyword(Keyword),
    Dot,
    Comma,
    OpenBrace,
    CloseBrace,
    OpenParen,
    Open,
    Close,
    Other,
}

/// The paths and names in the tokens below `node`.
pub fn paths_in_tree(node: &SyntaxNode) -> Vec<TokenPath> {
    let tokens: Vec<_> = node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .collect();
    let mut pieces = Vec::with_capacity(tokens.len());
    for token in &tokens {
        if !token.kind().is_trivia() {
            push_pieces(token.kind(), token.text(), &mut pieces);
        }
    }
    let mut paths = chains(&pieces);
    for token in &tokens {
        if token.kind() == SyntaxKind::STRING {
            paths.extend(path_in_string(token.text()));
            if let Some(value) = string_value(token) {
                paths.extend(captures_in_string(&value));
            }
        }
    }
    paths
}

/// The paths in the strings of an attribute that hold a type, bounds or an
/// expression, as in `#[schemars(with = "Vec<a::B>")]` and
/// `#[builder(default = "Self::size()")]`. A string with only a path or a name
/// is in [`paths_in_tree`].
pub fn paths_in_attribute_strings(node: &SyntaxNode, edition: Edition) -> Vec<TokenPath> {
    node.descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| token.kind() == SyntaxKind::STRING)
        .filter_map(|token| string_value(&token))
        .filter(|text| is_code(text, edition))
        .flat_map(|text| paths_in_code(&text, edition))
        .collect()
}

/// True for a text that parses as a type, as the bounds of a `where` clause or as
/// an expression. A sentence does not parse.
fn is_code(text: &str, edition: Edition) -> bool {
    // Most strings of attributes are names or sentences, and need no parser.
    text.contains(['<', ':', '('])
        && may_name_items(text)
        && [
            format!("type T = {text};"),
            format!("fn f() where {} {{}}", where_bounds(text)),
            format!("const C: () = {text};"),
        ]
        .iter()
        .any(|code| with_parsed(code, edition, |_, _| ()).is_ok())
}

/// The bounds of a `where` clause, without the keyword when the text has it.
fn where_bounds(text: &str) -> &str {
    text.trim_start()
        .strip_prefix("where")
        .filter(|bounds| bounds.starts_with(char::is_whitespace))
        .unwrap_or(text)
}

/// True for a text that has a name and is no sentence. A sentence has two names in
/// a row, which only the tokens of a macro call can have in code. `dyn` is a name to
/// the lexer of edition 2015, but `Box<dyn a::B>` is a type there too, so the words
/// of edition 2018 count.
fn may_name_items(text: &str) -> bool {
    let lexed = LexedStr::new(Edition::Edition2018, text);
    let kinds: Vec<SyntaxKind> = (0..lexed.len())
        .map(|index| lexed.kind(index))
        .filter(|kind| !kind.is_trivia())
        .collect();
    let sentence = !text.contains('!')
        && kinds
            .windows(2)
            .any(|pair| pair == [SyntaxKind::IDENT, SyntaxKind::IDENT]);
    kinds.contains(&SyntaxKind::IDENT) && !sentence
}

/// The paths and names in a code block of documentation.
pub fn paths_in_code(code: &str, edition: Edition) -> Vec<TokenPath> {
    let lexed = LexedStr::new(edition, code);
    let mut pieces = Vec::with_capacity(lexed.len());
    for index in 0..lexed.len() {
        if !lexed.kind(index).is_trivia() {
            push_pieces(lexed.kind(index), lexed.text(index), &mut pieces);
        }
    }
    chains(&pieces)
}

/// Appends the pieces of one token. A `::` token gives two colons, so the scan
/// sees the same input from the lexer and from the parser.
fn push_pieces<'a>(kind: SyntaxKind, text: &'a str, out: &mut Vec<Piece<'a>>) {
    if kind == T![::] {
        out.push(Piece::Colon);
        out.push(Piece::Colon);
    } else {
        out.push(piece(kind, text));
    }
}

fn piece(kind: SyntaxKind, text: &str) -> Piece<'_> {
    match kind {
        SyntaxKind::IDENT => Piece::Ident(text.strip_prefix("r#").unwrap_or(text)),
        T![crate] => Piece::Ident("crate"),
        T![self] => Piece::Ident("self"),
        T![super] => Piece::Ident("super"),
        T![Self] => Piece::Ident("Self"),
        T![fn] => Piece::Keyword(Keyword::Fn),
        T![struct] => Piece::Keyword(Keyword::Struct),
        T![enum] => Piece::Keyword(Keyword::Enum),
        T![trait] | T![type] | T![const] | T![static] | T![mod] => Piece::Keyword(Keyword::Item),
        T![mut] => Piece::Keyword(Keyword::Mut),
        _ => punctuation(kind),
    }
}

/// The piece of a punctuation token, or [`Piece::Other`].
fn punctuation(kind: SyntaxKind) -> Piece<'static> {
    match kind {
        T![:] => Piece::Colon,
        T![$] => Piece::Dollar,
        T![#] => Piece::Pound,
        T![!] => Piece::Bang,
        T![;] => Piece::Semi,
        T![*] => Piece::Star,
        T![-] => Piece::Minus,
        T![<] => Piece::Lt,
        T![>] => Piece::Gt,
        T![.] => Piece::Dot,
        T![,] => Piece::Comma,
        T!['{'] => Piece::OpenBrace,
        T!['}'] => Piece::CloseBrace,
        T!['('] => Piece::OpenParen,
        T!['['] => Piece::Open,
        T![')'] | T![']'] => Piece::Close,
        _ => Piece::Other,
    }
}

/// Finds the chains of names joined by `::`. A `$name` is a macro variable and
/// does not count, but `$crate` does.
fn chains(pieces: &[Piece<'_>]) -> Vec<TokenPath> {
    let mut records: FxHashMap<usize, Vec<String>> = FxHashMap::default();
    let quoted = quoted_pieces(pieces);
    let defined = defined_pieces(pieces);
    let grouped = grouped_pieces(pieces);
    let mut joined = vec![false; pieces.len()];
    let mut paths = Vec::new();
    let mut index = 0;
    while index < pieces.len() {
        index = match chain_start(pieces, index).filter(|_| !joined[index]) {
            Some(first) => {
                let next = push_chain(pieces, index, first, &mut records, &mut joined, &mut paths);
                if let Some(path) = paths.last_mut() {
                    path.quoted = quoted[index];
                    path.defined = defined[index] && path.segments.len() == 1;
                    path.grouped = grouped[index] && path.segments.len() == 1;
                }
                next
            }
            None => index + 1,
        };
    }
    paths.extend(format_calls(pieces));
    paths
}

/// The method that `write!` and `writeln!` call on their first argument. The
/// method can be an inherent one, so no trait keeps it alive.
pub const WRITE_METHOD: &str = "write_fmt";

/// True for the name of a macro that calls [`WRITE_METHOD`].
pub fn calls_write_fmt(name: &str) -> bool {
    matches!(name, "write" | "writeln")
}

/// A use of [`WRITE_METHOD`] when the tokens have a macro that calls it.
fn format_calls(pieces: &[Piece<'_>]) -> Option<TokenPath> {
    let called = pieces
        .windows(2)
        .any(|pair| matches!(pair, [Piece::Ident(name), Piece::Bang] if calls_write_fmt(name)));
    called.then(|| TokenPath {
        member: true,
        ..name_path(vec![WRITE_METHOD.to_owned()])
    })
}

/// For each piece, true when it is in the tokens of a call of an output
/// macro: a name of [`OUTPUT_MACROS`], then `!` and a group.
fn quoted_pieces(pieces: &[Piece<'_>]) -> Vec<bool> {
    let mut quoted = vec![false; pieces.len()];
    for index in 0..pieces.len() {
        let call = matches!(pieces[index], Piece::Ident(name) if OUTPUT_MACROS.contains(&name))
            && pieces.get(index + 1) == Some(&Piece::Bang)
            && matches!(
                pieces.get(index + 2),
                Some(Piece::Open | Piece::OpenParen | Piece::OpenBrace)
            );
        if !call {
            continue;
        }
        let mut depth = 0_u32;
        for (offset, piece) in pieces.iter().enumerate().skip(index + 2) {
            match piece {
                Piece::Open | Piece::OpenParen | Piece::OpenBrace => depth += 1,
                Piece::Close | Piece::CloseBrace => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                break;
            }
            quoted[offset] = true;
        }
    }
    quoted
}

/// For each piece, true when the innermost group around it is a `::{..}`
/// group of a path.
fn grouped_pieces(pieces: &[Piece<'_>]) -> Vec<bool> {
    let mut grouped = vec![false; pieces.len()];
    let mut stack: Vec<bool> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::OpenBrace => stack.push(
                index >= 2
                    && pieces[index - 1] == Piece::Colon
                    && pieces[index - 2] == Piece::Colon,
            ),
            Piece::Open | Piece::OpenParen => stack.push(false),
            Piece::CloseBrace | Piece::Close => {
                stack.pop();
            }
            _ => grouped[index] = stack.last() == Some(&true),
        }
    }
    grouped
}

/// For each piece, true when it is a name that the tokens define. The scan
/// marks the name after an item keyword. It also marks the parameters of a
/// function, the fields of a struct and the variants and fields of an enum.
fn defined_pieces(pieces: &[Piece<'_>]) -> Vec<bool> {
    let mut defined = vec![false; pieces.len()];
    let opaque = opaque_pieces(pieces);
    for index in 0..pieces.len() {
        let Some((keyword, after_name)) = item_name(pieces, &opaque, index, &mut defined) else {
            continue;
        };
        let Some((open, body)) = item_body(pieces, after_name, keyword) else {
            continue;
        };
        for (inner, depth, opener) in group_names(pieces, open) {
            defined[inner] |= defines_part(pieces, body, inner, depth, opener);
        }
    }
    defined
}

/// For an item keyword at `index`, marks the name of the item and returns the
/// keyword and the index after the name.
fn item_name(
    pieces: &[Piece<'_>],
    opaque: &[bool],
    index: usize,
    defined: &mut [bool],
) -> Option<(Keyword, usize)> {
    let Piece::Keyword(keyword) = pieces[index] else {
        return None;
    };
    // In `*const T`, the name after `const` is a type, not a definition.
    // The tokens of a nested macro call can mean anything.
    if keyword == Keyword::Mut || opaque[index] || (index > 0 && pieces[index - 1] == Piece::Star) {
        return None;
    }
    let mut name = index + 1;
    if pieces.get(name) == Some(&Piece::Keyword(Keyword::Mut)) {
        name += 1;
    }
    match pieces.get(name) {
        Some(Piece::Ident(_)) => {
            defined[name] = true;
            Some((keyword, name + 1))
        }
        // In `fn #name(..)`, the name is a variable of the code that builds
        // the tokens, but the item still defines its parts.
        Some(Piece::Pound) if matches!(pieces.get(name + 1), Some(Piece::Ident(_))) => {
            Some((keyword, name + 2))
        }
        _ => None,
    }
}

/// True when the name at `inner`, in a group of the body of an item, is a
/// part that the item defines: a parameter, a field or a variant.
fn defines_part(
    pieces: &[Piece<'_>],
    body: Keyword,
    inner: usize,
    depth: u32,
    opener: usize,
) -> bool {
    let field = single_colon_after(pieces, inner);
    match body {
        // An upper case parameter can be a constant pattern, a use.
        Keyword::Fn => depth == 1 && field && !starts_upper_name(pieces[inner]),
        Keyword::Struct => depth == 1 && field,
        Keyword::Enum if depth == 1 => variant_position(pieces, inner),
        // The fields of a variant, not of a struct expression in a
        // discriminant: the `{` follows the name of a variant.
        Keyword::Enum => depth == 2 && field && variant_position(pieces, opener - 1),
        Keyword::Item | Keyword::Mut => false,
    }
}

/// True when the name at `index` is in the position of a variant name in an
/// enum body: after `{`, `,` or the `]` of an attribute.
fn variant_position(pieces: &[Piece<'_>], index: usize) -> bool {
    matches!(pieces[index], Piece::Ident(_))
        && index > 0
        && matches!(
            pieces[index - 1],
            Piece::OpenBrace | Piece::Comma | Piece::Close
        )
}

/// True for a name that starts with an upper case letter.
fn starts_upper_name(piece: Piece<'_>) -> bool {
    matches!(piece, Piece::Ident(name) if name.chars().next().is_some_and(char::is_uppercase))
}

/// For each piece, true when it is in the tokens of a nested macro call that
/// is not an output macro: `name!(..)`. Those tokens are not Rust code.
fn opaque_pieces(pieces: &[Piece<'_>]) -> Vec<bool> {
    let mut opaque = vec![false; pieces.len()];
    let mut stack: Vec<bool> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Open | Piece::OpenParen | Piece::OpenBrace => {
                let call = index >= 2
                    && pieces[index - 1] == Piece::Bang
                    && matches!(pieces[index - 2], Piece::Ident(name) if !OUTPUT_MACROS.contains(&name));
                let outer = stack.last().copied().unwrap_or(false);
                stack.push(outer || call);
            }
            Piece::Close | Piece::CloseBrace => {
                stack.pop();
            }
            _ => opaque[index] = stack.last().copied().unwrap_or(false),
        }
    }
    opaque
}

/// The index of the group that holds the parts of an item, and the keyword
/// of the item: the parameters of a function, or the body of a struct or an
/// enum. The scan starts after the name and skips the generic parameters.
/// For a struct or an enum, it also skips a `(..)` group, for example the
/// `Fn(u8)` of a where clause.
fn item_body(pieces: &[Piece<'_>], start: usize, keyword: Keyword) -> Option<(usize, Keyword)> {
    let mut angle = 0_u32;
    let mut skipped = 0_u32;
    for (index, piece) in pieces.iter().enumerate().skip(start) {
        if skipped > 0 {
            match piece {
                Piece::Open | Piece::OpenParen | Piece::OpenBrace => skipped += 1,
                Piece::Close | Piece::CloseBrace => skipped -= 1,
                _ => {}
            }
            continue;
        }
        match piece {
            Piece::Lt => angle += 1,
            Piece::Gt => angle = angle.saturating_sub(1),
            Piece::Open | Piece::OpenParen if angle == 0 => {
                if keyword == Keyword::Fn {
                    return Some((index, keyword));
                }
                skipped = 1;
            }
            Piece::OpenBrace if angle == 0 => {
                return matches!(keyword, Keyword::Struct | Keyword::Enum)
                    .then_some((index, keyword));
            }
            Piece::Semi | Piece::CloseBrace | Piece::Close if angle == 0 => return None,
            _ => {}
        }
    }
    None
}

/// The names in the group that opens at `open`, each with its depth and the
/// index of the innermost group around it. The depth is one for a name
/// directly in the group. A nested group in `(..)` or `[..]` gives no names,
/// because it holds types or attributes, not fields. A name in generic
/// arguments `<..>` is a type, so it is also left out.
fn group_names(pieces: &[Piece<'_>], open: usize) -> Vec<(usize, u32, usize)> {
    let mut names = Vec::new();
    let mut stack: Vec<(bool, usize)> = Vec::new();
    let mut angle = 0_u32;
    for (index, piece) in pieces.iter().enumerate().skip(open) {
        match piece {
            Piece::OpenBrace => stack.push((true, index)),
            Piece::Open | Piece::OpenParen => stack.push((index == open, index)),
            Piece::CloseBrace | Piece::Close => {
                stack.pop();
                if stack.is_empty() {
                    break;
                }
            }
            Piece::Lt => angle += 1,
            Piece::Gt => angle = angle.saturating_sub(1),
            Piece::Ident(_) if angle == 0 && stack.iter().all(|&(named, _)| named) => {
                let depth = u32::try_from(stack.len()).unwrap_or(u32::MAX);
                let opener = stack.last().map_or(open, |&(_, opener)| opener);
                names.push((index, depth, opener));
            }
            _ => {}
        }
    }
    names
}

/// True when a single `:` follows the piece at `index`, not a `::`.
fn single_colon_after(pieces: &[Piece<'_>], index: usize) -> bool {
    pieces.get(index + 1) == Some(&Piece::Colon) && pieces.get(index + 2) != Some(&Piece::Colon)
}

/// True when the name at `index` follows `::` and the tokens do not name the
/// head of that path: a macro variable, as in `$t::name`, or a `>`, as in
/// `<$t>::name` and `<A as B>::name`. The name can then be an associated
/// function or a method of each type.
fn head_without_name(pieces: &[Piece<'_>], index: usize) -> bool {
    if index < 3 || pieces[index - 1] != Piece::Colon || pieces[index - 2] != Piece::Colon {
        return false;
    }
    match pieces[index - 3] {
        Piece::Gt => true,
        Piece::Ident(_) => index >= 4 && pieces[index - 4] == Piece::Dollar,
        _ => false,
    }
}

/// Adds the chain that starts with `first` at `index` to `paths`, and returns
/// the index where the scan goes on. A struct expression after the chain
/// records its field names in `records`.
fn push_chain(
    pieces: &[Piece<'_>],
    index: usize,
    first: &str,
    records: &mut FxHashMap<usize, Vec<String>>,
    joined: &mut [bool],
    paths: &mut Vec<TokenPath>,
) -> usize {
    let (segments, next, resume) = chain_segments(pieces, index, first, joined);
    let unnamed = segments.len() == 1 && head_without_name(pieces, index);
    let member = unnamed || chain_member(pieces, index, next, segments.len());
    let brace = turbofish_end(pieces, next).unwrap_or(next);
    let opens_record = pieces.get(brace) == Some(&Piece::OpenBrace) && starts_upper(&segments);
    if opens_record {
        for field in record_fields(pieces, brace) {
            records.insert(field, segments.clone());
        }
    }
    let record = records.remove(&index);
    paths.push(TokenPath {
        segments,
        global: chain_global(pieces, index),
        member: member && record.is_none(),
        record,
        spread: opens_record && has_spread(pieces, brace),
        interpolated: index > 0 && pieces[index - 1] == Piece::Pound,
        quoted: false,
        defined: false,
        call: member
            && (unnamed || (index > 0 && pieces[index - 1] == Piece::Dot))
            && pieces.get(next) == Some(&Piece::OpenParen),
        grouped: false,
    });
    resume
}

/// The first name of a chain at `index`: a name that does not follow `$`,
/// or `$crate`.
fn chain_start<'a>(pieces: &[Piece<'a>], index: usize) -> Option<&'a str> {
    let Piece::Ident(first) = pieces[index] else {
        return None;
    };
    let after_dollar = index > 0 && pieces[index - 1] == Piece::Dollar;
    (!after_dollar || first == "crate").then_some(first)
}

/// True when a `::` without a name before it comes before the chain at
/// `index`.
fn chain_global(pieces: &[Piece<'_>], index: usize) -> bool {
    index >= 2
        && pieces[index - 1] == Piece::Colon
        && pieces[index - 2] == Piece::Colon
        && !matches!(pieces.get(index.wrapping_sub(3)), Some(Piece::Ident(_)))
}

/// The most pieces of one turbofish that the scan reads. A longer turbofish
/// ends the chain.
const MAX_TURBOFISH: usize = 64;

/// The index of the piece after the turbofish `::<..>` that starts at
/// `start`, or `None` when no turbofish starts there. The scan counts each
/// `<` and each `>`, ignoring the `>` of `->` so a function pointer return
/// type does not end the turbofish early.
fn turbofish_end(pieces: &[Piece<'_>], start: usize) -> Option<usize> {
    let open = start + 2;
    let starts = pieces.get(start) == Some(&Piece::Colon)
        && pieces.get(start + 1) == Some(&Piece::Colon)
        && pieces.get(open) == Some(&Piece::Lt);
    if !starts {
        return None;
    }
    let mut depth = 0_u32;
    for (index, piece) in pieces.iter().enumerate().skip(open).take(MAX_TURBOFISH) {
        match piece {
            Piece::Lt => depth += 1,
            Piece::Gt if index > open && pieces[index - 1] == Piece::Minus => {}
            Piece::Gt if depth == 1 => return Some(index + 1),
            Piece::Gt => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The segments of the chain that starts with `first` at `index`, the index
/// of the piece after the chain, and the index where the scan goes on.
///
/// A turbofish between two names is no part of the chain: `a::<T>::b` gives
/// `a::b`. The scan then goes on at the turbofish, because the names in it
/// are paths too. `joined` marks each name of the chain after the turbofish,
/// so the scan does not start a second chain there.
fn chain_segments(
    pieces: &[Piece<'_>],
    index: usize,
    first: &str,
    joined: &mut [bool],
) -> (Vec<String>, usize, usize) {
    let mut segments = vec![first.to_owned()];
    let mut next = index + 1;
    let mut resume = None;
    loop {
        let after = turbofish_end(pieces, next).unwrap_or(next);
        let (Some(Piece::Colon), Some(Piece::Colon), Some(Piece::Ident(name))) = (
            pieces.get(after),
            pieces.get(after + 1),
            pieces.get(after + 2),
        ) else {
            break;
        };
        if after != next {
            resume.get_or_insert(next);
        }
        if resume.is_some() {
            joined[after + 2] = true;
        }
        segments.push((*name).to_owned());
        next = after + 3;
    }
    segments.shrink_to_fit();
    (segments, next, resume.unwrap_or(next))
}

/// True when a chain of one name can be a field or a method: it follows
/// `.`, or comes before a single `:`, a `,` or a `}`.
fn chain_member(pieces: &[Piece<'_>], index: usize, next: usize, len: usize) -> bool {
    let single_colon =
        pieces.get(next) == Some(&Piece::Colon) && pieces.get(next + 1) != Some(&Piece::Colon);
    len == 1
        && ((index > 0 && pieces[index - 1] == Piece::Dot)
            || single_colon
            || matches!(pieces.get(next), Some(Piece::Comma | Piece::CloseBrace)))
}

/// True when the last segment of a path starts with an upper case letter, as
/// the name of a struct or a variant does.
fn starts_upper(segments: &[String]) -> bool {
    segments
        .last()
        .and_then(|last| last.chars().next())
        .is_some_and(char::is_uppercase)
}

/// The indexes of the field names of the struct expression whose `{` is at
/// `open`: a name at depth one, after `{` or `,` and before `:`, `,` or `}`.
fn record_fields(pieces: &[Piece<'_>], open: usize) -> Vec<usize> {
    let mut fields = Vec::new();
    let mut depth = 0_u32;
    for index in open..pieces.len() {
        match pieces[index] {
            Piece::OpenBrace | Piece::Open | Piece::OpenParen => depth += 1,
            Piece::CloseBrace | Piece::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            Piece::Ident(_) if depth == 1 => {
                let after_start = matches!(pieces[index - 1], Piece::OpenBrace | Piece::Comma);
                let before_end = matches!(
                    pieces.get(index + 1),
                    Some(Piece::Colon | Piece::Comma | Piece::CloseBrace)
                ) && pieces.get(index + 2) != Some(&Piece::Colon);
                if after_start && before_end {
                    fields.push(index);
                }
            }
            _ => {}
        }
    }
    fields
}

/// True when the struct expression whose `{` is at `open` has a base, as in
/// `Config { size: 1, ..base }`. The `..` is at depth one and outside the value of a
/// field, so the range in `Config { sizes: 0..4 }` is no base. The `..` of a pattern
/// comes directly before the `}`.
fn has_spread(pieces: &[Piece<'_>], open: usize) -> bool {
    let mut depth = 0_u32;
    let mut in_value = false;
    for (index, piece) in pieces.iter().enumerate().skip(open) {
        match piece {
            Piece::OpenBrace | Piece::Open | Piece::OpenParen => depth += 1,
            Piece::CloseBrace | Piece::Close => depth = depth.saturating_sub(1),
            Piece::Colon if depth == 1 => in_value = true,
            Piece::Comma if depth == 1 => in_value = false,
            Piece::Dot if depth == 1 && !in_value && pieces.get(index + 1) == Some(&Piece::Dot) => {
                return pieces.get(index + 2) != Some(&Piece::CloseBrace);
            }
            _ => {}
        }
        if depth == 0 {
            break;
        }
    }
    false
}

/// A path in a string literal, as in `#[serde(with = "a::b")]`.
fn path_in_string(literal: &str) -> Option<TokenPath> {
    let text = literal.strip_prefix('"')?.strip_suffix('"')?;
    let looks_like_path = !text.is_empty() && text.split("::").all(is_identifier);
    looks_like_path.then(|| name_path(text.split("::").map(str::to_owned).collect()))
}

/// The decoded text of a string literal token.
fn string_value(token: &SyntaxToken) -> Option<String> {
    ast::String::cast(token.clone())?
        .value()
        .ok()
        .map(std::borrow::Cow::into_owned)
}

/// The names that a decoded format string captures, as in `format!("{name:>width$}")`:
/// an argument that is a name, and a width or a precision `name$`. A string in the
/// tokens of a macro or an attribute can be a format string, so each such string counts.
fn captures_in_string(text: &str) -> Vec<TokenPath> {
    let mut names = Vec::new();
    let mut rest = text;
    // `{{` is a literal brace. Each other `{` opens a format placeholder up to its `}`.
    while let Some((_, after_open)) = rest.split_once('{') {
        if let Some(after_escaped) = after_open.strip_prefix('{') {
            rest = after_escaped;
            continue;
        }
        rest = parse_format_placeholder(after_open, &mut names);
    }
    names
        .into_iter()
        .filter(|name| *name != "_" && is_identifier(name))
        .map(|name| name_path(vec![name.to_owned()]))
        .collect()
}

/// Reads one format placeholder after `{`, pushes its captured names, and
/// returns the remaining text. When the text is not a placeholder, returns
/// `rest` so later `{name}` placeholders stay reachable.
fn parse_format_placeholder<'a>(rest: &'a str, names: &mut Vec<&'a str>) -> &'a str {
    let (arg, after_arg) = take_argument(rest);
    let after_ws = after_arg.trim_start_matches(char::is_whitespace);
    if let Some(after_close) = after_ws.strip_prefix('}') {
        names.extend(arg);
        return after_close;
    }
    let Some(spec) = after_ws.strip_prefix(':') else {
        return rest;
    };
    let Some((width, prec, after_close)) = parse_format_spec(spec) else {
        return close_empty_spec(spec, arg, rest, names);
    };
    names.extend([arg, width, prec].into_iter().flatten());
    after_close
}

/// Parses a format specification after `:` up to its closing `}`.
/// Returns the captured width name, precision name, and remaining text.
fn parse_format_spec(spec: &str) -> Option<(Option<&str>, Option<&str>, &str)> {
    let s = skip_format_flags(spec);
    let (width, s) = take_count(s);
    let (prec, s) = take_precision(s);
    let (tail, after_close) = s.split_once('}')?;
    (!tail.contains('{')).then_some((width, prec, after_close))
}

/// Skips `[[fill]align][sign]['#']['0']` at the start of a format specification.
fn skip_format_flags(spec: &str) -> &str {
    let s = skip_fill_and_align(spec);
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let s = s.strip_prefix('#').unwrap_or(s);
    // `0$` is positional width 0, not the zero-padding flag.
    if s.starts_with("0$") {
        s
    } else {
        s.strip_prefix('0').unwrap_or(s)
    }
}

/// Reads an optional `.precision` (`.*`, `.integer`, `.integer$`, or `.ident$`).
fn take_precision(text: &str) -> (Option<&str>, &str) {
    let Some(after_dot) = text.strip_prefix('.') else {
        return (None, text);
    };
    if let Some(after_star) = after_dot.strip_prefix('*') {
        return (None, after_star);
    }
    take_count(after_dot)
}

/// Handles `{arg:}` when the next character was `<`, `^` or `>` and looked like
/// a `}` fill character, as in `"{a:}<{b}"`.
fn close_empty_spec<'a>(
    spec: &'a str,
    arg: Option<&'a str>,
    rest: &'a str,
    names: &mut Vec<&'a str>,
) -> &'a str {
    let Some(after_close) = spec.strip_prefix('}') else {
        return rest;
    };
    names.extend(arg);
    after_close
}

/// Skips `[[fill]align]` at the start of a format specification, where `align`
/// is `<`, `^` or `>`.
fn skip_fill_and_align(spec: &str) -> &str {
    let mut chars = spec.chars();
    let Some(first) = chars.next() else {
        return spec;
    };
    if matches!(chars.next(), Some('<' | '^' | '>')) {
        return chars.as_str();
    }
    if matches!(first, '<' | '^' | '>') {
        return &spec[first.len_utf8()..];
    }
    spec
}

/// Reads an optional format argument (an identifier or a positional integer).
fn take_argument(text: &str) -> (Option<&str>, &str) {
    if let Some((ident, rest)) = take_identifier(text) {
        return (Some(ident), rest);
    }
    let digits = text.trim_start_matches(|c: char| c.is_ascii_digit());
    (None, digits)
}

/// Reads a format width or precision count (`integer`, `integer$`, or `ident$`).
/// Returns the identifier name only for `ident$`.
fn take_count(text: &str) -> (Option<&str>, &str) {
    if text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
        return (None, rest.strip_prefix('$').unwrap_or(rest));
    }
    if let Some((ident, rest)) = take_identifier(text)
        && let Some(after_dollar) = rest.strip_prefix('$')
    {
        return (Some(ident), after_dollar);
    }
    (None, text)
}

/// Splits a leading identifier (`_` or alphabetic, then `_` or alphanumeric).
fn take_identifier(text: &str) -> Option<(&str, &str)> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    if first != '_' && !first.is_alphabetic() {
        return None;
    }
    let end = chars
        .find(|&(_, c)| c != '_' && !c.is_alphanumeric())
        .map_or(text.len(), |(at, _)| at);
    Some((&text[..end], &text[end..]))
}

/// True when `part` is a name: a letter or `_`, then letters, digits and `_`.
fn is_identifier(part: &str) -> bool {
    let mut chars = part.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// A plain path of `segments`, from a string.
fn name_path(segments: Vec<String>) -> TokenPath {
    TokenPath {
        segments,
        global: false,
        member: false,
        record: None,
        spread: false,
        interpolated: false,
        quoted: false,
        defined: false,
        call: false,
        grouped: false,
    }
}

/// The Rust code blocks of a Markdown text, as rustdoc compiles them.
///
/// A line that starts with `# ` is hidden in the documentation, but rustdoc
/// compiles it, so the `#` goes. A block with `ignore`, `text` or another
/// language is not Rust code. A `compile_fail` block does not compile, so it
/// gives no use. Each block has the zero-based index of its first code line.
pub fn rust_code_blocks_at(markdown: &str) -> Vec<(u32, String)> {
    let mut blocks = Vec::new();
    let mut current: Option<(String, u32, String)> = None;
    for (index, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        match (&mut current, fence) {
            (None, true) => {
                let info = trimmed.trim_start_matches(['`', '~']).trim().to_owned();
                let first = u32::try_from(index + 1).unwrap_or(u32::MAX);
                current = Some((info, first, String::new()));
            }
            (Some(_), true) => {
                if let Some((info, first, code)) = current.take()
                    && is_rust_block(&info)
                {
                    blocks.push((first, code));
                }
            }
            (Some((_, _, code)), false) => {
                let visible = trimmed
                    .strip_prefix("# ")
                    .or_else(|| (trimmed == "#").then_some(""))
                    .unwrap_or(line);
                code.push_str(visible);
                code.push('\n');
            }
            (None, false) => {}
        }
    }
    blocks
}

fn is_rust_block(info: &str) -> bool {
    const NOT_COMPILED: [&str; 3] = ["ignore", "text", "compile_fail"];
    const RUST_WORDS: [&str; 6] = [
        "rust",
        "no_run",
        "should_panic",
        "edition2015",
        "edition2018",
        "edition2021",
    ];
    let words: Vec<&str> = info
        .split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect();
    if words.iter().any(|word| NOT_COMPILED.contains(word)) {
        return false;
    }
    words.iter().all(|word| {
        RUST_WORDS.contains(word) || word.starts_with("edition") || word.starts_with('{')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(paths: &[TokenPath]) -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                let joined = path.segments.join("::");
                if path.global {
                    format!("::{joined}")
                } else {
                    joined
                }
            })
            .collect()
    }

    #[test]
    fn code_gives_chains_and_single_names() {
        let paths = paths_in_code(
            "let x = a::b::c(y); ::std::mem::drop(z);",
            Edition::Edition2021,
        );
        assert_eq!(
            names(&paths),
            ["x", "a::b::c", "y", "::std::mem::drop", "z"]
        );
    }

    #[test]
    fn macro_variables_do_not_count_but_dollar_crate_does() {
        let paths = paths_in_code("$x:expr => $crate::inner::run($x)", Edition::Edition2021);
        assert_eq!(names(&paths), ["expr", "crate::inner::run"]);
    }

    #[test]
    fn quote_variables_are_marked() {
        let paths = paths_in_code(
            "#[inline] fn f() { #(#items),* a::b(#depth) }",
            Edition::Edition2021,
        );
        let marks: Vec<(String, bool)> = paths
            .iter()
            .map(|path| (path.segments.join("::"), path.interpolated))
            .collect();
        assert_eq!(
            marks,
            [
                ("inline".to_owned(), false),
                ("f".to_owned(), false),
                ("items".to_owned(), true),
                ("a::b".to_owned(), false),
                ("depth".to_owned(), true),
            ]
        );
    }

    /// The names that the scan marks as defined, in order.
    fn defined(code: &str) -> Vec<String> {
        paths_in_code(code, Edition::Edition2021)
            .into_iter()
            .filter(|path| path.defined)
            .map(|path| path.segments.join("::"))
            .collect()
    }

    #[test]
    fn definitions_are_marked() {
        assert_eq!(
            defined(
                "pub fn px<F: Fn(u8)>(&self, cx: &App, mut n: u8) -> Pixels { px(cx.n) } \
                 struct Shape<T> { #[serde(default)] pub(crate) level: Vec<T>, size: a::B } \
                 enum Kind { #[default] Alpha, Beta(u8, c::D), Gamma { depth: u8 } } \
                 trait Tr {} type Al = u8; const LIMIT: u8 = 1; static mut COUNT: u8 = 0; \
                 mod inner {}"
            ),
            [
                "px", "cx", "n", "Shape", "level", "size", "Kind", "Alpha", "Beta", "Gamma",
                "depth", "Tr", "Al", "LIMIT", "COUNT", "inner",
            ]
        );
    }

    #[test]
    fn where_clauses_and_interpolated_names_keep_definitions() {
        assert_eq!(
            defined(
                "struct W<F> where F: Fn(u8) { wfield: F } fn #name(cursor: u8) {} \
                 struct #other { level: u8 } struct T(u8) where u8: Copy; fn after(n: u8) {}"
            ),
            ["W", "wfield", "cursor", "level", "T", "after", "n"]
        );
    }

    #[test]
    fn uses_next_to_definitions_are_not_marked() {
        assert!(
            defined(
                "impl a::Trait for X { } let p: *const Target = q; let r: *mut Other = s; \
                 let f: fn(u8) -> Out = g; Shape { level: 1 }; x.focus(&handle); \
                 struct Tuple(Field); fn call(Pat { inner }: Pat) {}"
            ) == ["Tuple", "call"],
            "only the item names are definitions"
        );
    }

    #[test]
    fn values_patterns_and_macro_tokens_are_not_definitions() {
        assert_eq!(
            defined(
                "enum E { A = items::Bits { bit: 1 }.other, B = pick::<u8, Target>(), C } \
                 fn generated(UNIT: (), plain: u8) { invoke!(fn helper); }"
            ),
            ["E", "A", "B", "C", "generated", "plain"]
        );
    }

    #[test]
    fn method_calls_and_use_groups_are_marked() {
        let paths = paths_in_code(
            "use a::{b, c::d}; x.call(1); x.field; x.index[0]; S { e, f: 1 }",
            Edition::Edition2021,
        );
        let marks: Vec<(String, bool, bool)> = paths
            .iter()
            .map(|path| (path.segments.join("::"), path.call, path.grouped))
            .collect();
        let expected = [
            ("a", false, false),
            ("b", false, true),
            ("c::d", false, false),
            ("x", false, false),
            ("call", true, false),
            ("x", false, false),
            ("field", false, false),
            ("x", false, false),
            ("index", false, false),
            ("S", false, false),
            ("e", false, false),
            ("f", false, false),
        ];
        let expected: Vec<(String, bool, bool)> = expected
            .iter()
            .map(|&(name, call, grouped)| (name.to_owned(), call, grouped))
            .collect();
        assert_eq!(marks, expected);
    }

    #[test]
    fn a_turbofish_does_not_end_a_chain() {
        let paths = paths_in_code(
            "Gen::<u8>::fresh(); a::b::<Vec<Inner>>::c::d; \
             Option::<fn() -> ::dep::Thing>::None; x.collect::<Vec<_>>(); pick::<T>()",
            Edition::Edition2021,
        );
        assert_eq!(
            names(&paths),
            [
                "Gen::fresh",
                "u8",
                "a::b::c::d",
                "Vec",
                "Inner",
                "Option::None",
                "::dep::Thing",
                "x",
                "collect",
                "Vec",
                "pick",
                "T"
            ]
        );
    }

    #[test]
    fn a_name_after_a_head_without_a_name_is_a_member() {
        let paths = paths_in_code(
            "<$t>::make(); $t::build(); <A as B>::LIMIT; a::plain(); $t::<u8>::open()",
            Edition::Edition2021,
        );
        let marks: Vec<(String, bool, bool)> = paths
            .iter()
            .map(|path| (path.segments.join("::"), path.member, path.call))
            .collect();
        let expected = [
            ("make", true, true),
            ("build", true, true),
            ("A", false, false),
            ("B", false, false),
            ("LIMIT", true, false),
            ("a::plain", false, false),
            ("u8", false, false),
            ("open", true, true),
        ];
        let expected: Vec<(String, bool, bool)> = expected
            .iter()
            .map(|&(name, member, call)| (name.to_owned(), member, call))
            .collect();
        assert_eq!(marks, expected);
    }

    #[test]
    fn names_in_nested_output_macros_are_marked() {
        let paths = paths_in_code(
            "vec![a::x, quote! { b::y(c) }, d, syn::parse_quote!(e)]",
            Edition::Edition2021,
        );
        let marks: Vec<(String, bool)> = paths
            .iter()
            .map(|path| (path.segments.join("::"), path.quoted))
            .collect();
        assert_eq!(
            marks,
            [
                ("vec".to_owned(), false),
                ("a::x".to_owned(), false),
                ("quote".to_owned(), false),
                ("b::y".to_owned(), true),
                ("c".to_owned(), true),
                ("d".to_owned(), false),
                ("syn::parse_quote".to_owned(), false),
                ("e".to_owned(), true),
            ]
        );
    }

    #[test]
    fn member_names_and_record_fields_are_marked() {
        let paths = paths_in_code(
            "x.field; Link { text: a, more }; call(b, c)",
            Edition::Edition2021,
        );
        let marks: Vec<(String, bool, Option<String>)> = paths
            .iter()
            .map(|path| {
                (
                    path.segments.join("::"),
                    path.member,
                    path.record.as_ref().map(|record| record.join("::")),
                )
            })
            .collect();
        let link = Some("Link".to_owned());
        assert_eq!(
            marks,
            [
                ("x".to_owned(), false, None),
                ("field".to_owned(), true, None),
                ("Link".to_owned(), false, None),
                ("text".to_owned(), false, link.clone()),
                ("a".to_owned(), true, None),
                ("more".to_owned(), false, link),
                ("call".to_owned(), false, None),
                ("b".to_owned(), true, None),
                ("c".to_owned(), false, None),
            ]
        );
    }

    #[test]
    fn a_struct_expression_with_a_base_is_marked() {
        let marked = |code: &str| -> Vec<String> {
            paths_in_code(code, Edition::Edition2021)
                .iter()
                .filter(|path| path.spread)
                .map(|path| path.segments.join("::"))
                .collect()
        };
        assert_eq!(marked("a::Opt { size: 1, ..base }"), ["a::Opt"]);
        assert_eq!(marked("Gen::<u8> { n: 1, ..base }"), ["Gen"]);
        assert_eq!(
            marked("Opt { n: it.collect::<Result<Vec<_>, _>>().unwrap(), ..base }"),
            ["Opt"]
        );
        assert_eq!(marked("Opt { ..Opt::new() }"), ["Opt"]);
        assert_eq!(marked("Opt { $($name: $value,)* ..$base }"), ["Opt"]);
        assert_eq!(
            marked("Outer { sizes: 0..4, inner: Inner { a, ..b } }"),
            ["Inner"]
        );
        assert!(marked("Opt { size, .. }").is_empty());
    }

    #[test]
    fn string_paths_count() {
        assert_eq!(
            path_in_string("\"a::b_c\"").map(|path| path.segments),
            Some(vec!["a".to_owned(), "b_c".to_owned()])
        );
        assert_eq!(path_in_string("\"two words\""), None);
        assert_eq!(path_in_string("\"\""), None);
    }

    #[test]
    fn format_captures_count() {
        // `[` and `]` stand for the braces, so that the literals here are no
        // format strings for clippy.
        let captures = |literal: &str| -> Vec<String> {
            let rewritten = literal.replace('[', "{").replace(']', "}");
            let source = format!("fn f() {{ m!({rewritten}); }}");
            let parsed = ra_ap_syntax::SourceFile::parse(&source, Edition::Edition2024);
            let Some(tree) = parsed
                .syntax_node()
                .descendants()
                .find(|node| node.kind() == SyntaxKind::TOKEN_TREE)
            else {
                return Vec::new();
            };
            paths_in_tree(&tree)
                .into_iter()
                .flat_map(|path| path.segments)
                .collect()
        };
        assert_eq!(captures("\"[a] [b:?] [0] []\""), ["a", "b"]);
        assert_eq!(captures("\"[a:>w$.p$] [:1$]\""), ["a", "w", "p"]);
        assert_eq!(captures("r#\"[a]\"#"), ["a"]);
        assert!(captures("\"[[a]] [_] no braces\"").is_empty());
        assert_eq!(captures("\"[[[a]]]\""), ["a"]);
        // A `\u[..]` escape is no argument; an escaped backslash before `u` is none.
        assert!(captures("\"\\u[e9] \\u[fe0f]\"").is_empty());
        assert_eq!(captures("\"\\\\u[a]\""), ["a"]);
        assert_eq!(captures("r\"\\u[a]\""), ["a"]);
        // Non-ASCII characters before `$` do not panic, and Unicode names count.
        assert_eq!(captures("\"[a:€5$]\""), ["a"]);
        assert_eq!(captures("\"$\\\\[x: x ∈ ℝ$\\\\]\""), ["x"]);
        assert_eq!(captures("\"[a:🦀<w$]\""), ["a", "w"]);
        assert_eq!(captures("\"[a:幅$]\""), ["a", "幅"]);
        assert_eq!(captures("\"[名前:>幅$]\""), ["名前", "幅"]);
        // Zero-pad flag, star precision, and `{` or `}` fill keep every capture.
        assert_eq!(
            captures("\"[a:0w$] [b:#0w$x] [c:0$.p$] [d:00$.p$] [e:w$.*]\""),
            ["a", "w", "b", "w", "c", "p", "d", "p", "e", "w"]
        );
        assert_eq!(
            captures("\"[a:[<w$] [b:]<p$] [c:[>5] [d:]>5]\""),
            ["a", "w", "b", "p", "c", "d"]
        );
        // Cooked escapes that decode to braces or join lines count too.
        assert_eq!(captures("\"\\u[7b]a\\u[7d] \\x7bb\\x7d\""), ["a", "b"]);
        assert_eq!(captures("\"[\n\\\n    a]\""), Vec::<String>::new());
        assert_eq!(captures("\"[\\\n    a]\""), ["a"]);
        // Byte strings, C strings, malformed placeholders and leading spaces give no capture.
        assert!(captures("b\"[a]\"").is_empty());
        assert!(captures("br#\"[a]\"#").is_empty());
        assert!(captures("c\"[a]\"").is_empty());
        assert!(captures("\"[ a ] [ color: red ] [unclosed\"").is_empty());
        assert_eq!(captures("\"[a:]<[b]\""), ["a", "b"]);
    }

    #[test]
    fn code_blocks_follow_rustdoc() {
        let markdown = "text\n```\nuse a::B;\n# fn hidden() {}\n```\n```ignore\nskip\n```\n\
                        ```rust,no_run\nrun\n```\n```toml\n[x]\n```\n```compile_fail\nbad\n```\n";
        assert_eq!(
            rust_code_blocks_at(markdown),
            [
                (2, "use a::B;\nfn hidden() {}\n".to_owned()),
                (9, "run\n".to_owned())
            ]
        );
    }
}
