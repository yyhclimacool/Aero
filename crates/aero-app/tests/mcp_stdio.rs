//! Exercise the published MCP entry point and its stdout framing.
#![cfg(debug_assertions)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aero_core::Workspace;
use aero_index::Indexer;
use serde_json::{Value, json};

fn isolate_native_processes() -> MutexGuard<'static, ()> {
    // Concurrent subprocess spawns can inherit the engine's lock descriptors from another test.
    static NATIVE_PROCESSES: Mutex<()> = Mutex::new(());
    NATIVE_PROCESSES.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Client {
    process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    sequence: u64,
}

impl Client {
    fn start(workspace: &Path, data: &Path, direct: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aero"));
        command
            .args(["--workspace"])
            .arg(workspace)
            .args(["mcp", "--client", "Integration"])
            .env("AERO_DATA_DIR", data.canonicalize().expect("canonical app data"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if direct {
            command.arg("--allow-direct-writes");
        }
        let mut process = command.spawn().expect("spawn Aero MCP");
        let input = process.stdin.take().expect("child stdin");
        let output = BufReader::new(process.stdout.take().expect("child stdout"));
        let mut client = Self { process, input, output, sequence: 0 };
        let initialized = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "Test Host", "version": "0"}
            }),
        );
        assert_eq!(initialized["serverInfo"]["name"], "Aero");
        client.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").expect("send MCP message");
        self.input.flush().expect("flush MCP message");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.sequence += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert_ne!(
                self.output.read_line(&mut line).expect("read MCP response"),
                0,
                "MCP EOF for {method}"
            );
            let response: Value =
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("MCP stdout {line:?}: {e}"));
            if response["id"] == self.sequence {
                assert!(response.get("error").is_none(), "{method}: {response}");
                return response["result"].clone();
            }
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn searches_saved_index_while_desktop_owns_it() {
    let _isolation = isolate_native_processes();
    let notes = tempfile::tempdir().expect("Workspace fixture");
    let data = tempfile::tempdir().expect("app data fixture");
    std::fs::write(notes.path().join("note.md"), "# Note\n\nShared index token\n").expect("note");
    let workspace = Arc::new(Workspace::open(notes.path()).expect("open Workspace"));
    let mut owner = Indexer::open(workspace.clone(), &data.path().join("index")).expect("desktop index");
    let report = owner.sync_all(|_, _| {});
    assert!(report.errors.is_empty(), "{report:?}");
    let mut client = Client::start(notes.path(), data.path(), false);
    let response = client.tool("search_notes", json!({"query": "token"}));
    assert_eq!(response["structuredContent"]["hits"][0]["path"], "note.md", "{response}");
    drop(client);
    drop(owner);
    let mut owner = Indexer::open(workspace, &data.path().join("index")).expect("reopen desktop index");
    let report = owner.sync_all(|_, _| {});
    assert_eq!((report.indexed, report.unchanged), (0, 1), "{report:?}");
}

#[test]
fn serves_tools_resources_and_reviews_writes_by_default() {
    let _isolation = isolate_native_processes();
    let workspace = tempfile::tempdir().expect("Workspace fixture");
    let data = tempfile::tempdir().expect("app data fixture");
    let path = workspace.path().join("target.md");
    let original = "# Target\n\nRust language #research ^anchor\n\nThis block remains.\n";
    std::fs::write(&path, original).expect("target note");
    std::fs::write(workspace.path().join("source.md"), "See [[target#^anchor]].\n").expect("source note");
    let mut client = Client::start(workspace.path(), data.path(), false);
    let list = client.request("tools/list", json!({}));
    let id = Workspace::open(workspace.path()).expect("Workspace").id().to_owned();
    let directory = data.path().join("mcp-presence").join(id);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let live = std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "client"))
            .filter_map(|entry| std::fs::File::open(entry.path()).ok())
            .filter(|file| matches!(file.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
            .count();
        if live == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "expected one online stdio client, got {live}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let tools = list["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 10);
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "semantic_search" && tool["annotations"]["readOnlyHint"] == true)
    );
    let notes = client.tool("list_notes", json!({"limit": 1}));
    assert_eq!(notes["structuredContent"]["next_offset"], 1);
    let block = client.tool("read_block", json!({"note": "target.md", "block": "^anchor"}));
    assert!(block["structuredContent"]["text"].as_str().expect("text").contains("Rust language"));
    let hits = client.tool("search_notes", json!({"query": "Rust"}));
    assert_eq!(hits["structuredContent"]["hits"][0]["path"], "target.md");
    let links = client.tool("get_backlinks", json!({"note": "target.md", "block": "anchor"}));
    assert_eq!(links["structuredContent"]["matched"], 1);
    let tags = client.tool("get_tags", json!({}));
    assert_eq!(tags["structuredContent"]["tags"][0]["tag"], "research");
    let resource = client.request("resources/read", json!({"uri": "aero://block/target.md/anchor"}));
    assert!(resource["contents"][0]["text"].as_str().expect("Markdown content").contains("Rust language"));
    let response =
        client.tool("replace_block", json!({"note": "target.md", "block": "anchor", "markdown": "Updated"}));
    assert_eq!(response["structuredContent"]["status"], "pending_review", "{response}");
    let response = client.tool("create_note", json!({"path": "new.md", "markdown": "# New\n"}));
    assert_eq!(response["structuredContent"]["status"], "pending_review", "{response}");
    assert_eq!(std::fs::read_to_string(path).expect("saved source"), original);
    assert!(!workspace.path().join("new.md").exists());
    let directories = std::fs::read_dir(data.path().join("mcp-review")).expect("queued reviews");
    let count = directories
        .flat_map(|entry| std::fs::read_dir(entry.expect("workspace").path()).expect("reviews"))
        .count();
    assert_eq!(count, 2);
}

#[test]
fn semantic_search_uses_saved_preferences_and_never_downloads() {
    let _isolation = isolate_native_processes();
    let notes = tempfile::tempdir().expect("Workspace fixture");
    let data = tempfile::tempdir().expect("app data fixture");
    let mut client = Client::start(notes.path(), data.path(), false);
    let args = json!({"query": "Find ideas for dinner"});
    let disabled = client.tool("semantic_search", args.clone());
    assert_eq!(disabled["isError"], true, "{disabled}");
    assert!(disabled["content"][0]["text"].as_str().unwrap().contains("尚未启用"), "{disabled}");

    std::fs::write(
        data.path().join("search.toml"),
        "semantic_enabled = true\nallow_model_downloads = true\n",
    )
    .unwrap();
    let missing = client.tool("semantic_search", args);
    assert_eq!(missing["isError"], true, "{missing}");
    assert!(missing["content"][0]["text"].as_str().unwrap().contains("本地模型不可用"), "{missing}");
    assert!(!data.path().join("models").exists());
    assert!(!data.path().join("index").exists());
    let tag_only = client.tool("semantic_search", json!({"query": "#recipes"}));
    assert_eq!(tag_only["isError"], true, "{tag_only}");
    assert!(tag_only["content"][0]["text"].as_str().unwrap().contains("search_notes"), "{tag_only}");
}

#[test]
#[ignore = "requires the already installed pinned model in AERO_EMBEDDING_TEST_ROOT"]
fn semantic_search_with_installed_model_and_live_index() {
    use aero_embedding::{LocalEmbedder, MODEL_ID, model_dir};
    use aero_index::semantic::SemanticIndex;

    let _isolation = isolate_native_processes();
    let model_root = std::env::var_os("AERO_EMBEDDING_TEST_ROOT").expect("test model root");
    let notes = tempfile::tempdir().expect("Workspace fixture");
    let data = tempfile::tempdir().expect("app data fixture");
    let models = data.path().canonicalize().expect("canonical app data").join("models");
    let destination = model_dir(&models);
    std::fs::create_dir_all(&destination).unwrap();
    for name in ["manifest", "LICENSE", "model_int8.onnx", "tokenizer.json"] {
        std::fs::copy(model_dir(Path::new(&model_root)).join(name), destination.join(name)).unwrap();
    }
    // The installed model is usable with downloads turned off and indexing paused.
    std::fs::write(data.path().join("search.toml"), "semantic_enabled = true\nindexing_paused = true\n")
        .unwrap();
    std::fs::write(
        notes.path().join("cats.md"),
        "Domestic felines spend much of the day asleep. #animals/pets\n",
    )
    .unwrap();
    std::fs::write(notes.path().join("space.md"), "Saturn's rings are mostly water ice. #science\n").unwrap();
    let workspace = Arc::new(Workspace::open(notes.path()).unwrap());
    let mut writer = SemanticIndex::open(
        workspace.clone(),
        &data.path().join("index"),
        MODEL_ID,
        aero_embedding::DIMENSION,
    )
    .unwrap();
    let mut model = LocalEmbedder::load(&models).unwrap();
    for path in workspace.notes().unwrap() {
        let plan = writer.prepare_note(&path).unwrap().unwrap();
        let texts: Vec<_> = plan.chunks.iter().map(|chunk| chunk.text.clone()).collect();
        assert!(writer.commit_note(&plan, &model.embed(&texts, false).unwrap()).unwrap());
    }
    drop(model);
    let mut client = Client::start(notes.path(), data.path(), false);
    let ranked = client.tool("semantic_search", json!({"query": "Why do cats nap so often?", "limit": 1}));
    assert_eq!(ranked["structuredContent"]["hits"][0]["path"], "cats.md", "{ranked}");
    assert_eq!(ranked["structuredContent"]["model"], MODEL_ID);
    let filtered = client.tool(
        "semantic_search",
        json!({"query": "animals", "path": "space.md", "tags": ["#Science"], "exclude_tags": ["animals"]}),
    );
    assert_eq!(filtered["structuredContent"]["hits"].as_array().unwrap().len(), 1, "{filtered}");
    assert_eq!(filtered["structuredContent"]["hits"][0]["path"], "space.md");
    assert_eq!(writer.stats(), (2, 2));
}

#[test]
fn direct_scope_preserves_block_id_line_endings_and_workspace_boundary() {
    let _isolation = isolate_native_processes();
    let workspace = tempfile::tempdir().expect("Workspace fixture");
    let data = tempfile::tempdir().expect("app data fixture");
    let path = workspace.path().join("target.md");
    std::fs::write(&path, "\u{feff}# Target\r\n\r\nOriginal ^anchor\r\n\r\nUntouched\r\n")
        .expect("target note");
    let mut client = Client::start(workspace.path(), data.path(), true);
    let response =
        client.tool("replace_block", json!({"note": "target.md", "block": "anchor", "markdown": "Replaced"}));
    assert_eq!(response["structuredContent"]["status"], "applied", "{response}");
    assert_eq!(
        std::fs::read_to_string(&path).expect("saved target"),
        "\u{feff}# Target\r\n\r\nReplaced ^anchor\r\n\r\nUntouched\r\n"
    );
    let response = client.tool("append_to_note", json!({"note": "target.md", "markdown": "More"}));
    assert_eq!(response["structuredContent"]["status"], "applied", "{response}");
    assert!(std::fs::read_to_string(path).expect("saved append").ends_with("Untouched\r\n\r\nMore\r\n"));
    let response = client.tool("create_note", json!({"path": "../escape.md", "markdown": "outside"}));
    assert_eq!(response["isError"], true, "{response}");
}
