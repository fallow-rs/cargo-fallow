//! The `mcp` command: Model Context Protocol server over stdin and stdout.
//!
//! No rule logic lives here. Each tool maps to existing `cargo-fallow`
//! commands or compile-time metadata, and returns the structured JSON document.

mod resources;
mod session;
mod task_matrix;
mod tools;
mod validate;

use std::any::Any;
use std::ffi::OsString;
use std::io::{self, BufRead, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fallow_report_protocol::exit_code::{EXIT_INVALID_INPUT, EXIT_OK};
use serde_json::{Value, json};

use crate::console;
use crate::error::CliError;
use crate::report::TOOL_VERSION;
use crate::rpc::{self, Incoming};
use tools::ToolAction;

/// Runs one command from its arguments and returns the exit code. `args`
/// starts with the binary name.
pub type Runner = fn(Vec<OsString>) -> u8;

/// The protocol versions that the server speaks, newest first. `2025-03-26`
/// is not in the list, because it requires batches.
const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];

/// MCP error code for a resource URI that does not exist.
const RESOURCE_NOT_FOUND: i32 = -32002;

const INSTRUCTIONS: &str = "Static analysis of one Rust workspace. Every tool except \
    `fix_apply` is read-only. Read `cargo-fallow://tools` and `cargo-fallow://task-matrix` \
    for tool selection. Use `inspect` and `guard` before an edit, `analyze` or `audit` after \
    it, `fix_preview` before `fix_apply`, and `explain` for rule or tool guides. File paths \
    are relative to the workspace root. A relative `baseline` starts at the folder where the \
    server started.";

/// The options that each call gives to its command.
#[derive(Debug)]
pub struct Options {
    /// Path to the Cargo.toml of the workspace.
    pub manifest_path: Option<PathBuf>,
    /// The flags for `cargo metadata`, for example `--offline`.
    pub cargo_flags: Vec<String>,
}

/// One tool call that waits for the worker.
struct Call {
    id: Value,
    action: Result<ToolAction, String>,
}

/// The calls that have no answer yet, and if the client cancelled them.
#[derive(Clone, Default)]
struct Pending(Arc<Mutex<Vec<(Value, bool)>>>);

impl Pending {
    fn lock(&self) -> MutexGuard<'_, Vec<(Value, bool)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancel(&self, id: &Value) {
        for call in self.lock().iter_mut().filter(|call| call.0 == *id) {
            call.1 = true;
        }
    }

    fn is_cancelled(&self, id: &Value) -> bool {
        self.lock().iter().any(|call| call.0 == *id && call.1)
    }

    fn remove(&self, id: &Value) {
        let mut calls = self.lock();
        if let Some(index) = calls.iter().position(|call| call.0 == *id) {
            calls.remove(index);
        }
    }
}

/// Serves the tools and resources until stdin ends. Tool calls run one at a
/// time on a worker thread with a warm parse session, so the server still
/// answers `ping` and resource reads during a long analysis.
pub fn run(options: &Options, runner: Runner) -> Result<u8, CliError> {
    let mut common: Vec<OsString> = vec![
        "cargo-fallow".into(),
        "--format=json".into(),
        "--quiet".into(),
    ];
    if let Some(path) = &options.manifest_path {
        common.extend(["--manifest-path".into(), path.into()]);
    }
    common.extend(options.cargo_flags.iter().map(OsString::from));

    let pending = Pending::default();
    let (calls, queue) = channel::<Call>();
    let worker = rpc::spawn("mcp-tools", {
        let pending = pending.clone();
        move || {
            for call in queue {
                let result =
                    (!pending.is_cancelled(&call.id)).then(|| answer(call.action, &common, runner));
                let cancelled = pending.is_cancelled(&call.id);
                pending.remove(&call.id);
                if let Some(result) = result.filter(|_| !cancelled) {
                    // The reader stops when the client is gone.
                    let _ = send(&rpc::result(&call.id, &result));
                }
            }
        }
    })?;

    let outcome = serve(&mut io::stdin().lock(), &calls, &pending);
    // The worker answers the calls that wait. A panic in a call has an answer
    // already, so the join has no error to report.
    drop(calls);
    let _ = worker.join();
    outcome
}

/// Reads the messages until the input ends or the client is gone.
fn serve(
    input: &mut impl BufRead,
    calls: &Sender<Call>,
    pending: &Pending,
) -> Result<u8, CliError> {
    while let Some(text) = rpc::read_line(input).map_err(|err| CliError::output(&err))? {
        if text.trim_ascii().is_empty() {
            continue;
        }
        let reply = match Incoming::read(&text) {
            Incoming::Request {
                id,
                params: Some(params),
                ..
            } if !params.is_object() => {
                rpc::error(&id, rpc::INVALID_PARAMS, "`params` is not an object")
            }
            Incoming::Request { id, method, params } if method == "tools/call" => {
                match call(&params.unwrap_or_default()) {
                    Ok(action) => {
                        pending.lock().push((id.clone(), false));
                        // The worker takes calls until this function returns.
                        let _ = calls.send(Call { id, action });
                        continue;
                    }
                    Err(message) => rpc::error(&id, rpc::INVALID_PARAMS, &message),
                }
            }
            Incoming::Request { id, method, params } => {
                request(&id, &method, &params.unwrap_or_default())
            }
            Incoming::Notification { method, params } => {
                if method == "notifications/cancelled" {
                    pending.cancel(&params.unwrap_or_default()["requestId"]);
                }
                continue;
            }
            Incoming::Response => continue,
            Incoming::Invalid(reply) => reply,
        };
        if send(&reply).is_err() {
            break;
        }
    }
    Ok(EXIT_OK)
}

fn send(message: &Value) -> io::Result<()> {
    console::write_message(format!("{message}\n").as_bytes())
}

fn request(id: &Value, method: &str, params: &Value) -> Value {
    match method {
        "initialize" => {
            let Some(wanted) = params["protocolVersion"].as_str() else {
                return rpc::error(
                    id,
                    rpc::INVALID_PARAMS,
                    "`initialize` needs a `protocolVersion`",
                );
            };
            let version = PROTOCOLS
                .into_iter()
                .find(|version| *version == wanted)
                .unwrap_or(PROTOCOLS[0]);
            rpc::result(
                id,
                &json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {}, "resources": {} },
                    "serverInfo": { "name": "cargo-fallow", "version": TOOL_VERSION },
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc::result(id, &json!({})),
        "tools/list" => rpc::result(id, &json!({ "tools": tools::list() })),
        "resources/list" => rpc::result(id, &json!({ "resources": resources::list() })),
        "resources/templates/list" => {
            rpc::result(id, &json!({ "resourceTemplates": resources::templates() }))
        }
        "resources/read" => {
            let Some(uri) = params["uri"].as_str() else {
                return rpc::error(id, rpc::INVALID_PARAMS, "`resources/read` needs a `uri`");
            };
            match resources::read(uri) {
                Ok(payload) => rpc::result(id, &payload),
                Err(message) => rpc::error(id, RESOURCE_NOT_FOUND, &message),
            }
        }
        _ => rpc::error(
            id,
            rpc::METHOD_NOT_FOUND,
            &format!("The server has no method `{method}`"),
        ),
    }
}

/// Resolves a `tools/call` request. The outer error is about the request, and
/// the inner error is about the arguments of the tool.
fn call(params: &Value) -> Result<Result<ToolAction, String>, String> {
    let name = params["name"]
        .as_str()
        .ok_or_else(|| "`tools/call` needs the `name` of a tool".to_owned())?;
    let tool = tools::find(name).ok_or_else(|| tools::unknown_tool_error(name))?;
    match params.get("arguments") {
        None => Ok(tool.resolve(&serde_json::Map::new())),
        Some(Value::Object(arguments)) => Ok(tool.resolve(arguments)),
        Some(_) => Err("`arguments` is not an object".to_owned()),
    }
}

/// Runs one call and gives its result. A failed gate is a normal result: the
/// document has the verdict in `gate_outcomes`.
fn answer(action: Result<ToolAction, String>, common: &[OsString], runner: Runner) -> Value {
    let action = match action {
        Ok(action) => action,
        Err(message) => return failure(&message),
    };
    match action {
        ToolAction::ToolGuide(tool_name) => {
            let Some(tool) = tools::find(tool_name) else {
                return failure(&tools::unknown_tool_error(tool_name));
            };
            let document = tool.guide();
            json!({
                "content": [{ "type": "text", "text": document.to_string() }],
                "structuredContent": document,
                "isError": false,
            })
        }
        ToolAction::FixApply(plan) => run_fix_apply(&plan, common, runner),
        ToolAction::Command(args) => {
            let full = common
                .iter()
                .cloned()
                .chain(args.into_iter().map(OsString::from))
                .collect();
            run_command(full, runner)
        }
    }
}

fn run_fix_apply(plan: &Value, common: &[OsString], runner: Runner) -> Value {
    let mut temp = match tempfile::NamedTempFile::new() {
        Ok(file) => file,
        Err(err) => return failure(&format!("Cannot create a temporary plan file: {err}")),
    };
    let bytes = match serde_json::to_vec(plan) {
        Ok(bytes) => bytes,
        Err(err) => return failure(&format!("Cannot serialize fix plan: {err}")),
    };
    if let Err(err) = temp.write_all(&bytes).and_then(|()| temp.flush()) {
        return failure(&format!("Cannot write temporary plan file: {err}"));
    }
    let mut plan_flag = OsString::from("--plan=");
    plan_flag.push(temp.path().as_os_str());
    let mut full = common.to_vec();
    full.push(OsString::from("fix"));
    full.push(plan_flag);
    run_command(full, runner)
}

fn run_command(full: Vec<OsString>, runner: Runner) -> Value {
    let (code, text) =
        console::capture(|| session::run(|| catch_unwind(AssertUnwindSafe(|| runner(full)))));
    match code {
        Ok(code) => {
            let text = text.trim_end();
            let document = serde_json::from_str::<Value>(text).ok();
            let mut result = json!({
                "content": [{ "type": "text", "text": text }],
                "isError": code == EXIT_INVALID_INPUT || document.is_none(),
            });
            if let Some(document) = document {
                result["structuredContent"] = document;
            }
            result
        }
        Err(panic) => failure(&format!(
            "The analysis stopped with a defect: {}",
            panic_text(panic.as_ref())
        )),
    }
}

fn failure(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

/// The message of a panic.
fn panic_text(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("no message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_protocol_version_gets_the_newest_one() {
        for (wanted, given) in [
            ("2024-11-05", "2024-11-05"),
            ("2025-03-26", "2025-11-25"),
            ("2099-01-01", "2025-11-25"),
        ] {
            let answer = request(
                &json!(1),
                "initialize",
                &json!({ "protocolVersion": wanted }),
            );
            assert_eq!(answer["result"]["protocolVersion"], given);
            assert!(answer["result"]["capabilities"]["tools"].is_object());
            assert!(answer["result"]["capabilities"]["resources"].is_object());
        }
    }

    #[test]
    fn a_panic_is_an_error_of_the_call() {
        let result = answer(Ok(ToolAction::Command(Vec::new())), &[], |_| {
            // The text before the panic does not become part of a later answer.
            let _ = console::write_stdout("partial");
            std::panic::resume_unwind(Box::new("broken"))
        });
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["content"][0]["text"],
            "The analysis stopped with a defect: broken"
        );
        assert_eq!(console::capture(|| ()).1, "");
    }

    #[test]
    fn explain_tool_runs_in_process_without_calling_runner() {
        let result = answer(Ok(ToolAction::ToolGuide("analyze")), &[], |_| {
            panic!("runner must not be called for tool guides")
        });
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["tool"], "analyze");
    }

    #[test]
    fn a_cancelled_call_counts_only_for_its_own_id() {
        let pending = Pending::default();
        pending.lock().push((json!(1), false));
        pending.lock().push((json!("1"), false));
        pending.cancel(&json!(1));
        assert!(pending.is_cancelled(&json!(1)));
        assert!(!pending.is_cancelled(&json!("1")));
        pending.remove(&json!(1));
        assert!(!pending.is_cancelled(&json!(1)));
    }
}
