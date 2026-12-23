//! The `mod name;` declarations in the tokens of a macro call, for example in
//! `cfg_if! { if #[cfg(unix)] { mod unix; } }`.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::attrs::{AttrClass, attributes_of, module_files, plain_name};
use crate::graph::extract::{cfg_conditions, is_item_position};
use crate::modules::{InlineModule, ModuleDecl, enclosing_modules};
use crate::parse::{Edition, with_parsed};

/// The most levels of macro calls in macro tokens that the graph reads.
const MAX_MACRO_DEPTH: usize = 8;

/// A declaration in macro tokens.
#[derive(Debug, Clone)]
pub struct Declaration {
    /// The declaration.
    pub decl: ModuleDecl,
    /// The `cfg` conditions on the declaration and on each node around it in
    /// the tokens, outermost first.
    pub cfg: Vec<String>,
}

/// The place of a group of tokens: the inline modules, the `cfg` conditions
/// and the test state around it.
#[derive(Debug, Clone, Default)]
struct Place {
    outer: Vec<InlineModule>,
    cfg: Vec<String>,
    test_only: bool,
}

impl Place {
    /// The place of `node`, which is in a tree at this place.
    fn inside(&self, node: &SyntaxNode) -> Self {
        let mut around: Vec<SyntaxNode> = node.ancestors().collect();
        around.reverse();
        let mut outer = self.outer.clone();
        outer.extend(enclosing_modules(node));
        let mut cfg = self.cfg.clone();
        cfg.extend(
            around
                .iter()
                .cloned()
                .filter_map(ast::AnyHasAttrs::cast)
                .flat_map(|owner| cfg_conditions(&owner)),
        );
        Self {
            outer,
            cfg,
            test_only: self.test_only
                || around
                    .iter()
                    .any(|node| attributes_of(node) == AttrClass::Test),
        }
    }
}

/// The declarations in the token tree of the macro call `call`.
pub fn declarations(call: &SyntaxNode, tree: &SyntaxNode, edition: Edition) -> Vec<Declaration> {
    let place = Place {
        outer: enclosing_modules(call),
        ..Place::default()
    };
    in_tokens(tree, &place, edition, MAX_MACRO_DEPTH)
}

/// The declarations in a token tree. The parser gives no items there, so each
/// group of tokens with a `mod` keyword gets its own parse. A group that is no
/// list of items gives no declaration.
fn in_tokens(tree: &SyntaxNode, place: &Place, edition: Edition, depth: usize) -> Vec<Declaration> {
    let has_mod = tree
        .children_with_tokens()
        .any(|child| child.kind() == SyntaxKind::MOD_KW);
    if !has_mod {
        return tree
            .children()
            .filter(|child| child.kind() == SyntaxKind::TOKEN_TREE)
            .flat_map(|group| in_tokens(&group, place, edition, depth))
            .collect();
    }
    let text = tree.text().to_string();
    let mut inner = text.chars();
    inner.next();
    inner.next_back();
    with_parsed(inner.as_str(), edition, |file, _| {
        in_items(file.syntax(), place, edition, depth)
    })
    .unwrap_or_default()
}

/// The declarations of a list of items, also in inline modules and in the
/// macro calls of the list.
fn in_items(root: &SyntaxNode, place: &Place, edition: Edition, depth: usize) -> Vec<Declaration> {
    let mut found = Vec::new();
    for node in root.descendants() {
        if let Some(module) = ast::Module::cast(node.clone()) {
            if module.item_list().is_none() {
                found.extend(declared(&module, place));
            }
        } else if depth > 0
            && is_item_position(&node)
            && let Some(tree) =
                ast::MacroCall::cast(node.clone()).and_then(|call| call.token_tree())
        {
            let place = place.inside(&node);
            found.extend(in_tokens(tree.syntax(), &place, edition, depth - 1));
        }
    }
    found
}

fn declared(module: &ast::Module, place: &Place) -> Vec<Declaration> {
    let Some(name) = module.name() else {
        return Vec::new();
    };
    let Place {
        outer,
        cfg,
        test_only,
    } = place.inside(module.syntax());
    ModuleDecl {
        name: plain_name(&name),
        inline_path: outer.iter().map(|module| module.name.clone()).collect(),
        inline_folder: None,
        path_attr: None,
        under_cfg: true,
        cfg_off: true,
        test_only,
    }
    .for_files(&outer, &module_files(module))
    .into_iter()
    .map(|decl| Declaration {
        decl,
        cfg: cfg.clone(),
    })
    .collect()
}
