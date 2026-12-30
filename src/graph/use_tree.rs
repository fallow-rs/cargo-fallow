//! The flat imports of a use tree, and the conditions of a path.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::attrs::plain_name;
use crate::graph::extract::{Binding, UNKNOWN_CFG, path_segments};
use crate::graph::shared_list::SharedList;

/// The offset of the name that a leaf of a use tree binds: the name after
/// `as`, else the last segment of the path.
pub fn leaf_name_offset(leaf: &ast::UseTree) -> usize {
    let name = leaf
        .rename()
        .and_then(|rename| rename.name())
        .map(|name| name.syntax().text_range().start())
        .or_else(|| {
            leaf.path()
                .and_then(|path| path.segment())
                .map(|segment| segment.syntax().text_range().start())
        });
    usize::from(name.unwrap_or_else(|| leaf.syntax().text_range().start()))
}

/// One flat import: the path, the `::` flag, the binding and the leaf tree.
pub type FlatUse = (Vec<String>, bool, Binding, ast::UseTree);

/// Appends each import of `tree` below `prefix` to `out`.
pub fn flatten_use(
    tree: &ast::UseTree,
    prefix: &[String],
    prefix_global: bool,
    out: &mut Vec<FlatUse>,
) {
    let mut path = prefix.to_vec();
    let mut global = prefix_global;
    if let Some(own) = tree.path() {
        let (segments, own_global) = path_segments(&own);
        global |= prefix.is_empty() && own_global;
        path.extend(segments);
    } else if prefix.is_empty() && tree.coloncolon_token().is_some() {
        global = true;
    }
    if let Some(list) = tree.use_tree_list() {
        for child in list.use_trees() {
            flatten_use(&child, &path, global, out);
        }
        return;
    }
    if tree.star_token().is_some() {
        // The graph keeps the path, so it has no spare capacity.
        path.shrink_to_fit();
        out.push((path, global, Binding::Glob, tree.clone()));
        return;
    }
    // The path of `use self as name` is only `self`.
    if path.len() > 1 && path.last().is_some_and(|last| last == "self") {
        path.pop();
    }
    let binding = match tree.rename() {
        Some(rename) if rename.underscore_token().is_some() => Binding::Underscore,
        Some(rename) => match rename.name() {
            Some(name) => Binding::Name(plain_name(&name)),
            None => return,
        },
        None => match path.last() {
            Some(last) => Binding::Name(last.clone()),
            None => return,
        },
    };
    path.shrink_to_fit();
    out.push((path, global, binding, tree.clone()));
}

/// The conditions of a path at `node`, inside code with `conditions`. The graph
/// has no module for a `mod` in a block, so `self` and `super` in such a module
/// add [`UNKNOWN_CFG`].
pub fn path_conditions(conditions: &SharedList, node: &SyntaxNode, path: &[String]) -> SharedList {
    let relative = path
        .first()
        .is_some_and(|name| name == "self" || name == "super");
    let in_block_module = || {
        node.ancestors()
            .skip_while(|outer| outer.kind() != SyntaxKind::MODULE)
            .any(|outer| outer.kind() == SyntaxKind::STMT_LIST)
    };
    if relative && in_block_module() {
        conditions.extended(&[UNKNOWN_CFG.to_owned()])
    } else {
        conditions.clone()
    }
}
