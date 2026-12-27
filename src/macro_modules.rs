//! The module files and imports that a macro call at the level of the items
//! declares.
//!
//! The parser gives the input of a macro call as tokens. Three forms declare a
//! module file, and rustc loads the file as for a plain `mod` item:
//!
//! - `mod name;` in the tokens, for example `cfg_unix! { pub mod signal; }`.
//!   The macro can add a `cfg` that the syntax does not show.
//! - `automod::dir!("tests/suite")`. The macro writes one `mod` item for each
//!   `.rs` file of the folder.
//! - `mod name;` or `mod $name;` in a macro definition. Only the graph reads
//!   this form.
//!
//! A `use` item in the tokens of a macro call at the level of the items is also
//! read, with the inline modules around it.

use std::fs;
use std::iter::successors;
use std::path::Path;

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{
    AstNode, NodeOrToken, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange, TextSize,
};

use crate::attrs::{AttrClass, attributes_of, plain_name};
use crate::modules::{
    InlineModule, ModuleDecl, SkippedFile, Visit, enclosing_modules, is_rust_file, missing,
    module_file, module_folder, normalize,
};
use crate::parse::{Edition, with_parsed};

/// The files that `automod::dir!` does not declare.
const AUTOMOD_SKIPS: [&str; 3] = ["mod.rs", "lib.rs", "main.rs"];

/// The `mod name;` declarations in the tokens of one macro call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroModules {
    /// The declarations as Rust source, with their attributes, their
    /// visibility and the inline modules around them in the tokens.
    pub source: String,
    /// The offset of the name of each `mod` item in `source`, in the file of
    /// the call and in the order of `source`.
    pub names: Vec<TextSize>,
}

impl MacroModules {
    /// Adds the source of one item, or the head of an inline module.
    fn push(&mut self, source: &str, name: TextSize) {
        self.source.push_str(source);
        self.source.push('\n');
        self.names.push(name);
    }

    /// Adds the head of each open inline module that the source does not have yet.
    fn push_heads(&mut self, open: &mut [Option<Inline>]) {
        for inline in open.iter_mut().flatten().filter(|inline| !inline.written) {
            self.push(&inline.head, inline.name);
            inline.written = true;
        }
    }
}

/// An inline module in the tokens of a macro call.
struct Inline {
    /// The source before the first item: the attributes, the visibility, the
    /// name, the opening brace and the inner attributes.
    head: String,
    name: TextSize,
    /// True when the source of the items holds the head. An inline module with
    /// no matching item in it stays out of that source.
    written: bool,
}

/// The `mod name;` declarations in the tokens of a macro call in the place of
/// an item. `None` when the tokens have no such declaration.
pub fn token_modules(call: &ast::MacroCall) -> Option<MacroModules> {
    tree_items(call.token_tree()?.syntax(), SyntaxKind::MOD_KW)
}

/// The `use` items in the tokens of a macro call, as Rust source, with the
/// inline modules around them. `None` when the tokens have no such item.
pub fn token_uses(call: &ast::MacroCall) -> Option<String> {
    let found = tree_items(call.token_tree()?.syntax(), SyntaxKind::USE_KW)?;
    Some(found.source)
}

/// The `mod name;` or `use` items in a token tree, selected by `keyword`.
/// `None` when the tokens have no matching item.
fn tree_items(tree: &SyntaxNode, keyword: SyntaxKind) -> Option<MacroModules> {
    let tokens: Vec<SyntaxToken> = tree
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let kind = |index: usize| tokens.get(index).map(SyntaxToken::kind);
    let base = tree.text_range().start();
    let all = tree.text().to_string();
    let text = |first: usize, last: usize| {
        let range = TextRange::new(
            tokens[first].text_range().start(),
            tokens[last].text_range().end(),
        );
        &all[range - base]
    };
    let mut found = MacroModules {
        source: String::new(),
        names: Vec::new(),
    };
    // One entry for each open brace: an inline module, or `None` for another
    // group.
    let mut open: Vec<Option<Inline>> = Vec::new();
    let mut next = None;
    for index in 0..tokens.len() {
        match (kind(index), kind(index + 1), kind(index + 2)) {
            (Some(SyntaxKind::L_CURLY), ..) => open.push(next.take()),
            (Some(SyntaxKind::R_CURLY), ..) => {
                if open.pop().flatten().is_some_and(|inline| inline.written) {
                    found.source.push_str("}\n");
                }
            }
            (Some(SyntaxKind::MOD_KW), Some(SyntaxKind::IDENT), Some(SyntaxKind::L_CURLY)) => {
                let mut head = item_source(&tokens, &all, base, index, index + 2);
                for (first, last) in inner_attributes(&tokens, index + 2) {
                    head.push(' ');
                    head.push_str(text(first, last));
                }
                next = Some(Inline {
                    head,
                    name: tokens[index + 1].text_range().start(),
                    written: false,
                });
            }
            _ => {
                if let Some(last) = item_end(&tokens, index, keyword) {
                    found.push_heads(&mut open);
                    let own = item_source(&tokens, &all, base, index, last);
                    found.push(&own, tokens[index + 1].text_range().start());
                }
            }
        }
    }
    (!found.names.is_empty()).then_some(found)
}

/// The index of the last token of the item whose keyword is at `index`. `None`
/// when the token is not `keyword`, or starts no `mod name;` and no `use` item.
fn item_end(tokens: &[SyntaxToken], index: usize, keyword: SyntaxKind) -> Option<usize> {
    let kind = |index: usize| tokens.get(index).map(SyntaxToken::kind);
    let ends = |at: usize| kind(at) == Some(SyntaxKind::SEMICOLON);
    match (kind(index)?, kind(index + 1)?) {
        (found, _) if found != keyword => None,
        (SyntaxKind::MOD_KW, SyntaxKind::IDENT) => ends(index + 2).then_some(index + 2),
        // `use<'a>` in a bound is no import.
        (SyntaxKind::USE_KW, next)
            if next != SyntaxKind::L_ANGLE && in_place_of_item(&tokens[index]) =>
        {
            use_end(tokens, index)
        }
        _ => None,
    }
}

/// The index of the closing `;` of a `use` item starting at `index`, staying
/// inside the enclosing group.
fn use_end(tokens: &[SyntaxToken], index: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (at, token) in tokens.iter().enumerate().skip(index) {
        match token.kind() {
            SyntaxKind::L_CURLY => depth += 1,
            SyntaxKind::R_CURLY if depth == 0 => return None,
            SyntaxKind::R_CURLY => depth -= 1,
            SyntaxKind::SEMICOLON if depth == 0 => return Some(at),
            _ => {}
        }
    }
    None
}

/// True when each group around `token` holds items, up to the macro call. The body
/// of a function holds none, so its `use` is no item of the module.
fn in_place_of_item(token: &SyntaxToken) -> bool {
    token
        .parent_ancestors()
        .take_while(|group| group.kind() == SyntaxKind::TOKEN_TREE)
        .all(|group| holds_items(&group))
}

/// True for the tokens of a macro call, for an inline module, and for a branch such
/// as `if #[cfg(unix)] { .. }`, `else { .. }` and `unix => { .. }`.
fn holds_items(group: &SyntaxNode) -> bool {
    let mut before = successors(
        group.prev_sibling_or_token(),
        SyntaxElement::prev_sibling_or_token,
    )
    .map(|element| element.kind())
    .filter(|kind| !kind.is_trivia());
    matches!(
        (before.next(), before.next()),
        (Some(SyntaxKind::BANG | SyntaxKind::ELSE_KW), _)
            | (Some(SyntaxKind::IDENT), Some(SyntaxKind::MOD_KW))
            | (Some(SyntaxKind::TOKEN_TREE), Some(SyntaxKind::POUND))
            | (Some(SyntaxKind::R_ANGLE), Some(SyntaxKind::EQ))
    )
}

/// The source of an item whose keyword is at `index` and whose tokens end at
/// `last`, skipping outer attributes that contain a macro variable `$`.
fn item_source(
    tokens: &[SyntaxToken],
    all: &str,
    base: TextSize,
    index: usize,
    last: usize,
) -> String {
    let slice = |first: usize, end: usize| {
        let range = TextRange::new(
            tokens[first].text_range().start(),
            tokens[end].text_range().end(),
        );
        &all[range - base]
    };
    let vis = vis_start(tokens, index);
    let mut source = String::new();
    for (first, end) in outer_attributes(tokens, vis) {
        source.push_str(slice(first, end));
        source.push(' ');
    }
    source.push_str(slice(vis, last));
    source
}

/// True when `tokens` contains a `$` token from a macro variable.
fn has_macro_var(tokens: &[SyntaxToken]) -> bool {
    tokens
        .iter()
        .any(|token| token.kind() == SyntaxKind::DOLLAR)
}

/// The token ranges of the inner attributes after the brace at `brace`,
/// skipping attributes that contain a macro variable `$`.
fn inner_attributes(tokens: &[SyntaxToken], brace: usize) -> Vec<(usize, usize)> {
    let kind = |index: usize| tokens.get(index).map(SyntaxToken::kind);
    let mut attrs = Vec::new();
    let mut end = brace;
    while (kind(end + 1), kind(end + 2), kind(end + 3))
        == (
            Some(SyntaxKind::POUND),
            Some(SyntaxKind::BANG),
            Some(SyntaxKind::L_BRACK),
        )
    {
        let start = end + 1;
        let mut depth = 0_usize;
        let close = (end + 3..tokens.len()).find(|&index| {
            match tokens[index].kind() {
                SyntaxKind::L_BRACK => depth += 1,
                SyntaxKind::R_BRACK => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        let Some(close) = close else {
            break;
        };
        if !has_macro_var(&tokens[start..=close]) {
            attrs.push((start, close));
        }
        end = close;
    }
    attrs
}

/// The index of the visibility keyword before the item keyword at `index`, or
/// `index` when there is none.
fn vis_start(tokens: &[SyntaxToken], index: usize) -> usize {
    let before = |at: usize| at.checked_sub(1).map(|at| (at, tokens[at].kind()));
    match before(index) {
        Some((at, SyntaxKind::PUB_KW)) => at,
        Some((close, SyntaxKind::R_PAREN)) => {
            if let Some((at, SyntaxKind::PUB_KW)) = group_start(tokens, close).and_then(before) {
                at
            } else {
                index
            }
        }
        _ => index,
    }
}

/// The token ranges of the outer attributes before `start`, in source order,
/// skipping attributes that contain a macro variable `$`.
fn outer_attributes(tokens: &[SyntaxToken], mut start: usize) -> Vec<(usize, usize)> {
    let before = |at: usize| at.checked_sub(1).map(|at| (at, tokens[at].kind()));
    let mut attrs = Vec::new();
    while let Some((close, SyntaxKind::R_BRACK)) = before(start)
        && let Some((at, SyntaxKind::POUND)) = group_start(tokens, close).and_then(before)
    {
        if !has_macro_var(&tokens[at..=close]) {
            attrs.push((at, close));
        }
        start = at;
    }
    attrs.reverse();
    attrs
}

/// The index of the opening bracket that matches the closing one at `close`.
fn group_start(tokens: &[SyntaxToken], close: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for index in (0..=close).rev() {
        match tokens[index].kind() {
            SyntaxKind::R_PAREN | SyntaxKind::R_BRACK | SyntaxKind::R_CURLY => depth += 1,
            SyntaxKind::L_PAREN | SyntaxKind::L_BRACK | SyntaxKind::L_CURLY => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// True for a call of `automod::dir!`.
pub fn is_automod(call: &ast::MacroCall) -> bool {
    let name = |path: &ast::Path| Some(path.segment()?.name_ref()?.text().to_string());
    call.path().is_some_and(|path| {
        name(&path).as_deref() == Some("dir")
            && path.qualifier().and_then(|outer| name(&outer)).as_deref() == Some("automod")
    })
}

/// The visibility in the input of an `automod::dir!` call, for example
/// `pub(crate)` in `automod::dir!(pub(crate) "tests/suite")`.
pub fn automod_visibility(call: &ast::MacroCall) -> String {
    let Some(tree) = call.token_tree() else {
        return String::new();
    };
    tree.syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .skip(1)
        .take_while(|token| token.kind() != SyntaxKind::STRING)
        .map(|token| token.text().to_owned())
        .collect()
}

/// The module folders of an `automod::dir!` call, or an empty list for another
/// call. Each one is a declaration with no name: [`folder_files`] gives the
/// declarations of its files. `inline` holds the names of the inline modules
/// around the call.
pub fn folders(call: &ast::MacroCall, inline: &[String]) -> Vec<ModuleDecl> {
    if !is_automod(call) {
        return Vec::new();
    }
    ModuleDecl {
        name: String::new(),
        inline_path: inline.to_vec(),
        inline_folder: None,
        path_attr: None,
        under_cfg: false,
        cfg_off: false,
        test_only: false,
    }
    .in_folders_of(call.syntax())
}

/// One declaration for each file of a module folder from [`folders`], for a
/// call in the file of `visit`.
///
/// The macro lists the folder that its argument names, but it writes plain
/// `mod` items, so rustc loads the files from the module folder of the call.
/// The function reads the module folder. When the argument names another
/// folder, a file that only the module folder has also counts as declared.
pub fn folder_files(
    workspace: &Path,
    visit: &Visit,
    folder: &ModuleDecl,
    skipped: &mut Vec<SkippedFile>,
) -> Vec<ModuleDecl> {
    let Some(path) = module_folder(visit, folder).and_then(|dir| normalize(&dir)) else {
        return Vec::new();
    };
    let unread = |error| SkippedFile {
        path: path.clone(),
        reason: format!("cannot list the module folder: {error}"),
    };
    let entries = match fs::read_dir(workspace.join(&path)) {
        Ok(entries) => entries,
        Err(error) => {
            if !missing(&error) {
                skipped.push(unread(error));
            }
            return Vec::new();
        }
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| {
            let entry = entry.map_err(|error| skipped.push(unread(error))).ok()?;
            let file = entry.file_name().into_string().ok()?;
            if !is_rust_file(&file) || AUTOMOD_SKIPS.contains(&file.as_str()) {
                return None;
            }
            let candidate = normalize(&Path::new(&path).join(&file))?;
            module_file(workspace, candidate)?
                .map_err(|error| skipped.push(error))
                .ok()?;
            Some(file)
        })
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|file| {
            let stem = file.strip_suffix(".rs")?;
            let mut name = stem.replace('-', "_");
            if name.starts_with(|first: char| first.is_ascii_digit()) {
                name.insert(0, '_');
            }
            Some(ModuleDecl {
                path_attr: (name != stem).then(|| file.clone()),
                name,
                ..folder.clone()
            })
        })
        .collect()
}

/// Each module file that a macro call in the file of `visit` declares.
/// `inline` holds the names of the inline modules around the call, and
/// `test_only` is true when these modules exist only in a test build.
pub fn declarations(
    workspace: &Path,
    visit: &Visit,
    call: &ast::MacroCall,
    inline: &[String],
    test_only: bool,
    skipped: &mut Vec<SkippedFile>,
) -> Vec<ModuleDecl> {
    let mut found = token_declarations(call, inline, visit.edition);
    for folder in folders(call, inline) {
        found.extend(folder_files(workspace, visit, &folder, skipped));
    }
    for decl in &mut found {
        decl.test_only |= test_only;
    }
    found
}

/// The declarations of each `mod name;` in the tokens of a macro call, one for
/// each file that it can load. `inline` holds the names of the inline modules
/// around the call.
pub fn token_declarations(
    call: &ast::MacroCall,
    inline: &[String],
    edition: Edition,
) -> Vec<ModuleDecl> {
    let Some(modules) = token_modules(call) else {
        return Vec::new();
    };
    let around = enclosing_modules(call.syntax());
    source_declarations(&modules.source, &around, inline, edition)
}

/// The declarations of each `mod name;` in `source`, one for each file that it
/// can load. `around` holds the inline modules around the call, and `inline`
/// their names.
fn source_declarations(
    source: &str,
    around: &[InlineModule],
    inline: &[String],
    edition: Edition,
) -> Vec<ModuleDecl> {
    with_parsed(source, edition, |file, _| {
        file.syntax()
            .descendants()
            .filter_map(ast::Module::cast)
            .filter(|module| module.item_list().is_none())
            .flat_map(|module| {
                let mut chain: Vec<ast::Module> = module
                    .syntax()
                    .ancestors()
                    .filter_map(ast::Module::cast)
                    .collect();
                chain.reverse();
                let mut names: Vec<String> = chain
                    .iter()
                    .filter_map(ast::Module::name)
                    .map(|name| plain_name(&name))
                    .collect();
                let name = names.pop().unwrap_or_default();
                ModuleDecl {
                    name,
                    inline_path: inline.iter().cloned().chain(names).collect(),
                    inline_folder: None,
                    path_attr: None,
                    // The macro can add a `cfg` that the syntax does not show.
                    under_cfg: true,
                    cfg_off: true,
                    test_only: chain.iter().any(is_test_module),
                }
                .for_module_in_call(around, &module)
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The module files that the macro definitions of a workspace can declare.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DefinedModules {
    /// The `mod name;` declarations in the definitions. Their paths start at
    /// the module of the macro call.
    pub named: Vec<ModuleDecl>,
    /// True when a definition has `mod $name;`. A name in the tokens of the
    /// call is then the name of the module.
    pub from_input: bool,
}

impl DefinedModules {
    /// Adds the declarations in `tree`, the tokens of a macro definition.
    pub fn read(&mut self, tree: &SyntaxNode, edition: Edition) {
        let kinds: Vec<SyntaxKind> = tree
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .map(|token| token.kind())
            .filter(|kind| !kind.is_trivia())
            .collect();
        // A keyword can be the name of a macro variable, as in `$mod`.
        self.from_input |= kinds.windows(4).any(|part| {
            matches!(
                part,
                [
                    SyntaxKind::MOD_KW,
                    SyntaxKind::DOLLAR,
                    _,
                    SyntaxKind::SEMICOLON
                ]
            )
        });
        if let Some(modules) = tree_items(tree, SyntaxKind::MOD_KW) {
            self.named
                .extend(source_declarations(&modules.source, &[], &[], edition));
        }
    }

    /// Adds the declarations of `other` that are new.
    pub fn merge(&mut self, other: &Self) {
        self.from_input |= other.from_input;
        for decl in &other.named {
            if !self.named.contains(decl) {
                self.named.push(decl.clone());
            }
        }
    }

    /// The declarations of `named` for a macro call in the inline modules
    /// `inline` of its file.
    pub fn at(&self, inline: &[String]) -> Vec<ModuleDecl> {
        self.named
            .iter()
            .map(|decl| ModuleDecl {
                inline_path: inline.iter().chain(&decl.inline_path).cloned().collect(),
                ..decl.clone()
            })
            .collect()
    }
}

/// True for a module with `#[cfg(test)]` on it or `#![cfg(test)]` in it.
fn is_test_module(module: &ast::Module) -> bool {
    let is_test = |node: &SyntaxNode| attributes_of(node) == AttrClass::Test;
    is_test(module.syntax())
        || module
            .item_list()
            .is_some_and(|list| is_test(list.syntax()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The modules, the declarations and the uses of the first macro call of
    /// `text`.
    fn modules(text: &str) -> (MacroModules, Vec<ModuleDecl>, String) {
        let found = with_parsed(text, Edition::CURRENT, |file, _| {
            let call = file.syntax().descendants().find_map(ast::MacroCall::cast)?;
            let decls = token_declarations(&call, &[], Edition::CURRENT);
            Some((token_modules(&call)?, decls, token_uses(&call)?))
        });
        match found {
            Ok(Some(found)) => found,
            other => panic!("a macro call with modules: {other:?}"),
        }
    }

    #[test]
    fn a_module_in_macro_tokens_keeps_its_attributes_and_its_inline_modules() {
        let text = "cfg_x! {\n#[cfg(test)] #[path = \"m.rs\"] pub(in crate::a) mod r#type;\n\
                    fn f() { use d::e; g(); }\npub mod outer { #![cfg(test)] use b::c; mod inner; mod empty {} \
                    mod next; }\nmod last; }";
        let (found, decls, uses) = modules(text);
        assert_eq!(
            found
                .source
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "#[cfg(test)] #[path = \"m.rs\"] pub(in crate::a) mod r#type; \
             pub mod outer { #![cfg(test)] mod inner; mod next; } mod last;"
        );
        assert_eq!(
            uses.split_whitespace().collect::<Vec<_>>().join(" "),
            "pub mod outer { #![cfg(test)] use b::c; }"
        );
        let names: Vec<&str> = found
            .names
            .iter()
            .map(|offset| &text[usize::from(*offset)..][..4])
            .collect();
        assert_eq!(names, ["r#ty", "oute", "inne", "next", "last"]);

        let rows: Vec<(&str, usize, Option<&str>, bool)> = decls
            .iter()
            .map(|decl| {
                (
                    decl.name.as_str(),
                    decl.inline_path.len(),
                    decl.path_attr.as_deref(),
                    decl.test_only,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("type", 0, Some("m.rs"), true),
                ("inner", 1, None, true),
                ("next", 1, None, true),
                ("last", 0, None, false),
            ]
        );
    }
}
