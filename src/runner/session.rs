//! The module graphs of one thread of a run.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::cli::VisibilityOptions;
use crate::error::CliError;
use crate::files::FileScans;
use crate::graph::{self, Graph};
use crate::render::Progress;
use crate::visibility;
use crate::workspace::Workspace;

/// The phase that builds the module graph of the workspace.
const GRAPH_PHASE: &str = "Building the module graph";
/// The phase that builds the module graph with the consumer workspaces.
const CONSUMER_GRAPH_PHASE: &str = "Building the module graph with the consumers";

/// The module graphs of one thread of a run. Each graph is built at its first
/// use, and drops with the session.
pub struct Session<'r> {
    workspace: &'r Workspace,
    visibility: &'r VisibilityOptions,
    progress: Progress,
    graph: OnceLock<Graph>,
}

/// The graph that the visibility check reads.
pub struct VisibilityGraph<'s> {
    /// The module graph, with the crates of each consumer workspace.
    pub graph: Cow<'s, Graph>,
    /// The absolute manifest of each consumer workspace in the graph.
    pub consumers: Vec<PathBuf>,
}

impl<'r> Session<'r> {
    /// A session with no graph. `visibility` gives the production selection
    /// of each graph, and the consumer workspaces.
    pub const fn new(
        workspace: &'r Workspace,
        visibility: &'r VisibilityOptions,
        progress: Progress,
    ) -> Self {
        Self {
            workspace,
            visibility,
            progress,
            graph: OnceLock::new(),
        }
    }

    /// The module graph of the workspace.
    pub fn graph(&self) -> &Graph {
        self.graph.get_or_init(|| {
            let _phase = self.progress.phase(GRAPH_PHASE);
            graph::build(self.workspace, &self.production())
        })
    }

    /// Builds the module graph and gives the scans of its parse for `files`.
    /// A graph that exists gives no scan, and `files` then parses each file.
    pub fn graph_with_scans(&self) -> FileScans {
        let mut scans = FileScans::default();
        self.graph.get_or_init(|| {
            let _phase = self.progress.phase(GRAPH_PHASE);
            let (module_graph, all) = graph::build_with_scans(self.workspace, &self.production());
            scans = all;
            module_graph
        });
        scans
    }

    /// The module graph with the crates of each consumer workspace: their code
    /// counts as a use. Without a consumer it is the graph of the workspace.
    pub fn visibility_graph(&self) -> Result<VisibilityGraph<'_>, CliError> {
        let Some(extended) = visibility::consumers::extend(self.workspace, self.visibility)? else {
            return Ok(VisibilityGraph {
                graph: Cow::Borrowed(self.graph()),
                consumers: Vec::new(),
            });
        };
        let _phase = self.progress.phase(CONSUMER_GRAPH_PHASE);
        let module_graph = graph::build(&extended.workspace, &self.production());
        Ok(VisibilityGraph {
            graph: Cow::Owned(module_graph),
            consumers: extended.manifests,
        })
    }

    /// The production binaries of the graphs. Only the visibility check reads
    /// this selection.
    fn production(&self) -> graph::Production {
        graph::Production {
            bins: self.visibility.production.clone(),
        }
    }
}
