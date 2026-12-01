//! Local MCP over the same Workspace and index used by Aero's CLI.

mod http;
pub(crate) mod presence;
pub(crate) mod review;
mod semantic;

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use aero_core::links::{creation_path, decode_note_url, encode_note_url};
use aero_core::{Document, Edit, Workspace, WorkspacePath, block_refs, identity};
use aero_index::Indexer;
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate, ServerCapabilities, ServerConfig,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cli;

#[derive(Debug, Clone, Copy)]
pub(crate) enum WriteMode {
    Review,
    Direct,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Transport {
    Stdio(WriteMode),
    Http { port: u16 },
}

/// Serve the configured Workspace over a local MCP transport.
///
/// # Errors
///
/// Returns startup, transport, or shutdown errors to the CLI, which reports them on stderr.
pub(crate) fn serve(
    root: &Path,
    data: PathBuf,
    client: Option<String>,
    transport: Transport,
) -> Result<(), String> {
    let workspace = Arc::new(Workspace::open(root).map_err(|e| e.to_string())?);
    if !valid_workspace_id(workspace.id()) {
        return Err("Workspace ID 无效。".into());
    }
    let (mode, default_client) = match transport {
        Transport::Stdio(mode) => (mode, "MCP"),
        Transport::Http { .. } => (WriteMode::Review, "MCP HTTP"),
    };
    let server = McpServer {
        backend: Arc::new(Backend {
            workspace,
            data,
            client: client.unwrap_or_else(|| default_client.to_owned()),
            mode,
            index_ready: Mutex::new(false),
            semantic_gate: Mutex::new(()),
        }),
        tool_router: McpServer::tool_router(),
        presence: OnceLock::new(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        match transport {
            Transport::Stdio(_) => {
                let session = server.serve(rmcp::transport::stdio()).await.map_err(|e| e.to_string())?;
                if session.peer().peer_info().is_none() {
                    // Inline initialization leaves no legacy peer info and sends no initialized notification.
                    session.service().mark_online();
                }
                session.waiting().await.map_err(|e| e.to_string())?;
                Ok(())
            }
            Transport::Http { port } => http::serve(server, port).await,
        }
    })
}

fn valid_workspace_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

struct Backend {
    workspace: Arc<Workspace>,
    data: PathBuf,
    client: String,
    mode: WriteMode,
    index_ready: Mutex<bool>,
    semantic_gate: Mutex<()>,
}

/// Limit MCP requests to Markdown paths in the configured Workspace.
fn note_path(workspace: &Workspace, path: &str) -> Result<WorkspacePath, String> {
    let path = WorkspacePath::new(path).map_err(|e| e.to_string())?;
    if !path.is_note()
        || path.as_str().split('/').any(|part| part.starts_with('.') || part.ends_with(".assets"))
        || Path::new(path.as_str()).components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("请指定 Workspace 内的 Markdown 笔记路径。".into());
    }
    workspace.validate_local_path(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

impl Backend {
    fn record_presence(&self, kind: presence::Kind) -> Option<presence::Lease> {
        presence::Lease::open(&self.data, self.workspace.id(), kind)
            .inspect_err(|error| tracing::warn!(%error, "could not record MCP status"))
            .ok()
    }

    fn with_index<T>(&self, work: impl FnOnce(&mut Indexer) -> Result<T, String>) -> Result<T, String> {
        let mut ready = self.index_ready.lock().map_err(|e| e.to_string())?;
        let (mut index, snapshot) = cli::open_index(&self.workspace, &self.data, true)?;
        if snapshot.is_none() && (!*ready || index.stats().0 == 0) {
            let report = index.sync_all(|_, _| {});
            *ready = report.errors.is_empty();
            if !*ready && index.stats().0 == 0 {
                return Err(format!("无法同步索引：{}", report.errors.join("；")));
            }
        }
        let result = work(&mut index);
        drop(index);
        drop(snapshot);
        result
    }

    fn resolve(&self, note: &str) -> Result<WorkspacePath, String> {
        let path = match cli::existing_note(&self.workspace, note) {
            Some(path) => path,
            None => {
                let id = identity::is_document_id(note.trim()).then(|| format!("id:{}", note.trim()));
                self.with_index(|index| cli::locate(index, &self.workspace, id.as_deref().unwrap_or(note)))?
            }
        };
        let path = note_path(&self.workspace, path.as_str())?;
        if !self.workspace.fs_path(&path).is_file() {
            return Err(format!("找不到笔记：{note}"));
        }
        Ok(path)
    }

    fn read(&self, note: &str, block: Option<&str>) -> Result<Value, String> {
        let path = self.resolve(note)?;
        let body = cli::read_at(&self.workspace, &path, block, true)?;
        parse_json(&body)
    }

    fn list(&self, offset: usize, limit: usize) -> Result<(Vec<WorkspacePath>, Option<usize>), String> {
        let paths = self.workspace.notes().map_err(|e| e.to_string())?;
        let next = offset.saturating_add(limit);
        let more = (next < paths.len()).then_some(next);
        Ok((paths.into_iter().skip(offset).take(limit).collect(), more))
    }

    fn submit(&self, path: &WorkspacePath, before: Option<String>, after: String) -> Result<Value, String> {
        if before.as_deref() == Some(after.as_str()) {
            return Ok(json!({"status": "unchanged", "path": path.as_str()}));
        }
        let proposal = review::Proposal::new(&self.client, path, before, after);
        match self.mode {
            WriteMode::Review => {
                let id = proposal.enqueue(&self.data, &self.workspace)?;
                Ok(json!({"status": "pending_review", "change_id": id, "path": path.as_str()}))
            }
            WriteMode::Direct => {
                review::with_write_lock(&self.data, &self.workspace, || {
                    review::apply_direct(&self.workspace, &proposal.file_change(&self.workspace)?)
                        .map_err(|e| e.to_string())
                })?;
                let warning = cli::try_reindex(&self.workspace, &self.data, path).err();
                Ok(json!({"status": "applied", "path": path.as_str(), "index_warning": warning}))
            }
        }
    }

    fn edit_note(
        &self,
        note: &str,
        edit: impl FnOnce(&mut Document) -> Result<Edit, String>,
    ) -> Result<Value, String> {
        let path = self.resolve(note)?;
        let (bytes, _) = self.workspace.read_bytes(&path).map_err(|e| e.to_string())?;
        let before = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let mut document = Document::from_bytes(before.as_bytes()).map_err(|e| e.to_string())?;
        let edit = edit(&mut document)?;
        let after = edit_source(&before, edit);
        self.submit(&path, Some(before), after)
    }
}

fn parse_json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

fn edit_source(source: &str, edit: Edit) -> String {
    let body = source.strip_prefix('\u{feff}').unwrap_or(source);
    let bom = source.len() - body.len();
    let disk_offset = |offset: usize| {
        // CRLF is one byte in the normalized document. Keep all original bytes outside the edit.
        let mut normalized = 0;
        let mut disk = bom;
        for line in body.split_inclusive('\n') {
            let crlf = usize::from(line.ends_with("\r\n"));
            let len = line.len() - crlf;
            if normalized + len > offset {
                return disk + offset - normalized;
            }
            normalized += len;
            disk += line.len();
        }
        disk
    };
    let mut after = source.to_owned();
    let text = if body.contains("\r\n") { edit.text.replace('\n', "\r\n") } else { edit.text };
    after.replace_range(disk_offset(edit.range.start)..disk_offset(edit.range.end), &text);
    after
}

fn replace_block(document: &mut Document, block: &str, markdown: &str) -> Result<Edit, String> {
    let block = block.trim().trim_start_matches('^');
    let id = block_refs::resolve(document, block)?;
    let node = document.blocks().find(id).ok_or("找不到区块。")?;
    let range = document.content_range(node);
    let old = document.slice(range.clone()).to_string();
    let end = range.start + old.trim_end_matches('\n').len();
    let markdown = markdown.replace("\r\n", "\n");
    let markdown = markdown.trim_end_matches('\n');
    if markdown.trim().is_empty() {
        return Err("请提供替换后的 Markdown 块。".into());
    }
    let edit = Edit::replace(range.start..end, markdown);
    document.edit(edit.clone()).map_err(|e| e.to_string())?;
    document.reparse();
    let id = block_refs::resolve(document, block).map_err(|_| "替换会删除或复制目标块的身份。")?;
    let node = document.blocks().find(id).ok_or("找不到变更后的区块。")?;
    if document.range_of(node).start != range.start {
        return Err("替换后目标 ID 必须仍指向同一个块。".into());
    }
    Ok(edit)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Search {
    /// Full-text query, including phrases and included or excluded terms.
    #[serde(default)]
    query: String,
    /// Tags to require on all results.
    #[serde(default)]
    tags: Vec<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Note {
    /// Relative Markdown path, document ID, title, or alias.
    note: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Block {
    /// Relative Markdown path, document ID, title, or alias.
    note: String,
    /// Persistent block ID, with or without its leading caret.
    block: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct List {
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Backlinks {
    /// Relative Markdown path, document ID, title, or alias.
    note: String,
    /// Optional persistent block ID for incoming block references.
    block: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Create {
    /// Relative path for the new note. The .md extension is optional.
    path: String,
    markdown: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Append {
    /// Relative Markdown path, document ID, title, or alias.
    note: String,
    markdown: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Replace {
    /// Relative Markdown path, document ID, title, or alias.
    note: String,
    /// Persistent block ID, with or without its leading caret.
    block: String,
    /// Replacement Markdown. Aero retains the block's existing identity marker.
    markdown: String,
}

struct McpServer {
    backend: Arc<Backend>,
    tool_router: ToolRouter<Self>,
    presence: OnceLock<Option<presence::Lease>>,
}

fn page_size(limit: Option<usize>) -> usize {
    limit.unwrap_or(50).clamp(1, 200)
}

impl McpServer {
    fn new_connection(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            tool_router: self.tool_router.clone(),
            presence: OnceLock::new(),
        }
    }

    fn mark_online(&self) {
        self.presence.get_or_init(|| self.backend.record_presence(presence::Kind::Client));
    }

    async fn background<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Backend) -> Result<T, String> + Send + 'static,
    ) -> Result<Result<T, String>, McpError> {
        let backend = self.backend.clone();
        tokio::task::spawn_blocking(move || work(&backend))
            .await
            .map_err(|error| McpError::internal_error(error.to_string(), None))
    }

    async fn call(
        &self,
        work: impl FnOnce(&Backend) -> Result<Value, String> + Send + 'static,
    ) -> Result<CallToolResult, McpError> {
        Ok(match self.background(work).await? {
            Ok(result) => CallToolResult::structured(result),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error)]),
        })
    }
}

#[tool_router]
impl McpServer {
    #[tool(
        description = "Search saved notes by text and tags. Returns note paths and block positions.",
        annotations(read_only_hint = true)
    )]
    async fn search_notes(&self, Parameters(args): Parameters<Search>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            backend.with_index(|index| {
                let body = cli::search(index, &args.query, &args.tags, page_size(args.limit), true)?;
                Ok(json!({"hits": parse_json(&body)?}))
            })
        })
        .await
    }

    #[tool(
        description = "Find semantically similar blocks in saved notes using Aero's installed local model. Supports tags and an exact relative note path.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn semantic_search(
        &self,
        Parameters(args): Parameters<semantic::Search>,
    ) -> Result<CallToolResult, McpError> {
        self.call(move |backend| semantic::search(backend, args)).await
    }

    #[tool(description = "Read the saved Markdown source of a note.", annotations(read_only_hint = true))]
    async fn read_note(&self, Parameters(args): Parameters<Note>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| backend.read(&args.note, None)).await
    }

    #[tool(description = "Read a block by its persistent ID.", annotations(read_only_hint = true))]
    async fn read_block(&self, Parameters(args): Parameters<Block>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| backend.read(&args.note, Some(&args.block))).await
    }

    #[tool(
        description = "List Markdown note paths and their resource URIs in the Workspace.",
        annotations(read_only_hint = true)
    )]
    async fn list_notes(&self, Parameters(args): Parameters<List>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            let (paths, next_offset) = backend.list(args.offset.unwrap_or(0), page_size(args.limit))?;
            let notes = paths
                .iter()
                .map(|path| json!({"path": path.as_str(), "uri": encode_note_url(path.as_str(), None)}))
                .collect::<Vec<_>>();
            Ok(json!({"notes": notes, "next_offset": next_offset}))
        })
        .await
    }

    #[tool(description = "List incoming note or block links.", annotations(read_only_hint = true))]
    async fn get_backlinks(
        &self,
        Parameters(args): Parameters<Backlinks>,
    ) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            let path = backend.resolve(&args.note)?;
            backend.with_index(|index| {
                let result = cli::backlinks(
                    index,
                    &backend.workspace,
                    path.as_str(),
                    args.block.as_deref(),
                    page_size(args.limit),
                    true,
                )?;
                parse_json(&result)
            })
        })
        .await
    }

    #[tool(
        description = "List tags and the number of notes using each tag.",
        annotations(read_only_hint = true)
    )]
    async fn get_tags(&self) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            backend.with_index(|index| {
                let tags = index
                    .tag_counts(None)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|tag| json!({"tag": tag.tag, "note_count": tag.note_count}))
                    .collect::<Vec<_>>();
                Ok(json!({"tags": tags}))
            })
        })
        .await
    }

    #[tool(
        description = "Create a new Markdown note. Writes normally wait for review in Aero.",
        annotations(destructive_hint = false)
    )]
    async fn create_note(&self, Parameters(args): Parameters<Create>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            let path = creation_path("", &args.path).ok_or("笔记路径无效。")?;
            let path = note_path(&backend.workspace, path.as_str())?;
            if backend.workspace.exists(&path) {
                return Err(format!("笔记已存在：{path}"));
            }
            backend.submit(&path, None, args.markdown)
        })
        .await
    }

    #[tool(
        description = "Append Markdown to a saved note. Writes normally wait for review in Aero.",
        annotations(destructive_hint = false)
    )]
    async fn append_to_note(&self, Parameters(args): Parameters<Append>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            backend.edit_note(&args.note, |document| {
                let existing = document.to_string();
                let markdown = args.markdown.replace("\r\n", "\n");
                let appended = cli::join_markdown(&existing, &markdown)?;
                Ok(Edit::insert(existing.len(), &appended[existing.len()..]))
            })
        })
        .await
    }

    #[tool(description = "Replace one block by its persistent ID. Writes normally wait for review in Aero.")]
    async fn replace_block(&self, Parameters(args): Parameters<Replace>) -> Result<CallToolResult, McpError> {
        self.call(move |backend| {
            backend.edit_note(&args.note, |document| replace_block(document, &args.block, &args.markdown))
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for McpServer {
    async fn on_initialized(&self, _: NotificationContext<RoleServer>) {
        self.mark_online();
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("Aero", aero_core::VERSION))
            .with_instructions(
                "Read, search, and propose Markdown changes in the configured local Workspace.",
            )
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let offset = request
            .and_then(|request| request.cursor)
            .map(|cursor| cursor.parse::<usize>())
            .transpose()
            .map_err(|_| McpError::invalid_params("Invalid resource cursor", None))?
            .unwrap_or(0);
        let (paths, next) = self
            .background(move |backend| backend.list(offset, page_size(None)))
            .await?
            .map_err(|error| McpError::internal_error(error, None))?;
        let resources = paths
            .iter()
            .map(|path| {
                Resource::new(encode_note_url(path.as_str(), None), path.as_str())
                    .with_mime_type("text/markdown")
            })
            .collect();
        let mut result = ListResourcesResult::with_all_items(resources);
        result.next_cursor = next.map(|offset| offset.to_string());
        Ok(result)
    }

    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("aero://note/{id}", "Markdown note").with_mime_type("text/markdown"),
            ResourceTemplate::new("aero://block/{note}/{id}", "Markdown block")
                .with_mime_type("text/markdown"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri;
        let address =
            if let Some((note, block)) = uri.strip_prefix("aero://block/").and_then(|s| s.rsplit_once('/')) {
                decode_note_url(&format!("aero://note/{note}#{block}"))
            } else {
                decode_note_url(&uri)
            };
        let (note, block) = address.ok_or_else(|| McpError::resource_not_found(uri.clone(), None))?;
        let result = self
            .background(move |backend| backend.read(&note, block.as_deref()))
            .await?
            .map_err(|error| McpError::resource_not_found(error, None))?;
        let text = result["text"]
            .as_str()
            .ok_or_else(|| McpError::internal_error("Missing Markdown source", None))?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type("text/markdown")])
            .into())
    }
}
