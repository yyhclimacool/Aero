//! Exercise the Streamable HTTP entry point with real loopback clients.
#![cfg(debug_assertions)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use aero_core::Workspace;
use serde_json::{Value, json};
use ureq::http::{Response, StatusCode};

const LEGACY: &str = "2025-11-25";
const STATELESS: &str = "2026-07-28";
const TOKEN: &str = "fixed-test-token-used-only-on-loopback";

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Server {
    _process: Process,
    workspace: tempfile::TempDir,
    data: tempfile::TempDir,
    url: String,
    token: String,
    agent: ureq::Agent,
}

impl Server {
    fn start(token: Option<&str>) -> Self {
        let workspace = tempfile::tempdir().expect("Workspace fixture");
        let data = tempfile::tempdir().expect("app data fixture");
        std::fs::write(workspace.path().join("note.md"), "# Note\n\nAero HTTP fixture.\n").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_aero"));
        command
            .arg("--workspace")
            .arg(workspace.path())
            .args(["mcp", "--transport", "http", "--port", "0"])
            .env("AERO_DATA_DIR", data.path().canonicalize().unwrap())
            .env_remove("AERO_MCP_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(token) = token {
            command.env("AERO_MCP_TOKEN", token);
        }
        let mut process = Process(command.spawn().expect("start MCP HTTP"));
        let mut stderr = BufReader::new(process.0.stderr.take().unwrap());
        let url = startup_value(&mut stderr, "MCP Streamable HTTP: ");
        assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"), "{url}");
        let token = token.map_or_else(|| startup_value(&mut stderr, "MCP Bearer token: "), str::to_owned);
        assert!(token.len() >= 32);
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .new_agent();
        Self { _process: process, workspace, data, url, token, agent }
    }

    fn authorization(&self) -> String {
        format!("Bearer {}", self.token)
    }

    fn post(&self, message: Value, headers: &[(&str, &str)]) -> Response<ureq::Body> {
        let mut request = self
            .agent
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send(message.to_string()).expect("POST /mcp")
    }

    fn initialize(&self) -> String {
        let response = self.post(
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": LEGACY, "capabilities": {},
                    "clientInfo": {"name": "Test Host", "version": "1"}
                }
            }),
            &[("Authorization", &self.authorization())],
        );
        let session = response.headers()["mcp-session-id"].to_str().unwrap().to_owned();
        let info = result(response);
        assert_eq!(info["serverInfo"]["name"], "Aero");
        assert_eq!(info["protocolVersion"], LEGACY);
        let response = self.post(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            &legacy_headers(&session, &self.authorization()),
        );
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(response.into_body().read_to_vec().unwrap().is_empty());
        session
    }

    fn wait_for_presence(&self, extension: &str, expected: usize) {
        let workspace = Workspace::open(self.workspace.path()).unwrap();
        let directory = self.data.path().join("mcp-presence").join(workspace.id());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let count = std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|value| value == extension))
                .count();
            if count == expected {
                return;
            }
            assert!(Instant::now() < deadline, "expected {expected} {extension} leases, got {count}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn legacy_headers<'a>(session: &'a str, auth: &'a str) -> [(&'static str, &'a str); 3] {
    [("Authorization", auth), ("MCP-Session-Id", session), ("MCP-Protocol-Version", LEGACY)]
}

fn startup_value(stderr: &mut impl BufRead, prefix: &str) -> String {
    let mut line = String::new();
    stderr.read_line(&mut line).expect("read server start message");
    line.trim_end().strip_prefix(prefix).unwrap_or_else(|| panic!("MCP start: {line}")).to_owned()
}

fn result(mut response: Response<ureq::Body>) -> Value {
    let content_type = response.headers().get("content-type").and_then(|value| value.to_str().ok());
    let sse = content_type.is_some_and(|value| value.starts_with("text/event-stream"));
    let body = response.body_mut().read_to_string().expect("read MCP result");
    assert_eq!(response.status(), StatusCode::OK, "{body}");
    let message = if sse {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .find(|data| !data.trim().is_empty())
            .unwrap_or_else(|| panic!("No MCP message in SSE stream: {body}"))
    } else {
        &body
    };
    let message: Value = serde_json::from_str(message).expect("JSON-RPC message");
    assert!(message.get("error").is_none(), "{message}");
    message.get("result").unwrap_or_else(|| panic!("Missing result: {message}")).clone()
}

#[test]
fn authenticates_clients_and_manages_legacy_sessions() {
    let server = Server::start(Some(TOKEN));
    let ping = json!({"jsonrpc": "2.0", "id": 2, "method": "ping"});
    let missing = server.post(ping.clone(), &[]);
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(missing.headers()["www-authenticate"], "Bearer");
    let invalid = server.post(ping.clone(), &[("Authorization", "Bearer wrong")]);
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    let auth = server.authorization();
    for headers in [
        [("Origin", "https://browser.invalid"), ("Authorization", &auth)],
        [("Host", "non-loopback.invalid"), ("Authorization", &auth)],
    ] {
        assert_eq!(server.post(ping.clone(), &headers).status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(server.post(ping.clone(), &[("Origin", "null")]).status(), StatusCode::FORBIDDEN);
    server.wait_for_presence("client", 0);

    let session = server.initialize();
    let other_session = server.initialize();
    assert_ne!(session, other_session);
    server.wait_for_presence("client", 2);
    let stream = server
        .agent
        .get(&server.url)
        .header("Accept", "text/event-stream")
        .header("Authorization", &auth)
        .header("MCP-Protocol-Version", LEGACY)
        .header("MCP-Session-Id", &session)
        .call()
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(stream.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let headers = legacy_headers(&other_session, &auth);
    let tools = result(server.post(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}), &headers));
    assert!(tools["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "semantic_search"));
    let read = result(server.post(
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": {
            "uri": "aero://note/note.md"
        }}),
        &headers,
    ));
    assert!(read["contents"][0]["text"].as_str().unwrap().contains("Aero HTTP fixture"));
    let closed = server
        .agent
        .delete(&server.url)
        .header("Authorization", &auth)
        .header("MCP-Protocol-Version", LEGACY)
        .header("MCP-Session-Id", &session)
        .call()
        .unwrap();
    assert_eq!(closed.status(), StatusCode::ACCEPTED);
    server.wait_for_presence("client", 1);
    let ended = server.post(ping.clone(), &legacy_headers(&session, &auth));
    assert_eq!(ended.status(), StatusCode::NOT_FOUND);
    assert_eq!(result(server.post(ping, &headers)), json!({}));
    drop(stream);
}

#[test]
fn supports_stateless_json_and_queues_writes_for_review() {
    let server = Server::start(None);
    let address = server.url.trim_start_matches("http://").trim_end_matches("/mcp");
    let mut in_progress = TcpStream::connect(address).unwrap();
    write!(
        in_progress,
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: {}\r\nMCP-Protocol-Version: {STATELESS}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: 512\r\n\r\n{{",
        server.authorization()
    )
    .unwrap();
    server.wait_for_presence("request", 1);
    server.wait_for_presence("client", 0);
    drop(in_progress);
    server.wait_for_presence("request", 0);
    let response = server.post(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "create_note", "arguments": {"path": "new.md", "markdown": "# New\n"},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": STATELESS,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "Test Host", "version": "1"}
            }
        }}),
        &[
            ("Authorization", &server.authorization()),
            ("MCP-Protocol-Version", STATELESS),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "create_note"),
        ],
    );
    assert!(!response.headers().contains_key("mcp-session-id"));
    assert_eq!(response.headers()["content-type"], "application/json");
    let proposal = result(response);
    assert_eq!(proposal["structuredContent"]["status"], "pending_review", "{proposal}");
    assert!(!server.workspace.path().join("new.md").exists());
    let review = std::fs::read_dir(server.data.path().join("mcp-review")).unwrap().next().unwrap().unwrap();
    let saved = std::fs::read_dir(review.path()).unwrap().next().unwrap().unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(saved.path()).unwrap()).unwrap();
    assert_eq!(saved["path"], "new.md");
    assert_eq!(saved["client"], "MCP HTTP");
}

#[test]
fn requires_stdio_for_direct_writes_and_http_for_port() {
    let data = tempfile::tempdir().expect("app data fixture");
    for (args, expected) in [
        (
            &["--transport", "http", "--allow-direct-writes", "--client", "Test"][..],
            "--allow-direct-writes 仅适用于 stdio",
        ),
        (&["--port", "0"][..], "--port 仅适用于 --transport http"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_aero"))
            .arg("mcp")
            .args(args)
            .env("AERO_DATA_DIR", data.path().canonicalize().unwrap())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
}
