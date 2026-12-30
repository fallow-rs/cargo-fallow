//! The `mcp` command: the read-only commands as tools of the Model Context
//! Protocol, on stdin and stdout.
//!
//! A tool holds no rule logic. Each call becomes the arguments of a normal
//! command, and the answer is the JSON document of that command.

mod tools;

use std::any::Any;
use std::ffi::OsString;
use std::io::{self, BufRead};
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

/// Runs one command from its arguments and returns the exit code. `args`
/// starts with the binary name.
pub type Runner = fn(Vec<OsString>) -> u8;

/// The protocol versions that the server speaks, newest first. `2025-03-26`
/// is not in the list, because it requires batches.
const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];

const INSTRUCTIONS: &str = "Static analysis of one Rust workspace. Each tool only reads. Use \
    `inspect` and `guard` before an edit, `analyze` after it, and `explain` for the meaning and \
    the fix of a rule. A file path is relative to the workspace root. A relative `baseline` \
    starts at the folder where the server started.";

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
    args: Result<Vec<String>, String>,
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

/// Serves the tools until stdin ends. Calls run one at a time on a worker, so
/// the server still answers a `ping` during a long analysis.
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
                    (!pending.is_cancelled(&call.id)).then(|| answer(call.args, &common, runner));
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
                    Ok(args) => {
                        pending.lock().push((id.clone(), false));
                        // The worker takes calls until this function returns.
                        let _ = calls.send(Call { id, args });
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
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "cargo-fallow", "version": TOOL_VERSION },
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc::result(id, &json!({})),
        "tools/list" => rpc::result(id, &json!({ "tools": tools::list() })),
        _ => rpc::error(
            id,
            rpc::METHOD_NOT_FOUND,
            &format!("The server has no method `{method}`"),
        ),
    }
}

/// The command arguments of a `tools/call` request. The outer error is about
/// the request, and the inner error is about the arguments of the tool.
fn call(params: &Value) -> Result<Result<Vec<String>, String>, String> {
    let name = params["name"]
        .as_str()
        .ok_or_else(|| "`tools/call` needs the `name` of a tool".to_owned())?;
    let tool = tools::find(name).ok_or_else(|| format!("The server has no tool `{name}`"))?;
    Ok(match params.get("arguments") {
        None => tool.args(&serde_json::Map::new()),
        Some(Value::Object(arguments)) => tool.args(arguments),
        _ => Err("`arguments` is not an object".to_owned()),
    })
}

/// Runs one call and gives its result. A failed gate is a normal result: the
/// document has the verdict in `gate_outcomes`.
fn answer(args: Result<Vec<String>, String>, common: &[OsString], runner: Runner) -> Value {
    let args = match args {
        Ok(args) => args,
        Err(message) => return failure(&message),
    };
    let full = common
        .iter()
        .cloned()
        .chain(args.into_iter().map(OsString::from))
        .collect();
    let (code, text) = console::capture(|| catch_unwind(AssertUnwindSafe(|| runner(full))));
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
        }
    }

    #[test]
    fn a_panic_is_an_error_of_the_call() {
        let result = answer(Ok(Vec::new()), &[], |_| {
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
