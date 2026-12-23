//! The module files that a macro call at the level of the items declares.
//!
//! The parser gives the input of a macro call as tokens. Two forms declare a
//! module file, and rustc loads the file as for a plain `mod` item:
//!
//! - `mod name;` in the tokens, for example `cfg_unix! { pub mod signal; }`.
//!   The macro can add a `cfg` that the syntax does not show.
//! - `automod::dir!("tests/suite")`. The macro writes one `mod` item for each
//!   `.rs` file of the folder.

use std::fs;
use std::path::Path;

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, NodeOrToken, SyntaxKind, SyntaxToken, TextRange, TextSize};

use crate::attrs::{AttrClass, attributes_of, plain_name};
use crate::modules::{ModuleDecl, Visit, child_dir};
use crate::parse::{Edition, with_parsed};

/// The files that `automod::dir!` does not declare.
const AUTOMOD_SKIPS: [&str; 3] = ["mod.rs", "lib.rs", "main.rs"];

/// One `mod name;` in the tokens of a macro call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroModule {
    /// The declaration as Rust source, with its attributes, its visibility and
    /// the inline modules around it in the tokens.
    pub source: String,
    /// The offsets of the names of the modules in `source`, outermost first,
    /// in the file of the call.
    pub names: Vec<TextSize>,
}

/// The `mod name;` declarations in the tokens of a macro call in the place of
/// an item.
pub fn token_modules(call: &ast::MacroCall) -> Vec<MacroModule> {
    let Some(tree) = call.token_tree() else {
        return Vec::new();
    };
    let tokens: Vec<SyntaxToken> = tree
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let kind = |index: usize| tokens.get(index).map(SyntaxToken::kind);
    let text = |first: usize, last: usize| {
        let base = tree.syntax().text_range().start();
        let range = TextRange::new(
            tokens[first].text_range().start(),
            tokens[last].text_range().end(),
        );
        tree.syntax().text().slice(range - base).to_string()
    };
    let mut found = Vec::new();
    // One entry for each open brace: the head and the name offset of an inline
    // module, or `None` for another group.
    let mut open: Vec<Option<(String, TextSize)>> = Vec::new();
    let mut head = None;
    for index in 0..tokens.len() {
        match (kind(index), kind(index + 1), kind(index + 2)) {
            (Some(SyntaxKind::L_CURLY), ..) => open.push(head.take()),
            (Some(SyntaxKind::R_CURLY), ..) => {
                open.pop();
            }
            (Some(SyntaxKind::MOD_KW), Some(SyntaxKind::IDENT), Some(end)) => {
                let own = text(item_start(&tokens, index), index + 1);
                let name = tokens[index + 1].text_range().start();
                if end == SyntaxKind::L_CURLY {
                    head = Some((own, name));
                } else if end == SyntaxKind::SEMICOLON {
                    let around: Vec<&(String, TextSize)> = open.iter().flatten().collect();
                    let mut source = String::new();
                    for (head, _) in &around {
                        source.push_str(head);
                        source.push_str(" {\n");
                    }
                    source.push_str(&own);
                    source.push_str(";\n");
                    source.push_str(&"}".repeat(around.len()));
                    found.push(MacroModule {
                        source,
                        names: around.iter().map(|(_, name)| *name).chain([name]).collect(),
                    });
                }
            }
            _ => {}
        }
    }
    found
}

/// The index of the first token of the item whose `mod` keyword is at `index`:
/// before its visibility and its attributes.
fn item_start(tokens: &[SyntaxToken], index: usize) -> usize {
    let before = |at: usize| at.checked_sub(1).map(|at| (at, tokens[at].kind()));
    let mut start = index;
    match before(start) {
        Some((at, SyntaxKind::PUB_KW)) => start = at,
        Some((close, SyntaxKind::R_PAREN)) => {
            if let Some((at, SyntaxKind::PUB_KW)) = group_start(tokens, close).and_then(before) {
                start = at;
            }
        }
        _ => {}
    }
    while let Some((close, SyntaxKind::R_BRACK)) = before(start)
        && let Some((at, SyntaxKind::POUND)) = group_start(tokens, close).and_then(before)
    {
        start = at;
    }
    start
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

/// One declaration for each file that an `automod::dir!` call in the file of
/// `visit` declares. `inline` holds the names of the inline modules around the
/// call.
///
/// The macro writes plain `mod` items, and rustc looks for their files in the
/// module folder of the call. A call that compiles names that folder, so the
/// function reads the module folder and not the argument of the macro.
pub fn automod_files(workspace: &Path, visit: &Visit, inline: &[String]) -> Vec<ModuleDecl> {
    let mut folder = workspace.join(child_dir(&visit.path, visit.is_mod_rs));
    folder.extend(inline);
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|file| !AUTOMOD_SKIPS.contains(&file.as_str()))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|file| {
            let stem = file.strip_suffix(".rs")?;
            Some(ModuleDecl {
                name: stem.replace('-', "_"),
                inline_path: inline.to_vec(),
                inline_folder: None,
                path_attr: stem.contains('-').then(|| file.clone()),
                under_cfg: false,
                cfg_off: false,
                test_only: false,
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
) -> Vec<ModuleDecl> {
    let mut found = if is_automod(call) {
        automod_files(workspace, visit, inline)
    } else {
        token_modules(call)
            .iter()
            .flat_map(|module| module_files(module, visit.edition))
            .map(|decl| ModuleDecl {
                inline_path: inline.iter().chain(&decl.inline_path).cloned().collect(),
                ..decl
            })
            .collect()
    };
    for decl in &mut found {
        decl.test_only |= test_only;
    }
    found
}

/// The declarations of one `mod name;` in macro tokens, one for each file that
/// it can load.
fn module_files(module: &MacroModule, edition: Edition) -> Vec<ModuleDecl> {
    with_parsed(&module.source, edition, |file, _| {
        let chain: Vec<ast::Module> = file
            .syntax()
            .descendants()
            .filter_map(ast::Module::cast)
            .collect();
        let Some(own) = chain.last() else {
            return Vec::new();
        };
        let mut names: Vec<String> = chain
            .iter()
            .filter_map(|module| module.name())
            .map(|name| plain_name(&name))
            .collect();
        let decl = ModuleDecl {
            name: names.pop().unwrap_or_default(),
            inline_path: names,
            inline_folder: None,
            path_attr: None,
            under_cfg: true,
            cfg_off: true,
            test_only: chain
                .iter()
                .any(|module| attributes_of(module.syntax()) == AttrClass::Test),
        };
        decl.for_module(own)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The modules of the first macro call of `text`.
    fn modules(text: &str) -> Vec<MacroModule> {
        let found = with_parsed(text, Edition::CURRENT, |file, _| {
            file.syntax()
                .descendants()
                .find_map(ast::MacroCall::cast)
                .map(|call| token_modules(&call))
        });
        match found {
            Ok(Some(found)) => found,
            other => panic!("a macro call: {other:?}"),
        }
    }

    #[test]
    fn a_module_in_macro_tokens_keeps_its_attributes_and_its_inline_modules() {
        let text = "cfg_x! {\n#[cfg(test)] #[path = \"m.rs\"] pub(in crate::a) mod r#type;\n\
                    fn f() { g(); }\npub mod outer { use b::c; mod inner; mod empty {} }\nmod last; }";
        let found = modules(text);
        let sources: Vec<String> = found
            .iter()
            .map(|module| {
                module
                    .source
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(
            sources,
            [
                "#[cfg(test)] #[path = \"m.rs\"] pub(in crate::a) mod r#type;",
                "pub mod outer { mod inner; }",
                "mod last;",
            ]
        );
        let names: Vec<&str> = found
            .iter()
            .flat_map(|module| &module.names)
            .map(|offset| &text[usize::from(*offset)..][..4])
            .collect();
        assert_eq!(names, ["r#ty", "oute", "inne", "last"]);

        let files = module_files(&found[0], Edition::CURRENT);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].name, "type");
        assert_eq!(files[0].path_attr.as_deref(), Some("m.rs"));
        assert!(files[0].test_only);
        let nested = module_files(&found[1], Edition::CURRENT);
        assert_eq!(nested[0].inline_path, ["outer"]);
        assert!(!nested[0].test_only);
    }
}
