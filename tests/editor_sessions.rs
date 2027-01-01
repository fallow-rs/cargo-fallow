//! Black-box tests of the commands that stay open: `watch`, `mcp` and `lsp`.
//!
//! Each test starts the binary on a small workspace and reads its answers. A
//! test waits for an answer, not for a time, and each wait has a limit.
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a session does not answer"
)]

use std::fs;
use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");

/// The most time for one answer. A good answer comes much sooner.
const LIMIT: Duration = Duration::from_secs(60);

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\nmembers = [\"helper\"]\n\n[dependencies]\n";

/// Saves a file in one step. `fs::write` first empties the file, and a session
/// that reads it at that moment gives one more answer.
fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    // The `.gitignore` of the workspace has `*.tmp`.
    let new = root.join("save.tmp");
    fs::write(&new, text).expect("write a file");
    fs::rename(new, full).expect("replace a file");
}

/// A git repository with a clean workspace: `demo`, and `helper`, which `demo`
/// does not use yet.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(root, "Cargo.toml", MANIFEST);
    write(
        root,
        "helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "helper/src/lib.rs", "");
    write(
        root,
        "src/main.rs",
        "mod util;\n\nfn main() {\n    util::greet();\n}\n",
    );
    write(root, "src/util.rs", "pub fn greet() {}\n");
    write(root, ".gitignore", "/target\n*.tmp\n");
    let output = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(output.status.success(), "{output:?}");
    dir
}

/// Declares `helper` as a dependency that no code uses.
fn add_unused_dependency(root: &Path) {
    let manifest = format!("{MANIFEST}helper = {{ path = \"helper\" }}\n");
    write(root, "Cargo.toml", &manifest);
}

fn cargo_fallow(root: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(root)
        .output()
        .expect("run the binary")
}

/// A running session. The values come from its stdout, one for each answer.
struct Session {
    child: Child,
    input: Option<ChildStdin>,
    values: Receiver<Value>,
}

impl Session {
    fn start(
        root: &Path,
        args: &[&str],
        read: impl FnOnce(BufReader<ChildStdout>, &mut dyn FnMut(Value)) + Send + 'static,
    ) -> Self {
        let mut child = Command::new(BIN)
            .args(args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the session");
        let stdout = child.stdout.take().expect("a stdout pipe");
        let input = child.stdin.take();
        let (sender, values) = channel();
        thread::spawn(move || {
            read(BufReader::new(stdout), &mut |value| {
                // The test can end before the last value.
                let _ = sender.send(value);
            });
        });
        Self {
            child,
            input,
            values,
        }
    }

    fn next(&self) -> Value {
        self.values
            .recv_timeout(LIMIT)
            .expect("the session gives a value")
    }

    /// The next value that `wanted` accepts.
    fn wait_for(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            let value = self.next();
            if wanted(&value) {
                return value;
            }
        }
    }

    fn write(&mut self, text: &str) {
        let input = self.input.as_mut().expect("an open stdin");
        input.write_all(text.as_bytes()).expect("write to stdin");
        input.flush().expect("flush stdin");
    }

    /// Closes stdin and returns the exit code and the stderr text.
    fn finish(mut self) -> (Option<i32>, String) {
        drop(self.input.take());
        let mut errors = String::new();
        let mut stderr: ChildStderr = self.child.stderr.take().expect("a stderr pipe");
        stderr.read_to_string(&mut errors).expect("read stderr");
        let status = self.child.wait().expect("the session ends");
        (status.code(), errors)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A failed test must not leave its session open. The kill of a
        // process that stopped is an error with no effect.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn rules(report: &Value) -> Vec<&str> {
    report["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .filter_map(|finding| finding["rule"].as_str())
        .collect()
}

// `watch`

/// Starts `watch` for `runs` runs. Each JSON report on stdout is one value.
fn watch(root: &Path, runs: &str) -> Session {
    let args = [
        "watch",
        "--offline",
        "--format",
        "json",
        "--no-clear",
        "--poll-interval",
        "20",
        "--max-runs",
        runs,
    ];
    Session::start(root, &args, |stdout, send| {
        let reports = serde_json::Deserializer::from_reader(stdout).into_iter::<Value>();
        for report in reports.map_while(Result::ok) {
            send(report);
        }
    })
}

#[test]
fn watch_reports_again_after_a_change_and_skips_ignored_files() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        &format!("{MANIFEST}\n[workspace.metadata.fallow.watch]\nignore = [\"generated/**\"]\n"),
    );
    write(root, "generated/deep/table.rs", "// one\n");
    let session = watch(root, "2");
    assert_eq!(rules(&session.next()), Vec::<&str>::new());

    // The two ignored files change first. Without the ignore rules, one of
    // them starts the second run, or the line of the changed files names it.
    write(root, "notes.tmp", "ignored by git\n");
    write(root, "generated/deep/table.rs", "// two\n");
    write(root, "src/orphan.rs", "fn orphan() {}\n");

    let report = session.next();
    assert_eq!(rules(&report), ["unused-file"]);
    let (code, errors) = session.finish();
    assert_eq!(code, Some(1), "{errors}");
    let changed: Vec<&str> = errors
        .lines()
        .filter(|line| line.starts_with("Changed: "))
        .collect();
    assert_eq!(changed, ["Changed: src/orphan.rs"], "{errors}");
}

#[test]
fn watch_stays_open_when_an_edit_breaks_the_manifest() {
    let dir = workspace();
    let root = dir.path();
    let session = watch(root, "4");
    assert_eq!(rules(&session.next()), Vec::<&str>::new());

    write(root, "Cargo.toml", "[package\n");
    let error = session.next();
    assert_eq!(error["code"], "CARGO_FALLOW_METADATA_FAILED", "{error}");

    let table = "[workspace.metadata.fallow.watch]\nignore = [\"!src\"]\n";
    write(root, "Cargo.toml", &format!("{MANIFEST}\n{table}"));
    let error = session.next();
    assert_eq!(error["code"], "CARGO_FALLOW_INVALID_CONFIG", "{error}");

    add_unused_dependency(root);
    assert_eq!(rules(&session.next()), ["unused-dependency"]);
    assert_eq!(session.finish().0, Some(1));
}

// `mcp`

fn mcp(root: &Path) -> Session {
    Session::start(root, &["mcp", "--offline"], |stdout, send| {
        for line in stdout.lines().map_while(Result::ok) {
            send(serde_json::from_str(&line).expect("each line is one JSON message"));
        }
    })
}

impl Session {
    fn send_line(&mut self, message: &Value) {
        self.write(&format!("{message}\n"));
    }

    fn call(&mut self, id: u32, tool: &str, arguments: &Value) -> Value {
        self.send_line(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        }));
        let answer = self.next();
        assert_eq!(answer["id"], id, "{answer}");
        answer["result"].clone()
    }
}

#[test]
fn mcp_tools_give_the_same_documents_as_the_commands() {
    let dir = workspace();
    let root = dir.path();
    add_unused_dependency(root);
    let mut session = mcp(root);
    session.send_line(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } },
    }));
    let answer = session.next();
    assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(answer["result"]["serverInfo"]["name"], "cargo-fallow");
    session.send_line(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    session.send_line(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let answer = session.next();
    let names: Vec<&str> = answer["result"]["tools"]
        .as_array()
        .expect("a list of tools")
        .iter()
        .map(|tool| {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            let name = tool["name"].as_str().expect("a name");
            let expected_read_only = name != "fix_apply";
            assert_eq!(
                tool["annotations"]["readOnlyHint"], expected_read_only,
                "{tool}"
            );
            name
        })
        .collect();
    assert_eq!(
        names,
        [
            "analyze",
            "audit",
            "inspect",
            "trace",
            "guard",
            "explain",
            "security",
            "mutation",
            "similar_code",
            "project",
            "fix_preview",
            "fix_apply",
        ]
    );

    let calls: [(&str, Value, &[&str]); 6] = [
        ("analyze", json!({}), &[]),
        (
            "analyze",
            json!({ "kind": "dead-code", "packages": ["demo"] }),
            &["dead-code", "--package", "demo"],
        ),
        (
            "inspect",
            json!({ "file": "src/util.rs" }),
            &["inspect", "--file", "src/util.rs"],
        ),
        (
            "guard",
            json!({ "files": ["src/new.rs", "src/util.rs"] }),
            &["guard", "src/new.rs", "src/util.rs"],
        ),
        (
            "trace",
            json!({ "from": "src/main.rs", "to": "src/util.rs" }),
            &["trace", "--path", "src/main.rs", "src/util.rs"],
        ),
        (
            "explain",
            json!({ "rule": "unused-dependency" }),
            &["explain", "unused-dependency"],
        ),
    ];
    for (id, (tool, arguments, args)) in (10_u32..).zip(calls) {
        let result = session.call(id, tool, &arguments);
        let mut full = vec!["--offline", "--quiet", "--format", "json"];
        full.extend(args);
        let direct = cargo_fallow(root, &full);
        let expected: Value =
            serde_json::from_slice(&direct.stdout).expect("the command writes JSON");
        assert_eq!(result["structuredContent"], expected, "{tool} {arguments}");
        assert_eq!(result["isError"], false, "{tool} {arguments}");
        let text = result["content"][0]["text"].as_str().expect("a text");
        assert_eq!(
            serde_json::from_str::<Value>(text).expect("the text is JSON"),
            expected
        );
    }
    assert_eq!(session.finish().0, Some(0));
}

#[test]
fn mcp_errors_keep_the_session_open() {
    let dir = workspace();
    let mut session = mcp(dir.path());

    session.write("{ no json\n");
    let answer = session.next();
    assert_eq!(answer["error"]["code"], -32700);
    assert_eq!(answer["id"], Value::Null);

    session.send_line(&json!({ "jsonrpc": "2.0", "id": "a", "method": "no/such" }));
    let answer = session.next();
    assert_eq!(
        (&answer["id"], &answer["error"]["code"]),
        (&json!("a"), &json!(-32601))
    );

    session.send_line(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping", "params": null }));
    assert_eq!(session.next()["error"]["code"], -32602);

    session.send_line(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "fix" },
    }));
    assert_eq!(session.next()["error"]["code"], -32602);

    // A wrong argument and an error of the command are results of the tool.
    for (id, tool, arguments, message) in [
        (4, "analyze", json!({ "output_file": "x" }), "output_file"),
        (
            5,
            "analyze",
            json!({ "only_analyses": null }),
            "only_analyses",
        ),
        (6, "explain", json!({}), "rule"),
        (7, "explain", json!({ "rule": "--help" }), "--help"),
        (
            8,
            "inspect",
            json!({ "file": "src/none.rs" }),
            "src/none.rs",
        ),
    ] {
        let result = session.call(id, tool, &arguments);
        assert_eq!(result["isError"], true, "{result}");
        let text = result["content"][0]["text"].as_str().expect("a text");
        assert!(text.contains(message), "{text}");
    }
    let result = session.call(9, "explain", &json!({ "rule": "unused-file" }));
    assert_eq!(result["isError"], false);
    assert_eq!(session.finish().0, Some(0));
}

// `lsp`

/// Starts the server in a folder that is not the workspace, as an editor can.
fn lsp() -> Session {
    let folder = std::env::temp_dir();
    Session::start(&folder, &["lsp", "--offline"], |mut stdout, send| {
        loop {
            let mut length = None;
            loop {
                let mut line = String::new();
                if stdout.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim_end().parse::<usize>().ok();
                }
            }
            let mut body = vec![0; length.expect("a Content-Length header")];
            stdout.read_exact(&mut body).expect("read the whole body");
            send(serde_json::from_slice(&body).expect("the body is JSON"));
        }
    })
}

/// The `file:` URI of a path of a temporary directory.
fn uri(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    let slash = if text.starts_with('/') { "" } else { "/" };
    format!("file://{slash}{text}")
}

impl Session {
    fn send_frame(&mut self, message: &Value) {
        let body = message.to_string();
        self.write(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    }

    fn notify(&mut self, method: &str, params: &Value) {
        self.send_frame(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn request(&mut self, id: u32, method: &str, params: &Value) -> Value {
        self.send_frame(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        self.wait_for(|value| value["id"] == id && value.get("method").is_none())
    }

    /// The diagnostics of the next publish for the file `name` that `wanted`
    /// accepts.
    fn diagnostics(&self, name: &str, wanted: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let message = self.wait_for(|value| {
            value["method"] == "textDocument/publishDiagnostics"
                && value["params"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.ends_with(name))
                && value["params"]["diagnostics"]
                    .as_array()
                    .is_some_and(|list| wanted(list))
        });
        message["params"]["diagnostics"]
            .as_array()
            .expect("a list of diagnostics")
            .clone()
    }

    fn start_lsp(&mut self, root: &Path) -> Value {
        let answer = self.request(
            1,
            "initialize",
            &json!({ "processId": null, "rootUri": uri(root), "capabilities": {
                "textDocument": { "codeAction": { "codeActionLiteralSupport": {
                    "codeActionKind": { "valueSet": ["quickfix"] },
                } } },
            } }),
        );
        self.notify("initialized", &json!({}));
        answer
    }

    fn actions(&mut self, id: u32, uri: &str, diagnostic: &Value) -> Vec<Value> {
        self.request(
            id,
            "textDocument/codeAction",
            &json!({
                "textDocument": { "uri": uri },
                "range": diagnostic["range"],
                "context": { "diagnostics": [diagnostic] },
            }),
        )["result"]
            .as_array()
            .expect("a list of actions")
            .clone()
    }
}

/// Applies the edits that a code action has for `uri`. The positions count
/// UTF-16 code units.
fn apply(action: &Value, uri: &str, text: &str) -> String {
    let edits = action["edit"]["changes"][uri]
        .as_array()
        .unwrap_or_else(|| panic!("no edit for {uri}: {action}"));
    let [edit] = edits.as_slice() else {
        panic!("expected one edit: {action}");
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let offset = |position: &Value| {
        let number = |name: &str| {
            usize::try_from(position[name].as_u64().expect("a number")).expect("a small number")
        };
        let start = text
            .split_inclusive('\n')
            .take(number("line"))
            .map(|line| line.encode_utf16().count())
            .sum::<usize>();
        start + number("character")
    };
    let (start, end) = (
        offset(&edit["range"]["start"]),
        offset(&edit["range"]["end"]),
    );
    let mut out = units[..start].to_vec();
    out.extend(edit["newText"].as_str().expect("a text").encode_utf16());
    out.extend(&units[end..]);
    String::from_utf16(&out).expect("the edit keeps valid text")
}

const UTIL: &str =
    "pub fn greet() {\n    step();\n}\nconst _C: &str = \"\u{1f980}\"; pub(crate) fn step() {}\n";

/// An item of the library and one of the binary with the same finding id and
/// the same place of the name. The keywords are on different lines.
const LIBRARY: &str =
    "pub fn go() { step(); } const _S: &str = \"first\npub(crate)\";\npub(crate)\nfn step() {}\n";
const BINARY: &str = "fn main() { step(); }\npub(crate)\n// A helper\nfn step() {}\n";

/// Two items with one path, and an item after a string with two lines.
const SHARED_PATH: &str = "pub fn greet() {\n    step();\n    last();\n}\n#[cfg(unix)]\npub(crate) fn step() {}\n#[cfg(not(unix))]\npub(crate) fn step() {}\nconst _C: &str = \"one\ntwo\"; pub(crate) fn last() {}\n";

#[test]
fn lsp_publishes_the_findings_and_clears_them_after_a_save() {
    let dir = workspace();
    let root = dir.path();
    add_unused_dependency(root);
    let mut session = lsp();
    let answer = session.request(9, "textDocument/codeAction", &json!({}));
    assert_eq!(answer["error"]["code"], -32002, "{answer}");
    let answer = session.start_lsp(root);
    assert_eq!(
        answer["result"]["capabilities"]["codeActionProvider"]["codeActionKinds"],
        json!(["quickfix"])
    );

    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read the manifest");
    let file = uri(&root.join("Cargo.toml"));
    session.notify(
        "textDocument/didOpen",
        &json!({ "textDocument": { "uri": file, "languageId": "toml", "version": 1, "text": manifest } }),
    );
    let found = session.diagnostics("Cargo.toml", |list| !list.is_empty());
    let [diagnostic] = found.as_slice() else {
        panic!("expected one diagnostic: {found:?}");
    };
    assert_eq!(diagnostic["code"], "unused-dependency");
    assert_eq!(diagnostic["source"], "cargo-fallow");
    assert_eq!(diagnostic["severity"], 1);
    assert_eq!(diagnostic["range"]["start"]["line"], 10);

    let actions = session.actions(2, &file, diagnostic);
    assert_eq!(apply(&actions[0], &file, &manifest), MANIFEST);

    // An edit that is not saved leaves the positions of the actions behind.
    session.notify(
        "textDocument/didChange",
        &json!({ "textDocument": { "uri": file, "version": 2 }, "contentChanges": [{ "text": MANIFEST }] }),
    );
    assert_eq!(session.actions(3, &file, diagnostic), Vec::<Value>::new());

    // The client gets the positions again when its text fits them again.
    session.notify(
        "textDocument/didChange",
        &json!({ "textDocument": { "uri": file, "version": 3 }, "contentChanges": [{ "text": manifest }] }),
    );
    session.diagnostics("Cargo.toml", |list| list == found);

    write(root, "Cargo.toml", MANIFEST);
    session.notify(
        "textDocument/didSave",
        &json!({ "textDocument": { "uri": file } }),
    );
    session.diagnostics("Cargo.toml", <[Value]>::is_empty);

    let answer = session.request(4, "shutdown", &Value::Null);
    assert_eq!(answer["result"], Value::Null);
    let answer = session.request(5, "textDocument/codeAction", &json!({}));
    assert_eq!(answer["error"]["code"], -32600);
    session.notify("exit", &Value::Null);
    assert_eq!(session.finish().0, Some(0));
}

#[test]
fn lsp_actions_give_the_edits_of_the_engine() {
    let dir = workspace();
    let root = dir.path();
    write(root, "src/util.rs", UTIL);
    let mut session = lsp();
    session.start_lsp(root);
    let file = uri(&root.join("src/util.rs"));
    session.notify(
        "textDocument/didOpen",
        &json!({ "textDocument": { "uri": file, "languageId": "rust", "version": 1, "text": UTIL } }),
    );
    let found = session.diagnostics("src/util.rs", |list| !list.is_empty());
    let [diagnostic] = found.as_slice() else {
        panic!("expected one diagnostic: {found:?}");
    };
    // The place is the name of the item. The crab before it is one character
    // and two UTF-16 code units.
    assert_eq!(
        diagnostic["range"]["start"],
        json!({ "line": 3, "character": 37 })
    );

    let actions = session.actions(2, &file, diagnostic);
    let [narrow, suppress] = actions.as_slice() else {
        panic!("expected two actions: {actions:?}");
    };
    let fixed = apply(narrow, &file, UTIL);
    let hidden = apply(suppress, &file, UTIL);

    let output = cargo_fallow(root, &["fix", "--yes", "--offline", "--quiet"]);
    assert!(output.status.success(), "{output:?}");
    let expected = fs::read_to_string(root.join("src/util.rs")).expect("read the file");
    assert_eq!(fixed, expected);

    write(root, "src/util.rs", &hidden);
    let output = cargo_fallow(root, &["--offline", "--quiet", "--format", "compact"]);
    assert_eq!(output.stdout, b"", "{output:?}");

    // The end of the input without `exit` is an error of the client.
    assert_eq!(session.finish().0, Some(1));
}

#[test]
fn lsp_reads_the_cargo_configuration_of_its_folder() {
    let dir = workspace();
    let root = dir.path();
    // Cargo finds the package only with the patch in the configuration.
    let manifest = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\nhelper-of-this-test = \"0.1.0\"\n";
    write(root, "Cargo.toml", manifest);
    write(
        root,
        ".cargo/config.toml",
        "[patch.crates-io]\nhelper-of-this-test = { path = \"patched\" }\n",
    );
    write(
        root,
        "patched/Cargo.toml",
        "[package]\nname = \"helper-of-this-test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(root, "patched/src/lib.rs", "");
    let mut session = lsp();
    session.start_lsp(root);
    let message = session.wait_for(|value| value.get("method").is_some());
    assert_eq!(
        message["params"]["diagnostics"][0]["code"], "unused-dependency",
        "{message}"
    );
    assert_eq!(session.finish().0, Some(1));
}

#[test]
fn lsp_actions_change_only_the_place_of_their_diagnostic() {
    let dir = workspace();
    let root = dir.path();
    write(root, "src/util.rs", SHARED_PATH);
    let mut session = lsp();
    session.start_lsp(root);
    let file = uri(&root.join("src/util.rs"));
    session.notify(
        "textDocument/didOpen",
        &json!({ "textDocument": { "uri": file, "languageId": "rust", "version": 1, "text": SHARED_PATH } }),
    );
    let found = session.diagnostics("src/util.rs", |list| !list.is_empty());
    let [first, second, last] = found.as_slice() else {
        panic!("expected three diagnostics: {found:?}");
    };
    assert_ne!(first["data"]["id"], second["data"]["id"]);
    for (id, diagnostic, line) in [(2, first, 5), (3, second, 7)] {
        let actions = session.actions(id, &file, diagnostic);
        let fixed = apply(&actions[0], &file, SHARED_PATH);
        let changed: Vec<usize> = fixed
            .lines()
            .zip(SHARED_PATH.lines())
            .enumerate()
            .filter(|(_, (new, old))| new != old)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(changed, [line], "{fixed}");
    }
    // A comment at the start of that line would be a part of the string.
    let titles: Vec<Value> = session
        .actions(4, &file, last)
        .iter()
        .map(|action| action["title"].clone())
        .collect();
    assert_eq!(titles.len(), 1, "{titles:?}");
    assert_eq!(session.finish().0, Some(1));
}

#[test]
fn lsp_actions_do_not_mix_the_library_and_the_binary() {
    let dir = workspace();
    let root = dir.path();
    fs::remove_file(root.join("src/util.rs")).expect("remove a file");
    write(root, "src/lib.rs", LIBRARY);
    write(root, "src/main.rs", BINARY);
    let mut session = lsp();
    session.start_lsp(root);
    let mut ids = Vec::new();
    for (id, name, text, line) in [(2, "src/lib.rs", LIBRARY, 2), (3, "src/main.rs", BINARY, 1)] {
        let file = uri(&root.join(name));
        session.notify(
            "textDocument/didOpen",
            &json!({ "textDocument": { "uri": file, "languageId": "rust", "version": 1, "text": text } }),
        );
        let found = session.diagnostics(name, |list| !list.is_empty());
        let step = found
            .iter()
            .find(|item| item["range"]["start"] == json!({ "line": 3, "character": 3 }))
            .unwrap_or_else(|| panic!("no diagnostic for `step`: {found:?}"));
        ids.push(step["data"]["id"].clone());
        // Another item can follow on the line, so the range is the name only.
        assert_eq!(step["range"]["end"], json!({ "line": 3, "character": 7 }));
        let actions = session.actions(id, &file, step);
        let start = &actions[0]["edit"]["changes"][&file][0]["range"]["start"];
        assert_eq!(start["line"], line, "{actions:?}");
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(session.finish().0, Some(1));
}

#[test]
fn lsp_keeps_its_workspace_when_the_manifest_is_missing_for_a_moment() {
    let dir = workspace();
    // Cargo finds this workspace above the folder of the client.
    let root = &dir.path().join("inner");
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"inner\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    );
    write(root, "src/lib.rs", "");
    write(root, "src/first.rs", "");
    write(dir.path(), "src/outer.rs", "");
    let mut session = lsp();
    session.start_lsp(root);
    session.diagnostics("inner/src/first.rs", |list| !list.is_empty());

    let changed = json!({ "changes": [] });
    let (manifest, away) = (root.join("Cargo.toml"), root.join("away"));
    fs::rename(&manifest, &away).expect("move the manifest");
    session.notify("workspace/didChangeWatchedFiles", &changed);
    let message = session.wait_for(|value| value.get("method").is_some());
    assert_eq!(message["method"], "window/showMessage", "{message}");

    fs::rename(&away, &manifest).expect("move the manifest back");
    write(root, "src/second.rs", "");
    session.notify("workspace/didChangeWatchedFiles", &changed);
    let message = session.wait_for(|value| value.get("method").is_some());
    let file = message["params"]["uri"].as_str().expect("a file");
    assert!(file.ends_with("inner/src/second.rs"), "{message}");

    // A new workspace above takes the package. The paths of a report then
    // start at another root, and the diagnostics must stay on their files.
    let text = "[package]\nname = \"inner\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    write(root, "Cargo.toml", text);
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nmembers = [\"inner\"]\n",
    );
    write(root, "src/third.rs", "");
    session.notify("workspace/didChangeWatchedFiles", &changed);
    let inner = uri(root);
    session.wait_for(|value| {
        let file = value["params"]["uri"].as_str().unwrap_or(&inner);
        let path = file.strip_prefix(&inner);
        assert!(path.is_some_and(|path| !path.contains("inner")), "{value}");
        path == Some("/src/third.rs")
    });
    assert_eq!(session.finish().0, Some(1));
}
