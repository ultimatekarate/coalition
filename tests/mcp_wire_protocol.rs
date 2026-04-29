//! Full-stack integration test: spawns the real `coalition` binary as
//! a subprocess, speaks JSON-RPC 2.0 over stdin/stdout, and asserts on
//! the live responses.
//!
//! This is the one test that exercises the exact same wire protocol a
//! real MCP client (Claude Code, the Anthropic inspector, etc.) will
//! speak to Coalition. Unit tests in the adapter modules cover the
//! logic layer; this test covers the transport and rmcp framing.
//!
//! Runs against the debug-profile binary at
//! `target/debug/coalition(.exe)` — `cargo test` builds it on demand,
//! so no separate build step is needed.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use feedback::channels::Channel;
use feedback::governor::Governor;
use serde_json::{Value, json};

// ── Test harness ───────────────────────────────────────────────────────

/// A handle to a running `coalition` subprocess with its stdin/stdout
/// wired for line-oriented JSON-RPC messaging.
struct CoalitionClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl CoalitionClient {
    /// Spawn the binary. Cargo's `CARGO_BIN_EXE_coalition` env var is
    /// set automatically by `cargo test` for integration tests that
    /// live under `tests/`.
    fn spawn() -> Self {
        Self::spawn_with_state_dir(None)
    }

    /// Spawn the binary with `FEEDBACK_STATE_DIR` pointed at the
    /// supplied directory. Used by feedback tests so they don't read
    /// the developer's real `~/.claude/feedback-state/` snapshots.
    fn spawn_with_state_dir(state_dir: Option<&Path>) -> Self {
        let bin_path: PathBuf = env!("CARGO_BIN_EXE_coalition").into();
        assert!(
            bin_path.exists(),
            "coalition binary not found at {bin_path:?} — did `cargo test` build it?"
        );

        let mut cmd = Command::new(&bin_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()); // silence tracing; test asserts on stdout only
        if let Some(dir) = state_dir {
            cmd.env("FEEDBACK_STATE_DIR", dir);
        }
        let mut child = cmd.spawn().expect("failed to spawn coalition binary");

        let stdin = child.stdin.take().expect("stdin should be piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout should be piped"));

        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    /// Send a JSON-RPC request and block until a response with the
    /// matching id arrives. Skips over any server-initiated
    /// notifications that happen to land in between.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_line(&req);

        loop {
            let line = self.read_line();
            let msg: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("invalid JSON from server: {e} in {line:?}"));
            // Notifications carry no id — ignore and keep reading.
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) {
                return msg;
            }
        }
    }

    /// Send a JSON-RPC notification (no id, no response expected).
    fn notify(&mut self, method: &str, params: Value) {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_line(&msg);
    }

    fn send_line(&mut self, v: &Value) {
        let line = serde_json::to_string(v).unwrap();
        writeln!(self.stdin, "{line}").expect("write to coalition stdin");
        self.stdin.flush().expect("flush coalition stdin");
    }

    fn read_line(&mut self) -> String {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).expect("read coalition stdout");
        assert!(n > 0, "coalition closed stdout unexpectedly");
        line
    }

    /// Complete the MCP handshake: `initialize` + `notifications/initialized`.
    fn handshake(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "coalition-test", "version": "0.0.1" }
            }),
        );
        assert!(
            response.get("error").is_none(),
            "initialize returned error: {response}"
        );
        self.notify("notifications/initialized", json!({}));
        response
    }

    /// Call a tool and return the parsed `content[0].text` body, which
    /// every Coalition tool happens to be (plus a JSON-decode pass).
    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("tools/call missing result: {response}"));
        let is_error = result.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
        let content = result
            .get("content")
            .and_then(|c| c.as_array())
            .unwrap_or_else(|| panic!("tools/call result has no content: {response}"));
        let text = content[0]
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_else(|| panic!("tools/call content[0] has no text: {response}"));
        assert!(!is_error, "tool call errored: {text}");
        serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw_text": text }))
    }

    fn shutdown(mut self) {
        let _ = self.stdin.flush();
        drop(self.stdin);
        // Give the process a moment to exit cleanly after stdin close.
        std::thread::sleep(Duration::from_millis(50));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ── Tests ──────────────────────────────────────────────────────────────

#[test]
fn initialize_returns_protocol_version_and_server_info() {
    let mut client = CoalitionClient::spawn();
    let response = client.handshake();
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], "2024-11-05");
    assert_eq!(result["serverInfo"]["name"], "coalition");
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["instructions"].is_string());
    client.shutdown();
}

#[test]
fn tools_list_exposes_all_nine_tools() {
    let mut client = CoalitionClient::spawn();
    client.handshake();
    let response = client.request("tools/list", json!({}));
    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools must be an array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();

    // 7 original tools + 2 safe extensions:
    //   - basis_violation_clusters: groups basis violations by (code, file)
    //     to surface structural patterns rather than point fixes
    //   - feedback_blocks: reads the feedback-hook's append-only block
    //     telemetry log for after-the-fact calibration review
    assert_eq!(tools.len(), 9, "expected 9 tools, got: {names:?}");
    for expected in [
        "basis_check",
        "basis_spec_summary",
        "basis_violation_clusters",
        "idiom_infer",
        "idiom_check",
        "idiom_context",
        "feedback_evaluate",
        "feedback_status",
        "feedback_blocks",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected} in {names:?}"
        );
    }
    // Drift guard: feedback_record was removed in the anti-drift
    // redesign — Coalition's feedback surface is strictly read-only
    // now, with all writes owned by the harness-side feedback-hook.
    assert!(
        !names.contains(&"feedback_record"),
        "feedback_record must NOT be exposed; the agent cannot mutate Governor state"
    );

    // Every tool must have a schema with at least the required fields.
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        assert!(
            schema.is_object(),
            "tool {name} has no inputSchema: {tool}"
        );
        assert_eq!(schema["type"], "object", "tool {name} schema is not object");
    }

    client.shutdown();
}

#[test]
fn basis_check_returns_real_check_result() {
    let mut client = CoalitionClient::spawn();
    client.handshake();

    // Point basis_check at Coalition's own source tree.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let spec_path = format!("{manifest_dir}/basis.yaml");
    let result = client.call_tool(
        "basis_check",
        json!({ "spec_path": spec_path, "root": manifest_dir }),
    );

    // Shape assertions against the CheckResult Serialize contract.
    assert!(result.get("version").is_some(), "missing version: {result}");
    assert!(result.get("timestamp").is_some(), "missing timestamp: {result}");
    let axes = result["axes_checked"]
        .as_array()
        .expect("axes_checked must be array");
    assert_eq!(axes.len(), 4, "all four axes should run");

    // Coalition is self-governing — should be clean.
    let total = result["summary"]["total"].as_u64().unwrap_or(u64::MAX);
    assert_eq!(
        total, 0,
        "Coalition is not self-governing! Violations: {:#?}",
        result["violations"]
    );

    client.shutdown();
}

#[test]
fn basis_spec_summary_returns_layer_graph() {
    let mut client = CoalitionClient::spawn();
    client.handshake();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let spec_path = format!("{manifest_dir}/basis.yaml");
    let result = client.call_tool("basis_spec_summary", json!({ "spec_path": spec_path }));

    assert!(result.get("governance").is_some(), "missing governance: {result}");
    let layers = result
        .get("layers")
        .and_then(|l| l.as_object())
        .expect("layers must be an object");

    // Every internal layer Coalition declares must appear.
    for expected in [
        "dictionary",
        "basis-adapter",
        "idiom-adapter",
        "feedback-adapter",
        "mcp-server",
    ] {
        assert!(
            layers.contains_key(expected),
            "missing layer {expected} in spec summary"
        );
    }

    client.shutdown();
}

#[test]
fn feedback_evaluate_reads_pressure_from_disk_state_file() {
    // Anti-drift contract: the agent cannot inject pressure via MCP.
    // The only way pressure reaches `feedback_evaluate` is for the
    // harness-side hook to have written a snapshot file. This test
    // simulates the hook by writing a snapshot directly, then proves
    // the running MCP server reads it back over the wire.
    let dir = tempfile::tempdir().expect("tempdir");

    // Hand-build a Governor with high error pressure and persist it
    // exactly the way the hook would (.json file in the state dir,
    // serialized via the same `snapshot()` API the hook uses).
    let mut gov = Governor::from_defaults();
    gov.record_impulse(Channel::Error, 3.0);
    let snap = gov.snapshot();
    let bytes = serde_json::to_vec_pretty(&snap).expect("serialize");
    std::fs::write(dir.path().join("session-test.json"), bytes).expect("write snapshot");

    let mut client = CoalitionClient::spawn_with_state_dir(Some(dir.path()));
    client.handshake();

    let verdict = client.call_tool("feedback_evaluate", json!({ "tool_name": "Read" }));
    let observed = verdict["snapshot"]["values"][Channel::Error.index()]
        .as_f64()
        .unwrap();
    assert!(
        observed > 2.5,
        "evaluate must surface disk-recorded error pressure, got {observed}"
    );
    assert_eq!(verdict["tool_name"], "Read");
    // 3.0 on error alone is below the deny threshold — verdict should
    // still come back Allow, but the snapshot must show the pressure.
    assert_eq!(verdict["decision"], "Allow");

    client.shutdown();
}

#[test]
fn feedback_status_returns_disk_snapshot() {
    // Companion to feedback_evaluate — feedback_status must surface
    // the same on-disk snapshot through the wire, with the additional
    // `state_file_present: true` flag.
    let dir = tempfile::tempdir().expect("tempdir");

    let mut gov = Governor::from_defaults();
    gov.record_impulse(Channel::Context, 1500.0);
    gov.record_cost(0.05);
    let snap = gov.snapshot();
    let bytes = serde_json::to_vec_pretty(&snap).expect("serialize");
    std::fs::write(dir.path().join("session-status.json"), bytes).expect("write snapshot");

    let mut client = CoalitionClient::spawn_with_state_dir(Some(dir.path()));
    client.handshake();

    let status = client.call_tool("feedback_status", json!({}));
    assert_eq!(status["state_file_present"], true);
    let context_value = status["channel_values"][Channel::Context.index()]
        .as_f64()
        .unwrap();
    assert!(
        context_value > 1000.0,
        "context channel should reflect on-disk impulse, got {context_value}"
    );
    let cost = status["cumulative_cost"].as_f64().unwrap();
    assert!(
        (cost - 0.05).abs() < 1e-9,
        "cumulative_cost should round-trip through the wire, got {cost}"
    );
    // Channel labels are part of the contract — Coalition pins the
    // index ordering so clients can decode `channel_values` without
    // pulling in the feedback crate.
    let names = status["channel_names"].as_array().unwrap();
    assert_eq!(names[0], "context");
    assert_eq!(names[2], "error");

    client.shutdown();
}

#[test]
fn feedback_status_reports_baseline_when_no_state_file() {
    // Fresh session before any PreToolUse has fired: the state dir
    // exists but is empty. The status tool must still return a
    // structurally valid response with `state_file_present: false`,
    // not error out — otherwise the agent's first `feedback_status`
    // call in any new session would fail.
    let dir = tempfile::tempdir().expect("tempdir");

    let mut client = CoalitionClient::spawn_with_state_dir(Some(dir.path()));
    client.handshake();

    let status = client.call_tool("feedback_status", json!({}));
    assert_eq!(status["state_file_present"], false);
    let values = status["channel_values"].as_array().unwrap();
    assert_eq!(values.len(), 5);
    for v in values {
        assert_eq!(v.as_f64().unwrap(), 0.0);
    }
    assert_eq!(status["cumulative_cost"].as_f64().unwrap(), 0.0);

    client.shutdown();
}

#[test]
fn calling_unknown_tool_returns_error() {
    let mut client = CoalitionClient::spawn();
    client.handshake();

    let response = client.request(
        "tools/call",
        json!({ "name": "does_not_exist", "arguments": {} }),
    );
    assert!(
        response.get("error").is_some()
            || response["result"]["isError"].as_bool() == Some(true),
        "calling unknown tool should return an error: {response}"
    );

    client.shutdown();
}
