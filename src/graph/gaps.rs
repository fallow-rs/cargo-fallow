//! The gaps of the graph: code that the compiler reads and that the graph does
//! not have. A rule holds each finding that such code can make wrong.

use super::extract::RefKind;
use super::{CrateId, Graph, Ref};
use crate::modules::SkippedFile;

/// The kind of a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapKind {
    /// A file that a declaration reached and that cannot be read or parsed.
    UnreadFile,
    /// An `include!` call with a path that is not a literal, or with a file
    /// that cannot be read or parsed.
    OpaqueInclude,
}

impl GapKind {
    /// The name of the gap kind in the JSON report.
    pub const fn label(self) -> &'static str {
        match self {
            Self::UnreadFile => "unread-file",
            Self::OpaqueInclude => "opaque-include",
        }
    }
}

/// Code of one crate that the graph does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    /// The kind.
    pub kind: GapKind,
    /// The crate of the code.
    pub krate: CrateId,
    /// The unread file or the file of the call, relative to the workspace root.
    pub path: String,
    /// The one-based line of the call. `None` for an unread file.
    pub line: Option<u32>,
    /// The reason.
    pub reason: String,
}

impl Gap {
    /// The gap of a file that the graph cannot read or parse.
    pub fn unread(krate: CrateId, file: SkippedFile) -> Self {
        let (kind, path, reason) = (GapKind::UnreadFile, file.path, file.reason);
        Self {
            kind,
            krate,
            path,
            line: None,
            reason,
        }
    }

    /// The gap of the file of the `include!` call `call`.
    fn included(graph: &Graph, call: &Ref) -> Self {
        Self {
            kind: GapKind::OpaqueInclude,
            krate: call.krate,
            path: graph.paths[call.file as usize].clone(),
            line: Some(call.line).filter(|line| *line > 0),
            reason: "the graph does not have the file of the `include!` call".to_owned(),
        }
    }
}

/// Adds the gap of each `include!` call whose file is not in the graph.
pub fn add_include_gaps(graph: &mut Graph) {
    let calls = graph.refs.iter();
    let gaps: Vec<Gap> = calls
        .filter(|call| matches!(&call.kind, RefKind::Macro(name) if name == "include"))
        .map(|call| Gap::included(graph, call))
        .collect();
    graph.gaps.extend(gaps);
}
