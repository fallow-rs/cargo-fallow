//! The flat imports of a use tree.

use ra_ap_syntax::AstNode;
use ra_ap_syntax::ast::{self, HasName};

use crate::attrs::plain_name;
use crate::graph::extract::{Binding, path_segments};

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
    if path.last().is_some_and(|last| last == "self") {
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
