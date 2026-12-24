//! The macros that add the code of a file to the crate with the call.
//!
//! The graph reads the file of `include!("path")`. It does not expand a macro,
//! so it does not have the file of an `include!` in a macro definition.

use rustc_hash::FxHashSet;

use crate::graph::Graph;
use crate::graph::extract::{ItemKind, RefKind};

/// `include!`, and the macros of crates outside the workspace that call it.
/// `include_proto!` is a macro of `tonic`. Read the definition of a macro before
/// you add its name.
const INCLUDE_MACROS: [&str; 2] = ["include", "include_proto"];

/// The names of the macros that add the code of a file: the names in
/// [`INCLUDE_MACROS`], and each workspace macro whose tokens name one of them,
/// also through another workspace macro. The match is by name, so it can only
/// give too much credit.
pub fn include_macros(graph: &Graph) -> FxHashSet<&str> {
    let mut names = FxHashSet::from_iter(INCLUDE_MACROS);
    loop {
        let before = names.len();
        for reference in &graph.refs {
            if let RefKind::Path { segments, .. } = &reference.kind
                && let Some(last) = segments.last()
                && names.contains(last.as_str())
                && let Some(owner) = reference.owner.map(|owner| &graph.items[owner])
                && owner.kind == ItemKind::Macro
            {
                names.insert(owner.name.as_str());
            }
        }
        if names.len() == before {
            return names;
        }
    }
}
