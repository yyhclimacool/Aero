//! 命令行（方案 13.1）。图形界面、这里、以及以后的 MCP 都调用同一套 workspace 与索引。
//!
//! 无参数或 `aero <Workspace 目录>` 仍启动窗口。出现子命令、`-h` / `--help` 或其他旗标时走这里。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aero_core::links::{Resolution, creation_path};
use aero_core::{Document, Workspace, WorkspacePath};
use aero_index::{Indexer, Meta, ZvecFts};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;

use crate::paths::{PersistedState, app_data_dir};

#[derive(Parser, Debug)]
#[command(
    name = "aero",
    about = "不带子命令时启动 Aero 图形界面。aero <目录> 可直接打开指定 Workspace。",
    disable_help_subcommand = true
)]
struct Cli {
    /// Workspace 目录。默认使用 AERO_WORKSPACE，或最近打开且目录仍存在的 Workspace
    #[arg(long, alias = "vault", global = true)]
    workspace: Option<PathBuf>,
    /// 以 JSON 输出到标准输出
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 本地 MCP 服务器，支持 stdio 和 Streamable HTTP
    Mcp {
        /// 用于标记变更来源的本地客户端名称
        #[arg(long)]
        client: Option<String>,
        /// 客户端使用的传输方式
        #[arg(long, value_enum, default_value = "stdio")]
        transport: McpTransport,
        /// HTTP 监听端口，默认 8765，0 表示由系统分配
        #[arg(long)]
        port: Option<u16>,
        /// 为这条 stdio 客户端启动命令授予直接写入权限
        #[arg(long, requires = "client")]
        allow_direct_writes: bool,
    },
    /// 本地诊断，不需要打开 Workspace，也不会联网
    Diagnostics {
        #[command(subcommand)]
        action: DiagnosticCmd,
    },
    /// 全文检索，结果定位到块
    Search {
        /// 查询。`#tag` / `tag:tag` 与搜索框同一套语法；可以只给 `--tag`
        #[arg(default_value = "")]
        query: String,
        /// 再要求一个标签（可重复）。写成 `rust` 或 `#rust` 都可以
        #[arg(long)]
        tag: Vec<String>,
        /// 最多返回多少条
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 读一篇笔记，或其中一块
    Read {
        /// 路径、文件名、标题、别名，或索引里的 note id
        note: String,
        /// 只输出这个块（`^id` 或 `id`）
        #[arg(long)]
        block: Option<String>,
    },
    /// 列出指向这篇笔记的引用
    Backlinks {
        note: String,
        /// 只看指向这个块的引用
        #[arg(long)]
        block: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// 在笔记末尾追加一段 Markdown
    Append {
        note: String,
        #[arg(long)]
        text: String,
    },
    /// 新建一篇笔记。已存在则失败，不覆盖
    New {
        /// Workspace 内路径。不带 `.md` 时自动补上
        path: String,
        /// `.aero/templates/` 里的模板名（不含 `.md`）
        #[arg(long)]
        template: Option<String>,
    },
    /// 导出一篇笔记
    Export {
        note: String,
        /// `md` 源码，`html` 渲染结果，`json` 路径、标题、源码和块列表
        #[arg(long, value_enum)]
        format: ExportFormat,
    },
    /// 索引状态，或清空后按磁盘重建
    Index {
        #[command(subcommand)]
        action: IndexCmd,
    },
}

#[derive(Subcommand, Debug)]
enum DiagnosticCmd {
    /// 导出可检查的本地诊断包。目标文件必须尚不存在
    Export { output: PathBuf },
    /// 显示本地日志目录
    Path,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum ExportFormat {
    Md,
    Html,
    Json,
}

#[derive(Subcommand, Debug)]
enum IndexCmd {
    /// 已索引的笔记数、块数，以及磁盘上的笔记数
    Status,
    /// 清空索引并按当前磁盘全量重建
    Rebuild,
}

/// 这些参数启动命令行，而不是窗口。
pub fn wants_cli(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some(flag) if flag.starts_with('-') => true,
        Some(
            "search" | "read" | "backlinks" | "append" | "new" | "index" | "export" | "diagnostics" | "mcp"
            | "help",
        ) => true,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum McpTransport {
    Stdio,
    Http,
}

impl McpTransport {
    fn resolve(self, port: Option<u16>, allow_direct_writes: bool) -> Result<crate::mcp::Transport, String> {
        use crate::mcp::{Transport, WriteMode};

        match self {
            Self::Stdio if port.is_some() => Err("--port 仅适用于 --transport http。".into()),
            Self::Stdio => {
                let mode = if allow_direct_writes { WriteMode::Direct } else { WriteMode::Review };
                Ok(Transport::Stdio(mode))
            }
            Self::Http if allow_direct_writes => Err("--allow-direct-writes 仅适用于 stdio。".into()),
            Self::Http => Ok(Transport::Http { port: port.unwrap_or(8765) }),
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    let cli = match Cli::try_parse_from(std::iter::once("aero".to_owned()).chain(args.iter().cloned())) {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.use_stderr() { 2 } else { 0 };
            let _ = err.print();
            return code;
        }
    };
    let env_workspace =
        std::env::var_os("AERO_WORKSPACE").or_else(|| std::env::var_os("AERO_VAULT")).map(PathBuf::from);
    if let Cmd::Mcp { client, transport, port, allow_direct_writes } = cli.command {
        let data_dir = app_data_dir();
        let result = transport.resolve(port, allow_direct_writes).and_then(|transport| {
            let root = workspace_root(cli.workspace.as_deref(), env_workspace, &data_dir)?;
            crate::mcp::serve(&root, data_dir, client, transport)
        });
        return match result {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("{error}");
                1
            }
        };
    }
    match execute(&cli, &app_data_dir(), env_workspace) {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            0
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn execute(cli: &Cli, data_dir: &Path, env_workspace: Option<PathBuf>) -> Result<String, String> {
    if let Cmd::Diagnostics { action } = &cli.command {
        return match action {
            DiagnosticCmd::Export { output } => crate::diagnostics::export(output)
                .map(|_| {
                    if cli.json {
                        json!({"exported": output}).to_string()
                    } else {
                        format!("已导出：{}", output.display())
                    }
                })
                .map_err(str::to_owned),
            DiagnosticCmd::Path => Ok(if cli.json {
                json!({"path": crate::diagnostics::log_directory()}).to_string()
            } else {
                crate::diagnostics::log_directory().display().to_string()
            }),
        };
    }
    let operation = crate::diagnostics::Operation::new(
        match &cli.command {
            Cmd::Search { .. } => "cli_search",
            Cmd::Read { .. } => "cli_read",
            Cmd::Backlinks { .. } => "cli_backlinks",
            Cmd::Append { .. } => "cli_append",
            Cmd::New { .. } => "cli_new",
            Cmd::Export { .. } => "cli_export",
            Cmd::Index { .. } => "cli_index",
            Cmd::Diagnostics { .. } | Cmd::Mcp { .. } => unreachable!(),
        },
        Default::default(),
    );
    let result = operation.scope(|| {
        let root = workspace_root(cli.workspace.as_deref(), env_workspace, data_dir)?;
        execute_workspace(cli, &root, data_dir)
    });
    operation.finish(if result.is_ok() {
        crate::diagnostics::Outcome::Ok
    } else {
        crate::diagnostics::Outcome::Failed
    });
    result
}

fn execute_workspace(cli: &Cli, root: &Path, data_dir: &Path) -> Result<String, String> {
    let workspace = Arc::new(Workspace::open(root).map_err(|e| e.to_string())?);
    match &cli.command {
        Cmd::Read { note, block } => {
            if let Some(path) = existing_note(&workspace, note) {
                return read_at(&workspace, &path, block.as_deref(), cli.json);
            }
            let mut indexer = open_index(&workspace, data_dir, false)?.0;
            read(&mut indexer, &workspace, note, block.as_deref(), cli.json)
        }
        Cmd::Export { note, format } => {
            if let Some(path) = existing_note(&workspace, note) {
                return export_at(&workspace, &path, *format, cli.json);
            }
            let mut indexer = open_index(&workspace, data_dir, false)?.0;
            export_note(&mut indexer, &workspace, note, *format, cli.json)
        }
        Cmd::Append { note, text } => {
            if let Some(path) = existing_note(&workspace, note) {
                return append_at(&workspace, &path, text, cli.json, data_dir);
            }
            let mut indexer = open_index(&workspace, data_dir, false)?.0;
            append(&mut indexer, &workspace, note, text, cli.json)
        }
        Cmd::New { path, template } => create_note(&workspace, path, template.as_deref(), cli.json, data_dir),
        command => {
            let allow_snapshot = !matches!(command, Cmd::Index { action: IndexCmd::Rebuild });
            let (mut indexer, _snapshot) = open_index(&workspace, data_dir, allow_snapshot)?;
            match command {
                Cmd::Search { query, tag, limit } => search(&indexer, query, tag, *limit, cli.json),
                Cmd::Backlinks { note, block, limit } => {
                    backlinks(&mut indexer, &workspace, note, block.as_deref(), *limit, cli.json)
                }
                Cmd::Index { action } => match action {
                    IndexCmd::Status => status(&indexer, &workspace, cli.json),
                    IndexCmd::Rebuild => rebuild(&mut indexer, cli.json),
                },
                Cmd::Read { .. }
                | Cmd::Export { .. }
                | Cmd::Append { .. }
                | Cmd::New { .. }
                | Cmd::Diagnostics { .. }
                | Cmd::Mcp { .. } => {
                    unreachable!("已在上面处理")
                }
            }
        }
    }
}

/// Prefer an explicit flag, then the caller's environment value, then a recent workspace on disk.
fn workspace_root(
    flag: Option<&Path>,
    env_workspace: Option<PathBuf>,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(path) = flag {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = env_workspace {
        return Ok(path);
    }
    PersistedState::load(data_dir)
        .recent_workspaces
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| "没有打开的 Workspace。请用 --workspace 指定目录，或先在 Aero 里打开一次。".to_owned())
}

pub(crate) fn open_index(
    workspace: &Arc<Workspace>,
    data_dir: &Path,
    snapshot_if_locked: bool,
) -> Result<(Indexer, Option<tempfile::TempDir>), String> {
    match Indexer::open(Arc::clone(workspace), &data_dir.join("index")) {
        Ok(indexer) => Ok((indexer, None)),
        Err(err) if snapshot_if_locked && is_lock_error(&err) => {
            let (indexer, snapshot) = open_snapshot(workspace, data_dir)?;
            Ok((indexer, Some(snapshot)))
        }
        Err(err) => {
            let message = err.to_string();
            if is_lock_error(&err) {
                Err(format!(
                    "无法打开索引：{message}。搜索、反链和 index 要等 Aero 退出后才能用；读、导出、新建和追加不需要这份锁。"
                ))
            } else {
                Err(format!("无法打开索引：{message}"))
            }
        }
    }
}

/// 图形界面占着引擎锁时，复制一份全文索引再打开。元数据库用 WAL，可以同时读。
fn open_snapshot(
    workspace: &Arc<Workspace>,
    data_dir: &Path,
) -> Result<(Indexer, tempfile::TempDir), String> {
    let dir = data_dir.join("index").join(workspace.id());
    let snapshot = tempfile::tempdir().map_err(|e| e.to_string())?;
    copy_index_dir(&dir.join("fts"), &snapshot.path().join("fts"))?;
    let meta = Meta::open(&dir.join("meta.sqlite")).map_err(|e| e.to_string())?;
    let fts = ZvecFts::open_snapshot(&snapshot.path().join("fts")).map_err(|e| e.to_string())?;
    Ok((Indexer::with_parts(Arc::clone(workspace), meta, Box::new(fts)), snapshot))
}

fn copy_index_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(from).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        // The copy has a separate inode, so copying LOCK doesn't carry the producer's lock.
        let dest = to.join(entry.file_name());
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            copy_index_dir(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn is_lock_error(err: &aero_index::IndexerError) -> bool {
    err.to_string().to_ascii_lowercase().contains("can't lock")
}

pub(crate) fn locate(
    indexer: &mut Indexer,
    workspace: &Workspace,
    target: &str,
) -> Result<WorkspacePath, String> {
    if let Some(path) = existing_note(workspace, target) {
        return Ok(path);
    }
    match indexer.resolve_note(target).map_err(|e| e.to_string())? {
        Resolution::Resolved { path, .. } if workspace.exists(&path) => Ok(path),
        Resolution::Resolved { path, .. } => Err(format!("索引里的笔记已不在磁盘上：{}", path.as_str())),
        Resolution::Ambiguous { candidates } => Err(format!(
            "有多篇笔记匹配「{target}」，请写出路径：{}",
            candidates.iter().map(WorkspacePath::as_str).collect::<Vec<_>>().join("、")
        )),
        Resolution::Unresolved => Err(format!("找不到笔记：{target}")),
    }
}

pub(crate) fn existing_note(workspace: &Workspace, target: &str) -> Option<WorkspacePath> {
    let target = target.trim();
    for candidate in [target.to_owned(), format!("{target}.md")] {
        let Ok(path) = WorkspacePath::new(&candidate) else { continue };
        if workspace.exists(&path) {
            return Some(path);
        }
    }
    None
}

pub(crate) fn search(
    indexer: &Indexer,
    query: &str,
    tags: &[String],
    limit: usize,
    json: bool,
) -> Result<String, String> {
    let mut text = query.to_owned();
    for tag in tags {
        let tag = tag.trim().trim_start_matches('#');
        if !tag.is_empty() {
            text.push_str(" tag:");
            text.push_str(tag);
        }
    }
    if aero_core::FtsQuery::parse(&text).is_empty() {
        return Err("请提供查询文字或 --tag。".into());
    }
    let hits = indexer.search(&text, limit.max(1)).map_err(|e| e.to_string())?;
    if json {
        return serde_json::to_string_pretty(&json!(
            hits.iter()
                .map(|hit| json!({
                    "path": hit.path.as_str(),
                    "title": hit.title,
                    "block_ord": hit.block_ord,
                    "score": hit.score,
                    "body": hit.body,
                }))
                .collect::<Vec<_>>()
        ))
        .map_err(|e| e.to_string());
    }
    if hits.is_empty() {
        return Ok("没有结果".into());
    }
    Ok(hits
        .iter()
        .map(|hit| {
            let body = hit.body.split_whitespace().collect::<Vec<_>>().join(" ");
            let body: String = body.chars().take(80).collect();
            format!("{}\t{}\n  {body}", hit.path.as_str(), hit.title)
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn read(
    indexer: &mut Indexer,
    workspace: &Workspace,
    note: &str,
    block: Option<&str>,
    json: bool,
) -> Result<String, String> {
    let path = locate(indexer, workspace, note)?;
    read_at(workspace, &path, block, json)
}

pub(crate) fn read_at(
    workspace: &Workspace,
    path: &WorkspacePath,
    block: Option<&str>,
    json: bool,
) -> Result<String, String> {
    let (doc, _) = workspace.read(path).map_err(|e| e.to_string())?;
    let (text, block_id) = match block {
        Some(id) => (block_text(&doc, id)?, Some(id.trim().trim_start_matches('^').to_owned())),
        None => (doc.to_string(), None),
    };
    if json {
        return serde_json::to_string_pretty(&json!({
            "path": path.as_str(),
            "title": doc.title_or(path.stem()),
            "block": block_id,
            "text": text,
        }))
        .map_err(|e| e.to_string());
    }
    Ok(text.trim_end().to_owned())
}

fn block_text(doc: &Document, id: &str) -> Result<String, String> {
    let id = id.trim().trim_start_matches('^');
    if id.is_empty() {
        return Err("请提供块 id。".into());
    }
    let block_id = aero_core::block_refs::resolve(doc, id)?;
    let block = doc.blocks().iter().find(|(_, block)| block.id == block_id).map(|(_, block)| block).unwrap();
    Ok(doc.slice(doc.range_of(block)).to_string())
}

pub(crate) fn backlinks(
    indexer: &mut Indexer,
    workspace: &Workspace,
    note: &str,
    block: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<String, String> {
    let path = locate(indexer, workspace, note)?;
    let fragment = block.map(|id| {
        let id = id.trim().trim_start_matches('^');
        format!("^{id}")
    });
    let page = indexer.backlinks(&path, fragment.as_deref(), limit.max(1)).map_err(|e| e.to_string())?;
    if json {
        return serde_json::to_string_pretty(&json!({
            "path": path.as_str(),
            "total": page.total,
            "matched": page.matched,
            "hits": page.hits.iter().map(|hit| json!({
                "path": hit.path.as_str(),
                "title": hit.title,
                "label": hit.label,
                "body": hit.body,
            })).collect::<Vec<_>>(),
        }))
        .map_err(|e| e.to_string());
    }
    let mut lines = vec![format!("{} 条反向链接", page.total)];
    if fragment.is_some() {
        lines.push(format!("其中 {} 条指向这一块", page.matched));
    }
    for hit in &page.hits {
        let body = hit.body.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(format!("{}\t{}\n  {body}", hit.path.as_str(), hit.title));
    }
    if page.hits.is_empty() {
        lines.push("没有条目".into());
    }
    Ok(lines.join("\n"))
}

fn append(
    indexer: &mut Indexer,
    workspace: &Workspace,
    note: &str,
    text: &str,
    json: bool,
) -> Result<String, String> {
    let path = locate(indexer, workspace, note)?;
    write_append(workspace, &path, text)?;
    reindex(indexer, &path)?;
    written(&path, json)
}

fn append_at(
    workspace: &Arc<Workspace>,
    path: &WorkspacePath,
    text: &str,
    json: bool,
    data_dir: &Path,
) -> Result<String, String> {
    write_append(workspace, path, text)?;
    try_reindex(workspace, data_dir, path)?;
    written(path, json)
}

fn write_append(workspace: &Workspace, path: &WorkspacePath, text: &str) -> Result<(), String> {
    let (bytes, _) = workspace.read_bytes(path).map_err(|e| e.to_string())?;
    let existing = String::from_utf8(bytes).map_err(|_| format!("笔记不是 UTF-8：{}", path.as_str()))?;
    let next = join_markdown(&existing, text)?;
    let doc = Document::from_text(&next);
    workspace.write(path, &doc).map(|_| ()).map_err(|e| e.to_string())
}

fn create_note(
    workspace: &Arc<Workspace>,
    path: &str,
    template: Option<&str>,
    json: bool,
    data_dir: &Path,
) -> Result<String, String> {
    let path = write_new(workspace, path, template)?;
    try_reindex(workspace, data_dir, &path)?;
    written(&path, json)
}

fn write_new(workspace: &Workspace, path: &str, template: Option<&str>) -> Result<WorkspacePath, String> {
    let path = creation_path("", path).ok_or_else(|| format!("无效的笔记路径：{path}"))?;
    if workspace.exists(&path) {
        return Err(format!("笔记已存在：{}", path.as_str()));
    }
    let body = match template {
        Some(name) => template_body(workspace, name)?,
        None => format!("# {}\n\n", path.stem()),
    };
    workspace.create_bytes(&path, body.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

fn template_body(workspace: &Workspace, name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err("模板名不能包含路径。".into());
    }
    let file = workspace.root().join(".aero").join("templates").join(format!("{name}.md"));
    std::fs::read_to_string(&file).map_err(|_| format!("没有模板：{name}"))
}

pub(crate) fn join_markdown(existing: &str, addition: &str) -> Result<String, String> {
    let addition = addition.trim_end_matches(['\r', '\n']);
    if addition.trim().is_empty() {
        return Err("追加的文字是空的。".into());
    }
    let mut out = existing.to_owned();
    if out.is_empty() {
        out.push_str(addition);
    } else {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(addition);
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn reindex(indexer: &mut Indexer, path: &WorkspacePath) -> Result<(), String> {
    indexer.refresh_note(path).map_err(|e| e.to_string())?;
    indexer.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// 索引被图形界面占用时不失败：文件已经落盘，监听会把它收进索引。
pub(crate) fn try_reindex(
    workspace: &Arc<Workspace>,
    data_dir: &Path,
    path: &WorkspacePath,
) -> Result<(), String> {
    match Indexer::open(Arc::clone(workspace), &data_dir.join("index")) {
        Ok(mut indexer) => reindex(&mut indexer, path),
        Err(err) if is_lock_error(&err) => Ok(()),
        Err(err) => Err(format!("无法打开索引：{err}")),
    }
}

fn written(path: &WorkspacePath, json: bool) -> Result<String, String> {
    if json {
        Ok(serde_json::to_string_pretty(&json!({ "path": path.as_str() })).map_err(|e| e.to_string())?)
    } else {
        Ok(path.as_str().to_owned())
    }
}

fn status(indexer: &Indexer, workspace: &Workspace, json: bool) -> Result<String, String> {
    let (notes, blocks) = indexer.stats();
    let on_disk = workspace.notes().map_err(|e| e.to_string())?.len();
    if json {
        return serde_json::to_string_pretty(&json!({
            "notes": notes,
            "blocks": blocks,
            "on_disk": on_disk,
        }))
        .map_err(|e| e.to_string());
    }
    let mut text = format!("已索引笔记 {notes}\n块 {blocks}\n磁盘上的笔记 {on_disk}");
    if notes as usize != on_disk {
        text.push_str("\n索引与磁盘不一致。运行 aero index rebuild 对齐。");
    }
    Ok(text)
}

fn rebuild(indexer: &mut Indexer, json: bool) -> Result<String, String> {
    let report = indexer.rebuild(|_, _| {}).map_err(|e| e.to_string())?;
    if !report.errors.is_empty() {
        return Err(report.errors.join("\n"));
    }
    indexer.flush().map_err(|e| e.to_string())?;
    if json {
        return serde_json::to_string_pretty(&json!({
            "indexed": report.indexed,
            "unchanged": report.unchanged,
            "removed": report.removed,
        }))
        .map_err(|e| e.to_string());
    }
    Ok(format!("已重建：写入 {}，未变化 {}，删除 {}", report.indexed, report.unchanged, report.removed))
}

fn export_note(
    indexer: &mut Indexer,
    workspace: &Workspace,
    note: &str,
    format: ExportFormat,
    json: bool,
) -> Result<String, String> {
    let path = locate(indexer, workspace, note)?;
    export_at(workspace, &path, format, json)
}

fn export_at(
    workspace: &Workspace,
    path: &WorkspacePath,
    format: ExportFormat,
    json: bool,
) -> Result<String, String> {
    let (doc, _) = workspace.read(path).map_err(|e| e.to_string())?;
    let markdown = doc.to_string();
    let title = doc.title_or(path.stem());
    let pretty = |value: serde_json::Value| serde_json::to_string_pretty(&value).map_err(|e| e.to_string());
    match format {
        ExportFormat::Md if json => pretty(json!({
            "path": path.as_str(),
            "title": title,
            "markdown": markdown,
        })),
        ExportFormat::Md => Ok(markdown.trim_end().to_owned()),
        ExportFormat::Html => {
            let html = aero_core::highlight::export_html(&markdown);
            if json {
                pretty(json!({
                    "path": path.as_str(),
                    "title": title,
                    "html": html,
                }))
            } else {
                Ok(html)
            }
        }
        ExportFormat::Json => {
            let blocks = doc
                .blocks()
                .iter()
                .map(|(_, block)| {
                    json!({
                        "kind": block.kind.tag(),
                        "text": doc.slice(doc.content_range(block)).to_string(),
                    })
                })
                .collect::<Vec<_>>();
            pretty(json!({
                "path": path.as_str(),
                "title": title,
                "markdown": markdown,
                "blocks": blocks,
            }))
        }
    }
}

#[cfg(test)]
fn execute_args(args: &[&str], data_dir: &Path) -> Result<String, String> {
    let cli = Cli::try_parse_from(std::iter::once("aero").chain(args.iter().copied()))
        .map_err(|e| e.to_string())?;
    execute(&cli, data_dir, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> (tempfile::TempDir, tempfile::TempDir) {
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
    }

    #[test]
    fn gui_launch_is_not_a_subcommand() {
        assert!(!wants_cli(&[]));
        assert!(!wants_cli(&["/tmp/notes".into()]));
        assert!(wants_cli(&["search".into(), "ripgrep".into()]));
        assert!(wants_cli(&["--help".into()]));
        assert!(wants_cli(&["index".into(), "status".into()]));
        assert!(wants_cli(&["export".into(), "note".into(), "--format".into(), "md".into()]));
    }

    #[test]
    fn help_lists_the_six_commands() {
        let err = Cli::try_parse_from(["aero", "--help"]).unwrap_err();
        let text = err.to_string();
        for name in ["search", "read", "backlinks", "append", "new", "index", "export"] {
            assert!(text.contains(name), "{text}");
        }
        assert!(text.contains("--workspace"), "{text}");
        assert!(!text.contains("--vault"), "{text}");
        assert!(!err.use_stderr());
    }

    #[test]
    fn legacy_cli_flag_still_opens_the_workspace() {
        let (dir, data) = workspace();
        std::fs::write(dir.path().join("note.md"), "legacy script\n").unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(execute_args(&["--vault", path, "read", "note"], data.path()).unwrap(), "legacy script");
    }

    #[test]
    fn new_append_read_search_and_backlinks_share_one_index() {
        let (dir, data) = workspace();
        let root = dir.path();
        let workspace_arg = root.to_str().unwrap();
        let created = execute_args(&["--workspace", workspace_arg, "new", "rust/cli"], data.path()).unwrap();
        assert_eq!(created, "rust/cli.md");
        assert_eq!(std::fs::read_to_string(root.join("rust/cli.md")).unwrap(), "# cli\n\n");

        execute_args(
            &["--workspace", workspace_arg, "append", "rust/cli", "--text", "见 [[ripgrep]]"],
            data.path(),
        )
        .unwrap();
        std::fs::write(root.join("ripgrep.md"), "# Ripgrep\n\n一个搜索工具\n").unwrap();
        execute_args(&["--workspace", workspace_arg, "index", "rebuild"], data.path()).unwrap();

        let body = execute_args(&["--workspace", workspace_arg, "read", "cli"], data.path()).unwrap();
        assert!(body.contains("见 [[ripgrep]]"), "{body}");
        let block = execute_args(
            &["--workspace", workspace_arg, "read", "ripgrep", "--block", "^missing"],
            data.path(),
        );
        assert!(block.unwrap_err().contains("找不到块"));

        let hits = execute_args(&["--workspace", workspace_arg, "--json", "search", "Ripgrep"], data.path())
            .unwrap();
        let hits: serde_json::Value = serde_json::from_str(&hits).unwrap();
        assert_eq!(hits[0]["path"], "ripgrep.md");

        let links =
            execute_args(&["--workspace", workspace_arg, "backlinks", "ripgrep"], data.path()).unwrap();
        assert!(links.contains("rust/cli.md"), "{links}");
        assert!(links.contains('1'), "{links}");
    }

    #[test]
    fn new_refuses_to_overwrite_and_template_is_copied() {
        let (dir, data) = workspace();
        let workspace_arg = dir.path().to_str().unwrap();
        std::fs::create_dir_all(dir.path().join(".aero/templates")).unwrap();
        std::fs::write(dir.path().join(".aero/templates/meeting.md"), "# 会议\n\n- 议题\n").unwrap();
        let created = execute_args(
            &["--workspace", workspace_arg, "new", "notes/today", "--template", "meeting"],
            data.path(),
        )
        .unwrap();
        assert_eq!(created, "notes/today.md");
        assert_eq!(std::fs::read_to_string(dir.path().join("notes/today.md")).unwrap(), "# 会议\n\n- 议题\n");
        let again = execute_args(&["--workspace", workspace_arg, "new", "notes/today"], data.path());
        assert!(again.unwrap_err().contains("已存在"));
        let missing = execute_args(
            &["--workspace", workspace_arg, "new", "x", "--template", "../workspace"],
            data.path(),
        );
        assert!(missing.unwrap_err().contains("模板名"));
    }

    #[test]
    fn recent_workspace_is_used_when_no_flag_is_given() {
        let (dir, data) = workspace();
        std::fs::write(dir.path().join("a.md"), "正文\n").unwrap();
        let mut state = PersistedState::default();
        state.touch_workspace(dir.path());
        state.save(data.path());
        assert_eq!(execute_args(&["read", "a"], data.path()).unwrap(), "正文");
    }

    #[test]
    fn append_keeps_a_blank_line_and_rejects_empty_text() {
        assert_eq!(join_markdown("# 标题\n", "下一段").unwrap(), "# 标题\n\n下一段\n");
        assert_eq!(join_markdown("# 标题\n\n", "下一段\n").unwrap(), "# 标题\n\n下一段\n");
        assert!(join_markdown("x\n", "  \n").is_err());
    }

    #[test]
    fn export_writes_markdown_html_and_json() {
        let (dir, data) = workspace();
        let workspace_arg = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("note.md"), "# 标题\n\n前 [文字]{.red} 后\n").unwrap();
        let md =
            execute_args(&["--workspace", workspace_arg, "export", "note", "--format", "md"], data.path())
                .unwrap();
        assert!(md.contains("# 标题"), "{md}");
        let html =
            execute_args(&["--workspace", workspace_arg, "export", "note", "--format", "html"], data.path())
                .unwrap();
        assert!(html.contains("<h1>标题</h1>"), "{html}");
        assert!(html.contains("<span class=\"red\">文字</span>"), "{html}");
        let raw =
            execute_args(&["--workspace", workspace_arg, "export", "note", "--format", "json"], data.path())
                .unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["path"], "note.md");
        assert_eq!(value["title"], "note");
        assert!(value["markdown"].as_str().unwrap().contains("[文字]{.red}"));
        assert!(value["blocks"].as_array().unwrap().len() >= 2, "{raw}");
    }

    #[test]
    fn file_commands_work_while_the_index_lock_is_held() {
        let (dir, data) = workspace();
        let workspace_arg = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.md"), "正文\n").unwrap();
        let opened = Arc::new(aero_core::Workspace::open(dir.path()).unwrap());
        let _held = aero_index::Indexer::open(opened, &data.path().join("index")).unwrap();
        let text = execute_args(&["--workspace", workspace_arg, "read", "a.md"], data.path()).unwrap();
        assert_eq!(text, "正文");
        let exported =
            execute_args(&["--workspace", workspace_arg, "export", "a.md", "--format", "md"], data.path())
                .unwrap();
        assert!(exported.contains("正文"), "{exported}");
        let created = execute_args(&["--workspace", workspace_arg, "new", "fresh"], data.path()).unwrap();
        assert_eq!(created, "fresh.md");
        assert!(dir.path().join("fresh.md").is_file());
        execute_args(&["--workspace", workspace_arg, "append", "a.md", "--text", "又一段"], data.path())
            .unwrap();
        assert!(std::fs::read_to_string(dir.path().join("a.md")).unwrap().contains("又一段"));
        let search = execute_args(&["--workspace", workspace_arg, "search", "正文"], data.path()).unwrap();
        assert!(search.contains("没有结果") || search.contains("a.md"), "{search}");
    }
}
