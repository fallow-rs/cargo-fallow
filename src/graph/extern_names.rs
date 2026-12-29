//! The names that `extern` blocks declare.

use ra_ap_syntax::ast::{self, HasName};
use ra_ap_syntax::{AstNode, SyntaxNode};

use crate::attrs::plain_name;
use crate::graph::extract::{Vis, cfg_conditions, vis_of};
use crate::graph::shared_list::SharedList;

/// A name that an `extern` block declares.
#[derive(Debug, Clone)]
pub struct ExternName {
    /// The name, without a `r#` prefix.
    pub name: String,
    /// The written visibility.
    pub vis: Vis,
    /// The `cfg` conditions on the name and on each enclosing node.
    pub cfg: SharedList,
}

/// The names in the item list of an `extern` block. `around` holds the
/// conditions of the block and of each enclosing node.
pub fn declared_names(list: &SyntaxNode, around: &SharedList) -> Vec<ExternName> {
    list.children()
        .filter_map(|node| {
            let name = ast::AnyHasName::cast(node.clone())?.name()?;
            let own =
                ast::AnyHasAttrs::cast(node.clone()).map_or_default(|owner| cfg_conditions(&owner));
            Some(ExternName {
                name: plain_name(&name),
                vis: vis_of(&node),
                cfg: around.extended(&own),
            })
        })
        .collect()
}
