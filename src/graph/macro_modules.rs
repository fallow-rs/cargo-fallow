//! The `mod name;` declarations in the tokens of a macro call, for example in
//! `cfg_if! { if #[cfg(unix)] { mod unix; } }`.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::attrs::{AttrClass, attributes_of, plain_name};
use crate::modules::ModuleDecl;
use crate::parse::{Edition, with_parsed};

/// The declarations in a token tree. The parser gives no items there, so each
/// group of tokens with a `mod` keyword gets its own parse. A group that is no
/// list of items gives no declaration.
pub fn declarations(tree: &SyntaxNode, edition: Edition) -> Vec<ModuleDecl> {
    let has_mod = tree
        .children_with_tokens()
        .any(|child| child.kind() == SyntaxKind::MOD_KW);
    if !has_mod {
        return tree
            .children()
            .filter(|child| child.kind() == SyntaxKind::TOKEN_TREE)
            .flat_map(|group| declarations(&group, edition))
            .collect();
    }
    let text = tree.text().to_string();
    let mut inner = text.chars();
    inner.next();
    inner.next_back();
    with_parsed(inner.as_str(), edition, |file, _| {
        declared_modules(file.syntax())
    })
    .unwrap_or_default()
}

/// The `mod name;` declarations of a list of items, also in inline modules.
fn declared_modules(root: &SyntaxNode) -> Vec<ModuleDecl> {
    let mut found = Vec::new();
    for module in root.descendants().filter_map(ast::Module::cast) {
        let Some(name) = module.name().filter(|_| module.item_list().is_none()) else {
            continue;
        };
        let around: Vec<ast::Module> = module
            .syntax()
            .ancestors()
            .filter_map(ast::Module::cast)
            .collect();
        let mut inline_path: Vec<String> = around
            .iter()
            .skip(1)
            .filter_map(|outer| outer.name().map(|name| plain_name(&name)))
            .collect();
        inline_path.reverse();
        let decl = ModuleDecl {
            name: plain_name(&name),
            inline_path,
            inline_folder: None,
            path_attr: None,
            under_cfg: true,
            cfg_off: true,
            test_only: around
                .iter()
                .any(|module| attributes_of(module.syntax()) == AttrClass::Test),
        };
        found.extend(decl.for_module(&module));
    }
    found
}
