// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A client of `fingerpost-mcp`: start the server, send JSON-RPC frames, read the replies.
//!
//! Ending the server closes its stdin and then waits. Requests and replies are JSON values
//! from `serde_json`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::process_fixture::{self, utf8};

pub struct ToolBody {
    pub is_error: bool,
    pub text: String,
    pub rpc_error: bool,
}

pub struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<std::io::Result<String>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
    next_id: i64,
    reaped: bool,
}

impl Client {
    pub fn handshake(&mut self) {
        let id = self.request(
            "initialize",
            &json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "fingerpost-process-test", "version": "0.0.0"}
            }),
        );
        let response = self.read_id(id);
        let result = &response["result"];
        let info = &result["serverInfo"];
        assert_eq!(info["name"].as_str(), Some("fingerpost-mcp"));
        assert_eq!(info["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
        assert!(result["capabilities"].get("tools").is_some());
        assert_eq!(
            result["instructions"].as_str(),
            include_str!("expected/mcp_instructions.txt").strip_suffix('\n'),
            "instructions {:?}",
            result.get("instructions")
        );
        self.notify("notifications/initialized", &json!({}));
    }

    pub fn tools(&mut self) -> Value {
        let id = self.request("tools/list", &json!({}));
        self.read_id(id)
    }

    pub fn call(&mut self, name: &str, arguments: &Value) -> ToolBody {
        let id = self.send_call(name, arguments);
        tool_body(&self.read_id(id))
    }

    pub fn send_call(&mut self, name: &str, arguments: &Value) -> i64 {
        self.request("tools/call", &json!({"name": name, "arguments": arguments}))
    }

    #[cfg(unix)]
    pub fn cancel(&mut self, id: i64) {
        self.notify(
            "notifications/cancelled",
            &json!({"requestId": id, "reason": "stop"}),
        );
    }

    pub fn collect(&mut self, ids: &[i64]) -> Collected {
        let mut want: BTreeSet<i64> = ids.iter().copied().collect();
        let mut collected = Collected {
            order: Vec::new(),
            bodies: BTreeMap::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        while !want.is_empty() {
            let message = self.read_json_until(deadline);
            let Some(id) = message.get("id").and_then(Value::as_i64) else {
                continue;
            };
            if want.remove(&id) {
                collected.order.push(id);
                collected.bodies.insert(id, tool_body(&message));
            }
        }
        collected
    }

    pub fn close(mut self) -> Vec<u8> {
        drop(self.stdin.take());
        let status = process_fixture::wait_child(&mut self.child, Duration::from_secs(15));
        self.reaped = true;
        let stderr = self.stderr.take().unwrap().join().unwrap();
        assert_eq!(status.code(), Some(0), "{}", utf8(&stderr));
        stderr
    }

    fn request(&mut self, method: &str, params: &Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        id
    }

    fn notify(&mut self, method: &str, params: &Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn send(&mut self, value: &Value) {
        let mut line = serde_json::to_string(value).unwrap();
        line.push('\n');
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn read_id(&mut self, id: i64) -> Value {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let message = self.read_json_until(deadline);
            if message.get("id").and_then(Value::as_i64) == Some(id) {
                return message;
            }
        }
    }

    fn read_json_until(&mut self, deadline: Instant) -> Value {
        let line = match self
            .lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Ok(line)) => line,
            Ok(Err(error)) => panic!("read stdout: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for stdout"),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("server closed stdout"),
        };
        serde_json::from_str(line.trim_end()).unwrap_or_else(|error| panic!("{error} in {line}"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        drop(self.stdin.take());
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub struct Collected {
    pub order: Vec<i64>,
    pub bodies: BTreeMap<i64, ToolBody>,
}

/// Runs `fingerpost-mcp` with `args` and `env`. The caller handshakes.
pub fn serve(args: &[&str], env: &[(&str, &str)]) -> Client {
    let mut command = process_fixture::command(Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp")));
    command.args(args).stdin(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = process_fixture::stderr_reader(&mut child);
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.send(Err(error));
                    break;
                }
            }
        }
    });
    Client {
        child,
        stdin: Some(stdin),
        lines,
        stderr: Some(stderr),
        next_id: 1,
        reaped: false,
    }
}

#[must_use]
pub fn path_str(path: &Path) -> &str {
    path.to_str()
        .unwrap_or_else(|| panic!("path is not utf-8: {}", path.display()))
}

#[must_use]
pub fn edit_input(path: &Path, old: &str, new_text: &str) -> Value {
    json!({
        "path": path_str(path),
        "edits": [{"old": old, "new": new_text}],
    })
}

#[track_caller]
pub fn assert_parameter_rejected(body: &ToolBody) {
    assert!(!body.rpc_error, "json-rpc error: {}", body.text);
    assert!(body.is_error, "{}", body.text);
    assert!(
        body.text.contains("failed to deserialize parameters"),
        "{}",
        body.text
    );
}

#[track_caller]
pub fn assert_tool_error(body: &ToolBody, text: &str) {
    assert!(!body.rpc_error, "{}", body.text);
    assert!(body.is_error, "{}", body.text);
    assert_eq!(body.text, text);
}

fn tool_body(message: &Value) -> ToolBody {
    if message.get("error").is_some() && message.get("result").is_none() {
        return ToolBody {
            is_error: true,
            text: format!("{:?}", message["error"]),
            rpc_error: true,
        };
    }
    let result = &message["result"];
    let mut text = String::new();
    let blocks = result["content"]
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {result}"));
    for block in blocks {
        assert_eq!(block["type"].as_str(), Some("text"), "{block}");
        text.push_str(
            block["text"]
                .as_str()
                .unwrap_or_else(|| panic!("not a string: {block}")),
        );
    }
    ToolBody {
        is_error: result["isError"]
            .as_bool()
            .unwrap_or_else(|| panic!("not a bool: {result}")),
        text,
        rpc_error: false,
    }
}
