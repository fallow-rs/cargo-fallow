//! The module graphs of one thread of a run.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::console::Progress;
use crate::error::CliError;
use crate::graph::{self, Graph, GraphFile};
use crate::parse::{Edition, ParseOutcome};
use crate::runner::FileData;
use crate::source_set::{Failure, SourceSet};
use crate::visibility;
use crate::visibility::config::VisibilityOptions;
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
    release_first: bool,
    release_consumer: bool,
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
            release_first: true,
            release_consumer: true,
            graph: OnceLock::new(),
        }
    }

    /// Controls whether [`Self::graph`] releases cached graph facts after its
    /// parse stage. Set to `false` when a consumer graph follows in the same run.
    pub const fn release_facts_on_first_graph(mut self, release: bool) -> Self {
        self.release_first = release;
        self
    }

    /// Controls whether [`Self::visibility_graph`] releases cached graph facts.
    /// Set to `false` when [`Self::graph`] still runs afterwards.
    pub const fn release_facts_on_consumer_graph(mut self, release: bool) -> Self {
        self.release_consumer = release;
        self
    }

    /// The module graph of the workspace.
    pub fn graph(&self) -> &Graph {
        self.graph.get_or_init(|| {
            let _phase = self.progress.phase(GRAPH_PHASE);
            let root = self.workspace.root.as_std_path();
            self.build(self.workspace, root, self.release_first)
        })
    }

    /// Drops the cached workspace graph so a following consumer graph build
    /// does not keep two graphs in memory at once.
    pub fn drop_graph(&mut self) {
        let _ = self.graph.take();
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
        let module_graph = self.build(&extended.workspace, root, self.release_consumer);
        Ok(VisibilityGraph {
            graph: Cow::Owned(module_graph),
            consumers: extended.manifests,
        })
    }

    /// Builds the module graph of `workspace`. With `release`, the source set
    /// drops its facts before the assembly, so the graph takes them without a
    /// copy.
    fn build(&self, workspace: &Workspace, root: &Path, release: bool) -> Graph {
        graph::build_from(
            workspace,
            &self.production(),
            &|path, edition| graph_file(root, self.files, path, edition),
            &|| {
                if release {
                    release_facts(self.files);
                }
            },
        )
    }

    /// The production binaries of the graphs. Only the visibility check reads
    /// this selection.
    fn production(&self) -> graph::Production {
        graph::Production {
            bins: self.visibility.production.clone(),
        }
    }
}

fn release_facts(files: &SourceSet<FileData>) {
    files.for_each_loaded(|data| {
        *data
            .facts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    });
}

fn graph_file(
    root: &Path,
    files: &SourceSet<FileData>,
    path: &str,
    edition: Edition,
) -> Result<GraphFile, Failure> {
    let entry = files.get(path, edition);
    match entry.as_ref() {
        Ok(data) => {
            let cached = data
                .facts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(Arc::clone);
            if let Some(facts) = cached {
                return Ok(GraphFile {
                    facts,
                    generated: data.generated,
                });
            }
            if data.outcome != ParseOutcome::Parsed {
                return Err(Failure::Parse(data.outcome));
            }
            // Cached facts were released; re-extract on demand for any later
            // graph read.
            crate::work::count(crate::work::Work::FilesRead);
            let source = fs::read_to_string(root.join(path))
                .map_err(|err| Failure::Read(err.to_string()))?;
            let facts = graph::extract::extract(&source, edition).map_err(Failure::Parse)?;
            Ok(GraphFile {
                facts: Arc::new(facts),
                generated: data.generated,
            })
        }
        Err(failure) => Err(failure.clone()),
    }
}
