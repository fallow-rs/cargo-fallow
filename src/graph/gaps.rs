//! The gaps of the graph: code that the compiler reads and that the graph does
//! not have. A rule holds each finding that such code can make wrong.

use super::extract::RefKind;
use super::includes::include_macros;
use super::{CrateId, Graph, ModuleId, Ref};
use crate::modules::SkippedFile;

/// The kind of a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapKind {
    /// A file that a declaration reached and that cannot be read or parsed.
    UnreadFile,
    /// An `include!` call with a path that is not a literal, or with a file
    /// that cannot be read or parsed.
    OpaqueInclude,
    /// A call of a macro that adds the code of a file.
    MacroInclude,
}

impl GapKind {
    /// The name of the gap kind in the JSON report.
    pub const fn label(self) -> &'static str {
        match self {
            Self::UnreadFile => "unread-file",
            Self::OpaqueInclude => "opaque-include",
            Self::MacroInclude => "macro-include",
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
    /// The module of the call. `None` for an unread file.
    pub module: Option<ModuleId>,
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
            module: None,
            path,
            line: None,
            reason,
        }
    }

    /// The gap of the file that `call` adds. `name` is the name of the macro.
    fn included(graph: &Graph, call: &Ref, name: &str) -> Self {
        let (kind, file) = if name == "include" {
            (
                GapKind::OpaqueInclude,
                "the file of the `include!` call".to_owned(),
            )
        } else {
            (
                GapKind::MacroInclude,
                format!("the file that `{name}!` includes"),
            )
        };
        Self {
            kind,
            krate: call.krate,
            module: Some(call.module),
            path: graph.paths[call.file as usize].clone(),
            line: Some(call.line).filter(|line| *line > 0),
            reason: format!("the graph does not have {file}"),
        }
    }
}

/// Adds the gap of each macro call that adds a file which is not in the graph.
pub fn add_include_gaps(graph: &mut Graph) {
    let macros = include_macros(graph);
    let calls = graph.refs.iter().filter_map(|call| match &call.kind {
        RefKind::Macro(name) if macros.contains(name.as_str()) => {
            Some(Gap::included(graph, call, name))
        }
        _ => None,
    });
    let gaps: Vec<Gap> = calls.collect();
    graph.gaps.extend(gaps);
}
