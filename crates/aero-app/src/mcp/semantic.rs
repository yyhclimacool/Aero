//! Read-only MCP queries over the Workspace's existing local semantic index.

use aero_core::FtsQuery;
use aero_embedding::{LocalEmbedder, MODEL_ID, model_available};
use aero_index::semantic::SemanticSnapshot;
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Backend, note_path, page_size};
use crate::semantic::SearchPreferences;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct Search {
    /// Natural-language query in any supported model language. Inline #tags are also accepted.
    query: String,
    /// Require all of these tags, including matching descendants.
    #[serde(default)]
    tags: Vec<String>,
    /// Exclude notes matching any of these tags.
    #[serde(default)]
    exclude_tags: Vec<String>,
    /// Restrict results to this exact Workspace-relative Markdown path.
    path: Option<String>,
    /// Maximum number of blocks to return, between 1 and 200 (default 50).
    limit: Option<usize>,
}

pub(super) fn search(backend: &Backend, args: Search) -> Result<Value, String> {
    let mut query = FtsQuery::parse(&args.query);
    if query.text.is_empty() {
        return Err("请提供语义查询文字。仅按标签查询时可使用 search_notes。".into());
    }
    query.tags.extend(normalize_tags(args.tags));
    query.exclude_tags.extend(normalize_tags(args.exclude_tags));
    query.limit = page_size(args.limit);
    query.note_id = args
        .path
        .as_deref()
        .map(|path| note_path(&backend.workspace, path))
        .transpose()?
        .map(|path| path.to_string());

    let _query = backend.semantic_gate.lock().map_err(|e| e.to_string())?;
    require_enabled(backend)?;
    let models = backend.data.join("models");
    if !model_available(&models) {
        return Err("本地模型不可用。请在 Aero 的「搜索与隐私」中下载模型。".into());
    }

    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let index = SemanticSnapshot::open(
        backend.workspace.clone(),
        &backend.data.join("index"),
        MODEL_ID,
        aero_embedding::DIMENSION,
        scratch.path(),
    )?;
    let (indexed_notes, indexed_chunks) = index.stats();
    let hits = if indexed_chunks == 0 {
        Vec::new()
    } else {
        let mut model = LocalEmbedder::load(&models)?;
        let vectors = model.embed(&[query.text.clone()], true)?;
        drop(model);
        let vector = vectors.first().ok_or("本地模型未生成查询向量。")?;
        index.search(vector, &query)?
    };
    require_enabled(backend)?;
    let hits: Vec<_> = hits
        .into_iter()
        .map(|hit| {
            json!({
                "path": hit.path.as_str(),
                "title": hit.title,
                "block_ord": hit.block_ord,
                "score": hit.score,
                "body": hit.body,
            })
        })
        .collect();
    Ok(
        json!({"model": MODEL_ID, "indexed_notes": indexed_notes, "indexed_chunks": indexed_chunks, "hits": hits}),
    )
}

fn normalize_tags(tags: Vec<String>) -> impl Iterator<Item = String> {
    tags.into_iter().filter_map(|tag| {
        let tag = tag.trim().trim_start_matches('#');
        (!tag.is_empty()).then(|| tag.to_lowercase())
    })
}

fn require_enabled(backend: &Backend) -> Result<(), String> {
    if SearchPreferences::load(&backend.data).semantic_enabled {
        Ok(())
    } else {
        Err("本地语义搜索尚未启用。请在 Aero 的「搜索与隐私」中开启。".into())
    }
}
