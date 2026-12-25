//! The module graphs of one thread of a run.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::cli::VisibilityOptions;
use crate::error::CliError;
use crate::graph::{self, Graph, GraphFile};
use crate::parse::Edition;
use crate::render::Progress;
use crate::runner::FileData;
use crate::source_set::{Failure, SourceSet};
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
    files: &'r SourceSet<FileData>,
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
        files: &'r SourceSet<FileData>,
    ) -> Self {
        Self {
            workspace,
            visibility,
            progress,
            files,
            graph: OnceLock::new(),
        }
    }

    /// The module graph of the workspace.
    pub fn graph(&self) -> &Graph {
        self.graph.get_or_init(|| {
            let _phase = self.progress.phase(GRAPH_PHASE);
            graph::build_from(self.workspace, &self.production(), &|path, edition| {
                graph_file(self.files, path, edition)
            })
        })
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
        let root = extended.workspace.root.as_std_path();
        let consumer_roots = crate::runner::target_roots(
            extended
                .workspace
                .members
                .iter()
                .filter(|member| member.consumer),
        );
        self.files.warm(&consumer_roots, |visit, data| {
            crate::runner::warm_modules(root, visit, data)
        });
        let module_graph =
            graph::build_from(&extended.workspace, &self.production(), &|path, edition| {
                graph_file(self.files, path, edition)
            });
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

fn graph_file(
    files: &SourceSet<FileData>,
    path: &str,
    edition: Edition,
) -> Result<GraphFile, Failure> {
    let entry = files.get(path, edition);
    match entry.as_ref() {
        Ok(data) => match &data.facts {
            Some(facts) => Ok(GraphFile {
                facts: (**facts).clone(),
                generated: data.generated,
            }),
            None => Err(Failure::Parse(data.outcome)),
        },
        Err(failure) => Err(failure.clone()),
    }
}
