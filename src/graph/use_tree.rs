//! The flat imports of a use tree, and the conditions of a path.

use ra_ap_syntax::ast::{self, HasName, HasVisibility, VisibilityKind};
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode};

use crate::attrs::plain_name;
use crate::graph::extract::{Binding, ItemKind, UNKNOWN_CFG, Vis};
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

/// The right-hand path of a `type` alias, unwrapping parenthesized types.
pub fn alias_target_of(kind: ItemKind, node: &SyntaxNode) -> Option<Vec<String>> {
    (kind == ItemKind::TypeAlias)
        .then(|| ast::TypeAlias::cast(node.clone()))
        .flatten()
        .and_then(|alias| alias.ty())
        .and_then(|ty| type_path(&ty))
}

/// Every type path inside the right-hand type of a `type` alias.
pub fn alias_rhs_of(kind: ItemKind, node: &SyntaxNode) -> Vec<Vec<String>> {
    let Some(ty) = (kind == ItemKind::TypeAlias)
        .then(|| ast::TypeAlias::cast(node.clone()))
        .flatten()
        .and_then(|alias| alias.ty())
    else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for descendant in ty.syntax().descendants() {
        if let Some(path_ty) = ast::PathType::cast(descendant)
            && let Some(path) = path_ty.path()
        {
            let (segments, _) = path_segments(&path);
            if !segments.is_empty() {
                paths.push(segments);
            }
        }
    }
    paths
}

/// The path of a type node, unwrapping parenthesized types.
pub fn type_path(ty: &ast::Type) -> Option<Vec<String>> {
    match ty {
        ast::Type::ParenType(paren) => paren.ty().and_then(|inner| type_path(&inner)),
        ast::Type::PathType(path) => {
            let (segments, _) = path_segments(&path.path()?);
            (!segments.is_empty()).then_some(segments)
        }
        _ => None,
    }
}

/// The written visibility of an item node.
pub fn vis_of(node: &SyntaxNode) -> Vis {
    let Some(vis) = ast::AnyHasVisibility::cast(node.clone()).and_then(|owner| owner.visibility())
    else {
        return Vis::Private;
    };
    match vis.kind() {
        VisibilityKind::Pub => Vis::Public,
        VisibilityKind::PubCrate => Vis::Crate,
        VisibilityKind::PubSuper => Vis::Super,
        VisibilityKind::PubSelf => Vis::In(vec!["self".to_owned()]),
        VisibilityKind::In(path) => Vis::In(path_segments(&path).0),
    }
}

/// The segments of a path, as text, and whether it starts with `::`. A
/// qualified segment such as `<T as Trait>` ends the path before it.
pub fn path_segments(path: &ast::Path) -> (Vec<String>, bool) {
    // Most paths have one segment. The graph keeps the list, so it has no
    // spare capacity.
    let mut segments = Vec::with_capacity(1);
    let global = path
        .first_segment()
        .is_some_and(|segment| segment.coloncolon_token().is_some());
    for segment in path.segments() {
        let text = match segment.kind() {
            Some(ast::PathSegmentKind::Name(name)) => name.text().to_string(),
            Some(ast::PathSegmentKind::SelfTypeKw) => "Self".to_owned(),
            Some(ast::PathSegmentKind::SelfKw) => "self".to_owned(),
            Some(ast::PathSegmentKind::SuperKw) => "super".to_owned(),
            Some(ast::PathSegmentKind::CrateKw) => "crate".to_owned(),
            Some(ast::PathSegmentKind::Type { .. }) | None => {
                segments.clear();
                continue;
            }
        };
        segments.push(
            text.strip_prefix("r#")
                .map_or_else(|| text.clone(), str::to_owned),
        );
    }
    segments.shrink_to_fit();
    (segments, global)
}
