//! Aero 的 headless 核心：workspace、Knowledge Markdown 解析、Block 模型、
//! 随编辑漂移的 Anchor，以及索引引擎的 trait 抽象。
//!
//! GUI（`aero-app`）、CLI（`aero-cli`）与 MCP（`aero-mcp`）都是本 crate 的客户端，
//! 任何一方都没有特权路径。本 crate 不依赖 GPUI、Tokio 或任何具体索引引擎。
//!
//! 模块对应方案章节：
//! - [`text`] / [`anchors`]：Rope 与 Anchor（7.2，ADR 0004）
//! - [`block`]：Block 模型（7.1–7.3）
//! - [`parse()`]：整篇解析为带区间的块树（8.2，ADR 0002）
//! - [`document`]：Document，编辑管线的同步段与异步段（7.4）
//! - [`index`]：`FullTextIndex` / `VectorIndex` trait（10.3 / 10.4，ADR 0003）
//! - [`workspace`]：workspace 路径、枚举、原子读写（第 5 节）

pub mod anchors;
pub mod attachments;
pub mod block;
pub mod block_refs;
pub mod clipboard;
pub mod colors;
pub mod containers;
pub mod document;
pub mod front_matter;
pub mod headings;
pub mod highlight;
pub mod html;
pub mod identity;
pub mod index;
pub mod inline_format;
pub mod inline_links;
pub mod links;
mod markdown_links;
pub mod markup;
pub mod mentions;
pub mod merge;
pub mod parse;
pub mod properties;
pub mod relations;
pub mod rename;
pub mod rich_content;
pub mod tag_rename;
pub mod tags;
pub mod text;
pub mod transaction;
pub mod workspace;

pub use anchors::{Anchor, Bias, MarkerTable};
pub use block::{Attrs, Block, BlockId, BlockKind, BlockTree, CalloutKind, Fold};
pub use document::{Document, Snapshot};
pub use index::{FtsQuery, FullTextIndex, Hit, IndexBlock, IndexError, VectorIndex, VectorItem};
pub use parse::{ParseOutput, ParseReport, ParsedBlock, hash_bytes, parse};
pub use text::{Edit, EditError, LineEnding, Rope, RopeSlice, SourceText};
pub use workspace::{FileStamp, Workspace, WorkspaceError, WorkspacePath};

/// 应用层显示与 CLI `--version` 共用的版本号。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
