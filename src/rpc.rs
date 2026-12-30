//! The JSON-RPC 2.0 messages of `mcp` and `lsp`.
//!
//! The two protocols share the messages and differ in the framing: `mcp` has
//! one message on each line, and `lsp` has a header with the length.

use std::io::{self, BufRead, Read as _};
use std::thread;

use serde_json::{Value, json};

use crate::error::{CliError, ErrorCode};

/// The text is not JSON.
pub const PARSE_ERROR: i32 = -32700;
/// The JSON is not a JSON-RPC message, or the session cannot take it now.
pub const INVALID_REQUEST: i32 = -32600;
/// The server has no such method.
pub const METHOD_NOT_FOUND: i32 = -32601;
/// The parameters do not fit the method.
pub const INVALID_PARAMS: i32 = -32602;
/// The client did not send `initialize` first.
pub const NOT_INITIALIZED: i32 = -32002;

/// The most bytes of one message. A longer message stops the session.
const MAX_MESSAGE: u64 = 64 << 20;

/// The stack of a thread that runs an analysis, the same size as the smallest
/// stack of the parser. The default of a thread is less than that of `main`.
const STACK: usize = 16 << 20;

/// One message from the client.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A message that needs an answer.
    Request {
        id: Value,
        method: String,
        /// `None` when the message has no `params`. `lsp` clients also send
        /// null.
        params: Option<Value>,
    },
    /// A message without an answer.
    Notification {
        method: String,
        params: Option<Value>,
    },
    /// The answer to a request of the server.
    Response,
    /// Bytes that are no message. The value is the answer to the client.
    Invalid(Value),
}

impl Incoming {
    /// Reads the text of one message.
    pub fn read(text: &[u8]) -> Self {
        let Ok(message) = serde_json::from_slice::<Value>(text) else {
            return Self::Invalid(error(&Value::Null, PARSE_ERROR, "The message is not JSON"));
        };
        // Another JSON value, for example a list, has none of the members.
        let mut message = if message.is_object() {
            message
        } else {
            json!({})
        };
        let version = message["jsonrpc"] == "2.0";
        let id = message.get_mut("id").map(Value::take);
        let params = message.get_mut("params").map(Value::take);
        let method = message.get("method").and_then(Value::as_str);
        let usable = id
            .as_ref()
            .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64());
        let structured = matches!(
            params,
            None | Some(Value::Null | Value::Object(_) | Value::Array(_))
        );
        let answers = message.get("result").is_some() || message.get("error").is_some();
        match (id, method) {
            (None, Some(method)) if version && structured => Self::Notification {
                method: method.to_owned(),
                params,
            },
            (Some(id), Some(method)) if version && structured && usable => Self::Request {
                id,
                method: method.to_owned(),
                params,
            },
            (Some(_), None) if answers => Self::Response,
            (id, _) => Self::Invalid(error(
                &id.filter(|_| usable).unwrap_or(Value::Null),
                INVALID_REQUEST,
                "The message is not a JSON-RPC 2.0 request",
            )),
        }
    }
}

/// The answer with the result of a request.
pub fn result(id: &Value, result: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// The answer to a request that failed.
pub fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A message from the server without an answer.
pub fn notification(method: &str, params: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// Reads one line without its line break. `None` is the end of the input.
pub fn read_line(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let read = input.take(MAX_MESSAGE + 1).read_until(b'\n', &mut line)?;
    if line.len() as u64 > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a long message"));
    }
    Ok((read > 0).then_some(line))
}

/// Reads one body after its `Content-Length` header. `None` is the end of the
/// input.
pub fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    loop {
        let Some(line) = read_line(input)? else {
            return Ok(None);
        };
        let line = line.trim_ascii();
        if line.is_empty() {
            break;
        }
        let header = String::from_utf8_lossy(line);
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<u64>().ok();
        }
    }
    let length = length
        .filter(|length| *length <= MAX_MESSAGE)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "a header without a usable Content-Length",
            )
        })?;
    let mut body = Vec::new();
    input.take(length).read_to_end(&mut body)?;
    Ok((body.len() as u64 == length).then_some(body))
}

/// Starts a thread with a stack for an analysis.
pub fn spawn<T: Send + 'static>(
    name: &str,
    run: impl FnOnce() -> T + Send + 'static,
) -> Result<thread::JoinHandle<T>, CliError> {
    thread::Builder::new()
        .name(name.to_owned())
        .stack_size(STACK)
        .spawn(run)
        .map_err(|err| {
            CliError::new(
                ErrorCode::OutputFailed,
                format!("Cannot start a thread: {err}"),
            )
        })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on a read error")]
mod tests {
    use super::*;

    #[test]
    fn frames_give_the_bodies_and_refuse_a_missing_length() {
        let text = "content-length: 2\r\nContent-Type: x\r\n\r\n{}Content-Length: 5\r\n\r\n[1]";
        let mut input = text.as_bytes();
        assert_eq!(
            read_frame(&mut input).expect("a frame"),
            Some(b"{}".to_vec())
        );
        // The input stops in the middle of the second body.
        assert_eq!(read_frame(&mut input).expect("the end"), None);
        for header in ["X: 1\r\n\r\n{}", "Content-Length: 99999999999\r\n\r\n{}"] {
            assert!(read_frame(&mut header.as_bytes()).is_err(), "{header}");
        }
    }

    #[test]
    fn a_message_that_is_no_request_is_invalid() {
        for text in [
            r#"{"jsonrpc":"2.0","id":null,"method":"a"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"a"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"a","params":4}"#,
            r#"{"id":1,"method":"a"}"#,
            "[]",
            r#"{"jsonrpc":"2.0","id":1}"#,
        ] {
            assert!(
                matches!(Incoming::read(text.as_bytes()), Incoming::Invalid(_)),
                "{text}"
            );
        }
        assert_eq!(
            Incoming::read(br#"{"jsonrpc":"2.0","id":1,"result":null}"#),
            Incoming::Response
        );
    }
}
