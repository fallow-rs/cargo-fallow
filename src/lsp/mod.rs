//! The `lsp` command: the findings of the combined analysis as diagnostics,
//! and the edits of `fix` as quick fixes, over the Language Server Protocol.
//!
//! The analysis reads the files on disk. An edit in the editor counts after
//! its save, the same as for `cargo check` in other servers.

mod findings;
mod uri;

use std::collections::BTreeMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use fallow_report_protocol::exit_code::{EXIT_GATE_FAILED, EXIT_OK};
use serde_json::{Value, json};

use crate::check;
use crate::console;
use crate::error::CliError;
use crate::report::TOOL_VERSION;
use crate::rpc::{self, Incoming};
use crate::runner::retained;
use crate::watch::inputs::{Inputs, Snapshot, is_cargo_setting};
use crate::watch::named_files;
use crate::workspace;
use findings::File;
use uri::Folder;

/// The files that start a new analysis when a program outside of the editor
/// changes them. The analysis itself writes `Cargo.lock` for a moment.
const WATCHED: [&str; 2] = ["**/*.rs", "**/Cargo.toml"];

/// What the main loop waits for.
enum Event {
    Message(Incoming),
    /// The input ended.
    End,
    Analyzed(Box<Outcome>),
}

/// The inputs of the last analysis. The next one runs only after a change, or
/// when the last one failed and there are none.
struct Known {
    inputs: Inputs,
    snapshot: Snapshot,
}

/// The result of one request for an analysis.
struct Outcome {
    known: Option<Known>,
    /// `Ok(None)` when no input changed.
    result: Result<Option<BTreeMap<PathBuf, File>>, String>,
    /// True when a file changed during the analysis, so it must run again.
    outdated: bool,
}

/// A file that is open in the editor.
struct Document {
    /// The URI as the client wrote it.
    uri: String,
    /// The version that the client gave to the text.
    version: Value,
    text: String,
    /// True while the text differs from the one that the analysis read. The
    /// client then has no new diagnostics, because a position can be outside
    /// of its text.
    differs: bool,
}

/// A request for the quick fixes in a range.
struct Waiting {
    id: Value,
    params: Value,
    /// The version of the file at the request. The range has no meaning in
    /// another version.
    version: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Started,
    Initialized,
    Stopped,
}

struct Server {
    options: check::Options,
    events: Sender<Event>,
    phase: Phase,
    folder: Folder,
    /// The manifest that the analysis uses. It stays when the file is missing
    /// for a moment, so that Cargo does not select another workspace.
    manifest: Option<PathBuf>,
    /// True when the client accepts a request to watch files.
    can_watch: bool,
    /// True when the client accepts a code action with an edit. Another client
    /// knows only commands, and the server has none.
    can_edit: bool,
    /// True when the client refuses an edit for an older version of a file.
    has_versions: bool,
    documents: BTreeMap<PathBuf, Document>,
    known: Option<Known>,
    files: BTreeMap<PathBuf, File>,
    running: Option<JoinHandle<()>>,
    /// True when a change came during the analysis.
    again: bool,
    /// The requests for quick fixes that came during the analysis. A save can
    /// make the known ones wrong, so the answers wait for its result.
    waiting: Vec<Waiting>,
    /// The files that the client saved since the start of the last analysis.
    saved: Vec<PathBuf>,
    /// True when the last analysis failed. The known quick fixes can be wrong.
    failed: bool,
    /// The last error, so that one cause gives one message.
    last_error: Option<String>,
}

/// Serves the editor until it sends `exit` or closes stdin. The exit code is 0
/// only after a `shutdown` request, as the protocol requires.
pub fn run(options: &check::Options) -> Result<u8, CliError> {
    let (events, queue) = channel();
    let sender = events.clone();
    // The thread waits for input until the process ends.
    rpc::spawn("lsp-input", move || {
        let mut input = io::stdin().lock();
        while let Ok(Some(text)) = rpc::read_frame(&mut input) {
            if sender.send(Event::Message(Incoming::read(&text))).is_err() {
                return;
            }
        }
        // The main loop can end before the input does.
        let _ = sender.send(Event::End);
    })?;
    let mut options = options.clone();
    if let Some(path) = &mut options.scope.baseline
        && let Ok(full) = std::path::absolute(&path)
    {
        // The analysis changes the current folder.
        *path = full;
    }
    let mut server = Server {
        events,
        phase: Phase::Started,
        folder: Folder::default(),
        manifest: options.manifest_path.clone(),
        options,
        can_watch: false,
        can_edit: false,
        has_versions: false,
        documents: BTreeMap::new(),
        known: None,
        files: BTreeMap::new(),
        running: None,
        again: false,
        waiting: Vec::new(),
        saved: Vec::new(),
        failed: false,
        last_error: None,
    };
    let outcome = server.serve(&queue);
    // The analysis puts `Cargo.lock` back in its old state at its end.
    if let Some(analysis) = server.running.take() {
        let _ = analysis.join();
    }
    // A client that closed its end of the pipe needs no error.
    outcome.or(Ok(EXIT_GATE_FAILED))
}

impl Server {
    fn serve(&mut self, queue: &Receiver<Event>) -> io::Result<u8> {
        for event in queue {
            match event {
                Event::Message(Incoming::Request { id, method, params }) => {
                    let params = params.unwrap_or_default();
                    let is_open = self.phase == Phase::Initialized;
                    if is_open && method == "textDocument/codeAction" {
                        let version = self.version(&params);
                        self.waiting.push(Waiting {
                            id,
                            params,
                            version,
                        });
                        self.answer_waiting()?;
                    } else {
                        let reply = self.request(&id, &method, &params);
                        // Each request gets its answer, also before the end.
                        self.answer_waiting()?;
                        send(&reply)?;
                    }
                }
                Event::Message(Incoming::Notification { method, .. }) if method == "exit" => break,
                Event::Message(Incoming::Notification { method, params }) => {
                    if self.phase == Phase::Initialized {
                        self.notification(&method, &params.unwrap_or_default())?;
                    }
                }
                Event::Message(Incoming::Response) => {}
                Event::Message(Incoming::Invalid(reply)) => send(&reply)?,
                Event::Analyzed(outcome) => self.analyzed(*outcome)?,
                Event::End => break,
            }
        }
        Ok(if self.phase == Phase::Stopped {
            EXIT_OK
        } else {
            EXIT_GATE_FAILED
        })
    }

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> Value {
        match (self.phase, method) {
            (Phase::Started, "initialize") => {
                self.phase = Phase::Initialized;
                rpc::result(id, &self.initialize(params))
            }
            (Phase::Started, _) => rpc::error(
                id,
                rpc::NOT_INITIALIZED,
                "The client did not send `initialize`",
            ),
            (Phase::Stopped, _) | (_, "initialize") => rpc::error(
                id,
                rpc::INVALID_REQUEST,
                "The server cannot take this request now",
            ),
            (_, "shutdown") => {
                self.phase = Phase::Stopped;
                rpc::result(id, &Value::Null)
            }
            _ => rpc::error(
                id,
                rpc::METHOD_NOT_FOUND,
                &format!("The server has no method `{method}`"),
            ),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.can_watch = params["capabilities"]["workspace"]["didChangeWatchedFiles"]["dynamicRegistration"]
            == true;
        self.can_edit =
            params["capabilities"]["textDocument"]["codeAction"]["codeActionLiteralSupport"]
                .is_object();
        self.has_versions =
            params["capabilities"]["workspace"]["workspaceEdit"]["documentChanges"] == true;
        let folders = params["workspaceFolders"].as_array().into_iter().flatten();
        let mut paths: Vec<PathBuf> = folders
            .map(|folder| &folder["uri"])
            .chain([&params["rootUri"]])
            .filter_map(|uri| uri::to_path(uri.as_str()?))
            .chain(params["rootPath"].as_str().map(PathBuf::from))
            .collect();
        // Without a folder, the folder of the process counts, as for a command.
        if paths.is_empty() {
            paths.extend(std::env::current_dir());
        }
        // The first folder with a manifest wins. A window can also hold a
        // folder without Rust code.
        let index = paths
            .iter()
            .position(|path| path.is_dir() && manifest(path).is_some());
        if !paths.is_empty() {
            self.folder = Folder::new(paths.swap_remove(index.unwrap_or(0)));
        }
        let mut capabilities = json!({
            "positionEncoding": "utf-16",
            "textDocumentSync": { "openClose": true, "change": 1, "save": true },
        });
        if self.can_edit {
            capabilities["codeActionProvider"] = json!({ "codeActionKinds": ["quickfix"] });
        }
        json!({
            "capabilities": capabilities,
            "serverInfo": { "name": "cargo-fallow", "version": TOOL_VERSION },
        })
    }

    fn notification(&mut self, method: &str, params: &Value) -> io::Result<()> {
        let document = &params["textDocument"];
        let path = document["uri"].as_str().and_then(uri::to_path);
        match (method, path) {
            ("initialized", _) => {
                if self.can_watch {
                    send(&watch_request())?;
                }
                self.analyze()?;
            }
            ("workspace/didChangeWatchedFiles", _) => self.analyze()?,
            ("textDocument/didSave", path) => {
                self.saved.extend(path);
                self.analyze()?;
            }
            ("textDocument/didOpen", Some(path)) => self.open(document, path)?,
            ("textDocument/didChange", Some(path)) => self.change(params, &path)?,
            ("textDocument/didClose", Some(path)) => self.close(&path)?,
            _ => {}
        }
        Ok(())
    }

    fn open(&mut self, document: &Value, path: PathBuf) -> io::Result<()> {
        let uri = document["uri"].as_str().unwrap_or_default().to_owned();
        let text = document["text"].as_str().unwrap_or_default().to_owned();
        // Some clients drop the diagnostics of a file that is not open.
        let mut differs = false;
        if let Some(file) = self.files.get(&path) {
            differs = !file.fits(&text);
            let shown: &[Value] = if differs { &[] } else { &file.diagnostics };
            publish(&uri, shown)?;
        }
        let document = Document {
            uri,
            version: document["version"].clone(),
            text,
            differs,
        };
        self.documents.insert(path, document);
        if self.running.is_none() {
            self.analyze()?;
        }
        Ok(())
    }

    fn change(&mut self, params: &Value, path: &Path) -> io::Result<()> {
        let text = params["contentChanges"]
            .as_array()
            .and_then(|changes| changes.last()?["text"].as_str());
        if let (Some(document), Some(text)) = (self.documents.get_mut(path), text) {
            text.clone_into(&mut document.text);
            document.version = params["textDocument"]["version"].clone();
            let file = self.files.get(path);
            let differs = file.is_some_and(|file| !file.fits(text));
            let differed = std::mem::replace(&mut document.differs, differs);
            if let Some(file) = file.filter(|_| differed && !differs) {
                publish(&document.uri, &file.diagnostics)?;
            }
        }
        Ok(())
    }

    fn close(&mut self, path: &Path) -> io::Result<()> {
        let closed = self.documents.remove(path);
        // The file can open again with the same version and other text.
        for request in &mut self.waiting {
            let uri = request.params["textDocument"]["uri"].as_str();
            if uri.and_then(uri::to_path).is_some_and(|name| name == *path) {
                request.version = None;
            }
        }
        // The text on disk counts again.
        if let (Some(document), Some(file)) = (closed, self.files.get(path))
            && document.differs
        {
            publish(&document.uri, &file.diagnostics)?;
        }
        Ok(())
    }

    /// Starts an analysis, or marks that the running one is not the last.
    fn analyze(&mut self) -> io::Result<()> {
        if self.running.is_some() {
            self.again = true;
            return Ok(());
        }
        if self.options.manifest_path.is_none() {
            let nearest = manifest(self.folder.path());
            // Both are in the folder or above it, so a longer path is nearer.
            let length = |path: &Option<PathBuf>| path.as_ref().map(|path| path.as_os_str().len());
            if length(&nearest) > length(&self.manifest) {
                self.manifest = nearest;
                self.known = None;
            }
        }
        if self.manifest.is_none() {
            let folder = self.folder.path().display();
            return self.report_error(format!("`{folder}` has no Cargo.toml in it or above it"));
        }
        // Cargo reads its configuration from the current folder, and an editor
        // can start the server in another one. The folder can also be a new
        // one with the same name. `--manifest-path` works as for a command.
        if self.options.manifest_path.is_none()
            && let Err(err) = std::env::set_current_dir(self.folder.path())
        {
            self.known = None;
            let folder = self.folder.path().display();
            return self.report_error(format!("cannot open the folder `{folder}`: {err}"));
        }
        if !self.lists_saved_files() {
            self.known = None;
        }
        self.saved.clear();
        let mut options = self.options.clone();
        options.quiet = true;
        options.manifest_path.clone_from(&self.manifest);
        let folder = self.folder.clone();
        let known = self.known.take();
        let events = self.events.clone();
        let started = rpc::spawn("lsp-analysis", move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| analyze(&options, &folder, known)))
                .unwrap_or_else(|_| Outcome {
                    known: None,
                    result: Err("The analysis stopped with a defect".to_owned()),
                    outdated: false,
                });
            // The server can stop before the analysis does.
            let _ = events.send(Event::Analyzed(Box::new(outcome)));
        });
        match started {
            Ok(handle) => {
                self.running = Some(handle);
                Ok(())
            }
            Err(err) => self.report_error(err.message),
        }
    }

    fn analyzed(&mut self, outcome: Outcome) -> io::Result<()> {
        if let Some(handle) = self.running.take() {
            // The thread sent its last value, and it catches a panic.
            let _ = handle.join();
        }
        self.known = outcome.known;
        self.again |= outcome.outdated;
        // After `shutdown`, the client expects no more messages.
        if self.phase != Phase::Initialized {
            return Ok(());
        }
        match outcome.result {
            Ok(None) => (self.failed, self.last_error) = (false, None),
            Ok(Some(files)) => {
                (self.failed, self.last_error) = (false, None);
                self.publish(files)?;
            }
            Err(message) => self.report_error(message)?,
        }
        if std::mem::take(&mut self.again) {
            self.analyze()?;
        }
        self.answer_waiting()
    }

    /// Answers the requests for quick fixes when no analysis runs, or after
    /// `shutdown`, when there are none.
    fn answer_waiting(&mut self) -> io::Result<()> {
        if self.running.is_some() && self.phase == Phase::Initialized {
            return Ok(());
        }
        for request in std::mem::take(&mut self.waiting) {
            let is_open = self.phase == Phase::Initialized;
            let actions = if is_open && self.version(&request.params) == request.version {
                self.actions(&request.params)
            } else {
                Vec::new()
            };
            send(&rpc::result(&request.id, &Value::Array(actions)))?;
        }
        Ok(())
    }

    /// The version of the open file that a request names.
    fn version(&self, params: &Value) -> Option<Value> {
        let path = uri::to_path(params["textDocument"]["uri"].as_str()?)?;
        Some(self.documents.get(&path)?.version.clone())
    }

    /// True when the list of the last analysis has each saved file. It has no
    /// ignored file and no file in a linked folder, so it cannot show that
    /// such a file did not change.
    fn lists_saved_files(&self) -> bool {
        let Some(known) = &self.known else {
            return true;
        };
        self.saved.iter().all(|path| {
            known
                .snapshot
                .paths()
                .any(|name| self.folder.client_path(&known.inputs.root.join(name)) == *path)
        })
    }

    /// Shows an error, but not the same one again.
    fn report_error(&mut self, message: String) -> io::Result<()> {
        if self.last_error.as_ref() != Some(&message) {
            show_error(&message)?;
        }
        self.last_error = Some(message);
        self.failed = true;
        Ok(())
    }

    /// Sends the diagnostics of each file whose list changed. A file without
    /// a finding now gets an empty list. An open file with another text waits
    /// until the texts are equal.
    fn publish(&mut self, files: BTreeMap<PathBuf, File>) -> io::Result<()> {
        let old = std::mem::replace(&mut self.files, files);
        let mut differed = Vec::new();
        for (path, document) in &mut self.documents {
            let file = self.files.get(path);
            let differs = file.is_some_and(|file| !file.fits(&document.text));
            if std::mem::replace(&mut document.differs, differs) {
                differed.push(path.clone());
            }
        }
        for (path, file) in &self.files {
            let same = old
                .get(path)
                .is_some_and(|old| old.diagnostics == file.diagnostics)
                && !differed.contains(path);
            let waits = self.documents.get(path).is_some_and(|open| open.differs);
            if !same && !waits {
                publish(&self.uri(path), &file.diagnostics)?;
            }
        }
        for path in old.keys().filter(|path| !self.files.contains_key(*path)) {
            publish(&self.uri(path), &[])?;
        }
        Ok(())
    }

    fn uri(&self, path: &Path) -> String {
        self.documents
            .get(path)
            .map_or_else(|| uri::from_path(path), |document| document.uri.clone())
    }

    /// The quick fixes in a range. The positions fit only the text that the
    /// analysis read, so an open file with another text has none. This includes
    /// a client that keeps the byte order mark, which moves the first line.
    fn actions(&self, params: &Value) -> Vec<Value> {
        let wants_fixes = params["context"]["only"]
            .as_array()
            .is_none_or(|kinds| kinds.iter().any(|kind| kind == "quickfix" || kind == ""));
        let found = params["textDocument"]["uri"]
            .as_str()
            .and_then(uri::to_path)
            .and_then(|path| Some((self.documents.get(&path)?, self.files.get(&path)?)))
            .filter(|(document, file)| {
                self.can_edit && !self.failed && wants_fixes && document.text == file.text
            });
        let Some((document, file)) = found else {
            return Vec::new();
        };
        let version = self.has_versions.then_some(&document.version);
        file.offers
            .iter()
            .filter_map(|offer| {
                let diagnostic = file.diagnostics.get(offer.diagnostic)?;
                overlaps(&diagnostic["range"], &params["range"])
                    .then(|| offer.action(&document.uri, version, diagnostic))
            })
            .collect()
    }
}

/// Runs the analysis when an input changed.
fn analyze(options: &check::Options, folder: &Folder, known: Option<Known>) -> Outcome {
    let failed = |err: &CliError| Outcome {
        known: None,
        result: Err(err.help.as_ref().map_or_else(
            || err.message.clone(),
            |help| format!("{} {help}", err.message),
        )),
        outdated: false,
    };
    let mut before = Snapshot::default();
    let mut current = None;
    if let Some(Known { inputs, snapshot }) = known {
        let read = inputs.read(&snapshot);
        let changes = snapshot.changes(&read);
        // The members and the ignore patterns are in the manifests.
        if changes.iter().any(|path| is_cargo_setting(path)) {
            before = read;
        } else {
            let known = Known {
                inputs,
                snapshot: read,
            };
            // A commit can change the files of `--changed-since` and no input.
            if changes.is_empty() && options.scope.changed_since.is_none() {
                return Outcome {
                    known: Some(known),
                    result: Ok(None),
                    outdated: false,
                };
            }
            current = Some(known);
        }
    }
    let known = match current {
        Some(known) => known,
        None => match Inputs::open(
            options.manifest_path.as_deref(),
            &options.cargo_flags,
            &named_files(options),
            &before,
        ) {
            Ok((inputs, snapshot)) => Known { inputs, snapshot },
            Err(err) => return failed(&err),
        },
    };
    workspace::forget_loaded();
    let (root, report) = match retained::run(|| check::execute_with_root(options)) {
        Ok(result) => result,
        Err(err) => return failed(&err),
    };
    let texts = retained::texts();
    let files = findings::convert(&report, &root, folder, |path, hash| {
        // An ignore pattern can leave a file out of the snapshot, and the run
        // does not parse a manifest.
        let parsed = texts.iter().filter(|text| text.0 == path);
        parsed
            .map(|text| text.1 == hash)
            .chain(known.snapshot.has_text(path, hash))
            .reduce(|all, same| all && same)
    });
    let is_current = known.inputs.fit_the_run()
        && known
            .inputs
            .written_in_run(&known.snapshot, &texts)
            .is_empty();
    match files.filter(|_| is_current) {
        Some(files) => Outcome {
            known: Some(known),
            result: Ok(Some(files)),
            outdated: false,
        },
        // Without known inputs, the next analysis runs in each case.
        None => Outcome {
            known: None,
            result: Ok(None),
            outdated: true,
        },
    }
}

/// The nearest `Cargo.toml` in the folder or above it.
fn manifest(folder: &Path) -> Option<PathBuf> {
    folder
        .ancestors()
        .map(|folder| folder.join("Cargo.toml"))
        .find(|path| path.is_file())
}

/// True when two ranges share a position. The ends count too.
fn overlaps(a: &Value, b: &Value) -> bool {
    let at = |position: &Value| {
        (
            position["line"].as_u64().unwrap_or(0),
            position["character"].as_u64().unwrap_or(0),
        )
    };
    at(&a["start"]) <= at(&b["end"]) && at(&b["start"]) <= at(&a["end"])
}

fn watch_request() -> Value {
    let watchers: Vec<Value> = WATCHED
        .iter()
        .map(|pattern| json!({ "globPattern": pattern }))
        .collect();
    json!({
        "jsonrpc": "2.0",
        "id": "watch-files",
        "method": "client/registerCapability",
        "params": { "registrations": [{
            "id": "watch-files",
            "method": "workspace/didChangeWatchedFiles",
            "registerOptions": { "watchers": watchers },
        }] },
    })
}

fn publish(uri: &str, diagnostics: &[Value]) -> io::Result<()> {
    send(&rpc::notification(
        "textDocument/publishDiagnostics",
        &json!({ "uri": uri, "diagnostics": diagnostics }),
    ))
}

fn show_error(message: &str) -> io::Result<()> {
    send(&rpc::notification(
        "window/showMessage",
        &json!({ "type": 1, "message": format!("cargo fallow: {message}") }),
    ))
}

fn send(message: &Value) -> io::Result<()> {
    let body = message.to_string();
    let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
    console::write_message(frame.as_bytes())
}
