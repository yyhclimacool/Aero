//! 笔记 / 章节 / 块嵌入的只读渲染（`ui_design.md` 5.6：左侧竖线标识，点击跳到来源笔记）。
//!
//! 嵌入的内容是**源码**，交给同一套预览渲染器画，所以嵌入里的标题、表格、callout、图片都照常渲染。
//! 同篇嵌入直接用未保存的文档；跨篇在后台读盘并缓存，笔记变动时丢缓存重读。
//! 解析与跳转复用 `link_preview` 的解析器，写法上和 `[[链接]]` 完全一致。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use aero_core::links::Resolution;
use aero_core::{Document, WorkspacePath};
use gpui_kit::*;

struct EmbeddedSource {
    title: String,
    markdown: String,
}

pub(super) const EMBED_DEPTH: u8 = 3;
type SourceKey = (WorkspacePath, Option<String>);

struct SourceLabel {
    title: String,
    excerpt: Option<String>,
    block: Option<String>,
}

/// 两级缓存。`entries` 按链接原文查找，`resolved` 按解析出的实际路径和片段复用读盘结果。
#[derive(Default)]
pub(super) struct Embeds {
    resolved: HashMap<SourceKey, Result<EmbeddedSource, String>>,
    navigation: HashMap<SourceKey, Result<SourceLabel, String>>,
    pub(super) resolver: Option<aero_core::links::Resolver>,
    entries: HashMap<(String, Option<String>), Entry>,
    targets: HashSet<(String, Option<String>)>,
    pub(super) revision: Option<Revision>,
    scan: Option<Task<()>>,
    next_request: u64,
    #[cfg(test)]
    scan_count: usize,
    #[cfg(test)]
    pub(super) root_scan_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    pub(super) root_materializations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Revision {
    sources: u64,
    catalog: u64,
    epoch: u64,
    version: u64,
    path: WorkspacePath,
}

impl Embeds {
    pub(super) fn clear_content(&mut self) {
        self.entries.clear();
        self.resolved.clear();
        self.navigation.clear();
        self.targets.clear();
        self.revision = None;
    }
}

enum Entry {
    /// 持有任务句柄：编辑器关掉时后台读盘随之取消
    Loading {
        path: WorkspacePath,
        request: u64,
        _task: Task<()>,
    },
    Ready {
        path: WorkspacePath,
        title: String,
        source: String,
    },
    Failed {
        path: WorkspacePath,
        error: SharedString,
    },
}

/// 块元素拿到的嵌入状态。
pub(super) enum EmbedView {
    Loading,
    Ready { path: WorkspacePath, fragment: Option<String>, title: String, source: String },
    Failed(SharedString),
}

impl super::Editor {
    pub(super) fn resolve_reference(
        &self,
        target: &str,
        fragment: Option<&str>,
        origin: Option<&WorkspacePath>,
    ) -> Option<Resolution> {
        let origin = origin.unwrap_or(&self.path);
        if target.is_empty() {
            return Some(Resolution::Resolved {
                path: origin.clone(),
                fragment: fragment.map(str::to_owned),
            });
        }
        self.embeds
            .resolver
            .as_ref()
            .or(self.link_preview.resolver.as_ref())
            .map(|resolver| resolver.resolve(target, fragment, origin.parent()))
    }

    pub(super) fn navigation_label(
        &self,
        target: &str,
        fragment: &str,
        origin: Option<&WorkspacePath>,
    ) -> Option<String> {
        let Resolution::Resolved { path, fragment } =
            self.resolve_reference(target, Some(fragment), origin)?
        else {
            return None;
        };
        let label = self.embeds.navigation.get(&(path, fragment))?.as_ref().ok()?;
        Some(format!("{} › {}", label.title, label.excerpt.as_deref()?))
    }

    pub(super) fn navigation_markdown(&self, source: &str, origin: Option<&WorkspacePath>) -> String {
        aero_core::links::to_markdown_with_labels(source, |link| {
            let fragment = link.fragment.as_deref().filter(|f| f.starts_with('^'))?;
            self.navigation_label(&link.target, fragment, origin)
        })
    }

    pub(super) fn continuation(
        &self,
        path: &WorkspacePath,
        fragment: Option<&str>,
    ) -> Option<Result<&str, &str>> {
        self.embeds
            .navigation
            .get(&(path.clone(), fragment.map(str::to_owned)))
            .map(|v| v.as_ref().map(|label| label.title.as_str()).map_err(String::as_str))
    }

    pub(super) fn reference_anchor(&self, path: &WorkspacePath, fragment: &Option<String>) -> Option<String> {
        self.embeds
            .navigation
            .get(&(path.clone(), fragment.clone()))
            .and_then(|label| label.as_ref().ok()?.block.clone())
            .or_else(|| fragment.clone())
    }

    pub(super) fn embed_view_from(
        &self,
        target: &str,
        fragment: Option<&str>,
        origin: Option<&WorkspacePath>,
    ) -> EmbedView {
        let resolution = self.resolve_reference(target, fragment, origin);
        if let Some(Resolution::Resolved { path, fragment }) = &resolution {
            if path == &self.path {
                return match slice(&self.doc, fragment.as_deref()) {
                    Ok(source) => EmbedView::Ready {
                        path: path.clone(),
                        fragment: fragment.clone(),
                        title: self.title(),
                        source,
                    },
                    Err(error) => EmbedView::Failed(error.into()),
                };
            }
            if let Some(result) = self.embeds.resolved.get(&(path.clone(), fragment.clone())) {
                return match result {
                    Ok(EmbeddedSource { title, markdown }) => EmbedView::Ready {
                        path: path.clone(),
                        fragment: fragment.clone(),
                        title: title.clone(),
                        source: markdown.clone(),
                    },
                    Err(error) => EmbedView::Failed(error.clone().into()),
                };
            }
        }
        match resolution {
            Some(Resolution::Unresolved) => EmbedView::Failed(format!("找不到同步来源：{target}").into()),
            Some(Resolution::Ambiguous { .. }) => EmbedView::Failed("同步来源身份有歧义".into()),
            _ if origin.is_none_or(|p| p == &self.path) => self.embed_view(target, fragment),
            _ => EmbedView::Loading,
        }
    }
    /// 渲染期只读缓存（渲染中不能改自己）：内容由 [`Self::refresh_embeds`] 预取。
    pub(super) fn embed_view(&self, target: &str, fragment: Option<&str>) -> EmbedView {
        let Some(resolution) = self.resolve_link_target(target, fragment) else {
            return EmbedView::Loading;
        };
        let (path, fragment) = match resolution {
            Resolution::Resolved { path, fragment } => (path, fragment),
            Resolution::Unresolved => {
                return EmbedView::Failed(format!("未解析的嵌入：{target}").into());
            }
            Resolution::Ambiguous { candidates } => {
                let names: Vec<_> = candidates.iter().map(|p| p.as_str()).collect();
                return EmbedView::Failed(format!("{target} 有多个同名笔记：{}", names.join("、")).into());
            }
        };
        // 同篇嵌入用未保存的文档，改一处两处一起变
        if path == self.path {
            return match slice(&self.doc, fragment.as_deref()) {
                Ok(source) => EmbedView::Ready { path, fragment, title: self.title(), source },
                Err(error) => EmbedView::Failed(error.into()),
            };
        }
        match self.embeds.entries.get(&(target.to_owned(), fragment.clone())) {
            Some(Entry::Ready { path, title, source }) => EmbedView::Ready {
                path: path.clone(),
                fragment,
                title: title.clone(),
                source: source.clone(),
            },
            Some(Entry::Failed { error, .. }) => EmbedView::Failed(error.clone()),
            // 还没预取到（刚打开 / 刚改完 / 解析器刚就绪）：占位，不是错误
            None | Some(Entry::Loading { .. }) => EmbedView::Loading,
        }
    }

    /// 预取本篇里所有跨篇嵌入的内容。打开笔记、正文变化、笔记目录就绪、缓存失效后各调一次；
    /// 渲染本身只读缓存。
    pub(super) fn refresh_embeds(&mut self, cx: &mut Context<Self>) {
        if self.embeds.revision.as_ref() == Some(&self.embed_revision(cx)) {
            self.prefetch_embeds(cx);
            return;
        }
        if self.embeds.scan.is_some() {
            return;
        }
        let debounce = self.embeds.revision.is_some();
        self.embeds.scan = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(Duration::from_millis(100)).await;
            }
            let Ok((
                revision,
                snapshot,
                root_metadata,
                workspace,
                directory,
                overlays,
                metadata,
                stale,
                copies,
            )) = this.update(cx, |this, cx| {
                #[cfg(test)]
                {
                    this.embeds.scan_count += 1;
                }
                let mut copies = HashSet::new();
                let mut metadata = aero_core::links::Resolver::new();
                let mut stale = HashSet::new();
                let mut overlay = |editor: &super::Editor| {
                    if let Some(super::Banner::Conflict { copy }) = &editor.banner {
                        copies.insert(copy.clone());
                    }
                    if editor.is_deleted() {
                        return None;
                    }
                    if editor.doc.is_parse_stale() {
                        stale.insert(editor.path.clone());
                    } else {
                        metadata.insert(
                            editor.path.clone(),
                            Some(&editor.title()),
                            &editor.doc.front_matter_aliases(),
                        );
                        metadata.register_identity(&editor.path, &editor.doc);
                    }
                    Some((editor.path.clone(), editor.doc.snapshot()))
                };
                let mut overlays: HashMap<_, _> = super::Editor::live_editors(this.workspace.id(), cx)
                    .into_iter()
                    .filter(|editor| editor.entity_id() != cx.entity_id())
                    .filter_map(|editor| overlay(editor.read(cx)))
                    .collect();
                if let Some((path, snapshot)) = overlay(this) {
                    overlays.insert(path, snapshot);
                }
                let root_metadata = this
                    .doc
                    .parsed_embeds()
                    .zip(this.doc.parsed_links())
                    .map(|(embeds, links)| (embeds.to_vec(), links.to_vec()));
                (
                    this.embed_revision(cx),
                    this.doc.snapshot(),
                    root_metadata,
                    this.workspace.clone(),
                    this.link_preview.catalog.clone(),
                    overlays,
                    metadata,
                    stale,
                    copies,
                )
            })
            else {
                return;
            };
            let origin = revision.path.clone();
            #[cfg(test)]
            let Ok((root_scan_bytes, root_materializations)) = this.update(cx, |this, _| {
                (this.embeds.root_scan_bytes.clone(), this.embeds.root_materializations.clone())
            }) else {
                return;
            };
            let (targets, resolver, resolved, navigation) = cx
                .background_spawn(async move {
                    let directory =
                        directory.unwrap_or_else(|| crate::catalog::Catalog::new(workspace.clone()));
                    let mut resolver = directory.snapshot().map(|s| s.resolver.clone()).unwrap_or_default();
                    let mut documents = HashMap::new();
                    for (path, snapshot) in &overlays {
                        if stale.contains(path) {
                            #[cfg(test)]
                            if path == &origin {
                                root_materializations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                            let doc = Document::from_text(&snapshot.text().to_string());
                            resolver.insert(
                                path.clone(),
                                Some(&doc.title_or(path.stem())),
                                &doc.front_matter_aliases(),
                            );
                            resolver.register_identity(path, &doc);
                            documents.insert(path.clone(), doc);
                        } else {
                            resolver.overlay_note(path, &metadata);
                        }
                    }
                    // A conflict backup is a second version of its open source until the user resolves it.
                    for copy in copies {
                        resolver.remove_identity(&copy);
                    }
                    let root_metadata = root_metadata
                        .or_else(|| {
                            documents.get(&origin).and_then(|doc| {
                                Some((doc.parsed_embeds()?.to_vec(), doc.parsed_links()?.to_vec()))
                            })
                        })
                        .unwrap_or_else(|| {
                            #[cfg(test)]
                            root_scan_bytes
                                .fetch_add(snapshot.text().len(), std::sync::atomic::Ordering::Relaxed);
                            let parsed = snapshot.parse();
                            (parsed.embeds, parsed.links)
                        });
                    let mut targets = HashSet::new();
                    let mut resolved = HashMap::new();
                    let mut navigation = HashMap::new();
                    let mut queue = std::collections::VecDeque::from([(origin.clone(), 0u8, root_metadata)]);
                    #[cfg(test)]
                    let root = origin;
                    while let Some((origin, depth, (embeds, links))) = queue.pop_front() {
                        let embeds = embeds
                            .into_iter()
                            .filter(|e| aero_core::attachments::Kind::for_path(&e.target).is_none())
                            .map(|e| (e.target, e.fragment, true));
                        let links = links
                            .into_iter()
                            .filter(|link| link.fragment.as_deref().is_some_and(|f| f.starts_with('^')))
                            .map(|link| (link.target, link.fragment, false));
                        for (target, fragment, is_embed) in embeds.chain(links) {
                            if depth == 0 && is_embed {
                                targets.insert((target.clone(), fragment.clone()));
                            }
                            let expand = is_embed && depth < EMBED_DEPTH;
                            let resolution = if target.is_empty() {
                                Resolution::Resolved { path: origin.clone(), fragment }
                            } else {
                                resolver.resolve(&target, fragment.as_deref(), origin.parent())
                            };
                            let Resolution::Resolved { path, fragment } = resolution else {
                                continue;
                            };
                            let key = (path.clone(), fragment.clone());
                            if resolved.contains_key(&key) || (!expand && navigation.contains_key(&key)) {
                                continue;
                            }
                            let disk;
                            let doc = if let Some(snapshot) = overlays.get(&path) {
                                Ok(&*documents.entry(path.clone()).or_insert_with(|| {
                                    #[cfg(test)]
                                    if path == root {
                                        root_materializations
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    Document::from_text(&snapshot.text().to_string())
                                }))
                            } else {
                                disk = super::source_cache::read(&workspace, &path);
                                disk.as_deref().map_err(|e| format!("无法读取笔记：{e}"))
                            };
                            let label = doc
                                .as_ref()
                                .map_err(Clone::clone)
                                .and_then(|doc| source_label(doc, &path, fragment.as_deref()));
                            navigation.insert(key.clone(), label);
                            if !expand {
                                continue;
                            }
                            let result = doc.and_then(|doc| {
                                slice(doc, fragment.as_deref()).map(|markdown| EmbeddedSource {
                                    title: doc.title_or(path.stem()),
                                    markdown,
                                })
                            });
                            if let Ok(source) = &result {
                                let metadata = (
                                    aero_core::links::scan_embeds(&source.markdown),
                                    aero_core::links::scan(&source.markdown),
                                );
                                queue.push_back((path, depth + 1, metadata));
                            }
                            resolved.insert(key, result);
                        }
                    }
                    (targets, resolver, resolved, navigation)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.embed_revision(cx) == revision {
                    this.embeds.resolver = Some(resolver);
                    this.embeds.resolved = resolved;
                    this.embeds.navigation = navigation;
                }
                this.receive_embed_scan(revision, targets, cx);
            });
        }));
    }

    fn embed_revision(&self, cx: &App) -> Revision {
        Revision {
            sources: super::live_sources::generation(self.workspace.id(), cx),
            catalog: self.link_preview.resolver_generation,
            epoch: self.io.epoch,
            version: self.doc.version(),
            path: self.path.clone(),
        }
    }

    fn receive_embed_scan(
        &mut self,
        revision: Revision,
        targets: HashSet<(String, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        self.embeds.scan = None;
        if self.embed_revision(cx) != revision {
            self.refresh_embeds(cx);
            return;
        }
        self.embeds.revision = Some(revision);
        self.embeds.targets = targets;
        self.prefetch_embeds(cx);
        cx.notify();
    }

    fn prefetch_embeds(&mut self, cx: &mut Context<Self>) {
        let wanted = &self.embeds.targets;
        // 不再被引用的嵌入丢掉，免得改来改去越攒越多
        self.embeds.entries.retain(|key, _| wanted.contains(key));
        for (target, fragment) in self.embeds.targets.clone() {
            let key = (target.clone(), fragment.clone());
            // 同篇嵌入与解析不出的目标都在渲染时即时算，不进缓存
            let Some(Resolution::Resolved { path, fragment }) =
                self.resolve_link_target(&target, fragment.as_deref())
            else {
                self.embeds.entries.remove(&key);
                continue;
            };
            if path == self.path {
                self.embeds.entries.remove(&key);
                continue;
            }
            if let Some(result) = self.embeds.resolved.get(&(path.clone(), fragment.clone())) {
                let entry = match result {
                    Ok(EmbeddedSource { title, markdown }) => {
                        Entry::Ready { path, title: title.clone(), source: markdown.clone() }
                    }
                    Err(error) => Entry::Failed { path, error: error.clone().into() },
                };
                self.embeds.entries.insert(key, entry);
                continue;
            }
            let cached_path = self.embeds.entries.get(&key).map(|entry| match entry {
                Entry::Loading { path, .. } | Entry::Ready { path, .. } | Entry::Failed { path, .. } => path,
            });
            if cached_path == Some(&path) {
                continue;
            }
            self.embeds.next_request += 1;
            let request = self.embeds.next_request;
            let task = self.load_embed(key.clone(), path.clone(), fragment, request, cx);
            self.embeds.entries.insert(key, Entry::Loading { path, request, _task: task });
        }
    }

    fn load_embed(
        &self,
        key: (String, Option<String>),
        path: WorkspacePath,
        fragment: Option<String>,
        request: u64,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let workspace = self.workspace.clone();
        let epoch = self.io.epoch;
        let origin = self.path.clone();
        cx.spawn(async move |this, cx| {
            let read_path = path.clone();
            let read = cx
                .background_spawn(async move {
                    let doc = super::source_cache::read(&workspace, &read_path).map_err(|e| format!("无法读取笔记：{e}"))?;
                    let source = slice(&doc, fragment.as_deref())?;
                    let title = doc.title_or(read_path.stem());
                    Ok::<_, String>((title, source))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.io.epoch != epoch
                    || this.path != origin
                    || !matches!(this.embeds.entries.get(&key), Some(Entry::Loading { request: pending, .. }) if *pending == request)
                {
                    return;
                }
                this.embeds.entries.insert(
                    key,
                    match read {
                        Ok((title, source)) => Entry::Ready { path, title, source },
                        Err(error) => Entry::Failed { path, error: error.into() },
                    },
                );
                cx.notify();
            });
        })
    }

    /// 别的笔记动了（保存、外部改动、改名、删除）：丢掉它的嵌入缓存与所有失败项，下一帧重读。
    pub fn invalidate_embeds(&mut self, paths: &[WorkspacePath], cx: &mut Context<Self>) {
        super::source_cache::invalidate(self.workspace.id(), paths);
        // An external source event can arrive while the old source is being
        // read. Dropping the owner prevents that result from being applied.
        self.embeds.scan = None;
        self.embeds.revision = None;
        self.embeds.navigation.retain(|(path, _), _| !paths.contains(path));
        self.embeds.resolved.retain(|(path, _), _| !paths.contains(path));
        self.embeds.entries.retain(|_, entry| match entry {
            Entry::Ready { path, .. } => !paths.contains(path),
            Entry::Failed { .. } => false,
            Entry::Loading { path, .. } => !paths.contains(path),
        });
        self.refresh_embeds(cx);
        cx.notify();
    }
}

/// Validate the fragment before making the continuation clickable.
fn source_label(doc: &Document, path: &WorkspacePath, fragment: Option<&str>) -> Result<SourceLabel, String> {
    let title = doc.title_or(path.stem());
    if let Some(id) = fragment.and_then(|f| f.strip_prefix('^')) {
        let block = aero_core::block_refs::resolve(doc, id)?;
        let node = doc.blocks().find(block).ok_or("来源块已不存在")?;
        let excerpt = aero_core::block_refs::excerpt(doc, node);
        return Ok(SourceLabel {
            title,
            excerpt: Some(if excerpt.is_empty() { id.to_owned() } else { excerpt }),
            block: node.persisted_id.as_ref().map(|id| format!("^{id}")),
        });
    }
    if let Some(heading) = fragment {
        super::link_preview::fragment_range(doc, Some(heading))?;
    }
    Ok(SourceLabel { title, excerpt: None, block: None })
}

/// 片段对应的源码；`^id` 是那一块，`#标题` 是那一节，没有片段就是整篇（去掉 front matter）。
pub(super) fn slice(doc: &Document, fragment: Option<&str>) -> Result<String, String> {
    let range = super::link_preview::fragment_range(doc, fragment)?;
    let text = doc.slice(range).to_string();
    let text = match fragment {
        // 整篇嵌入不带 front matter：属性是那篇笔记的，不是这篇的
        None | Some("") => strip_front_matter(&text),
        _ => text.as_str(),
    };
    Ok(text.trim().to_owned())
}

fn strip_front_matter(text: &str) -> &str {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"));
    match rest.and_then(|rest| rest.split_once("\n---")) {
        Some((_, after)) => after.trim_start_matches(['-', '\r', '\n']),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, slice, strip_front_matter};
    use aero_core::{Document, Edit, WorkspacePath};
    use gpui_kit::{TestAppContext, VisualTestContext};
    use std::time::Duration;

    #[gpui_kit::test]
    fn navigation_and_conflicted_embeds_follow_live_edits_and_undo(cx: &mut TestAppContext) {
        use super::super::{Banner, Editor};
        const DOC: &str = "d-01arz3ndektsv4rrffq69g5faw";
        const BLOCK: &str = "b-01arz3ndektsv4rrffq69g5fav";
        let destination = format!("见 [[id:{DOC}#^{BLOCK}|旧名]]。\n\n![[id:{DOC}#^{BLOCK}|旧名]]\n");
        let (_dir, workspace, _, target) = super::super::tests::open(cx, &destination);
        let path = WorkspacePath::new("source.md").unwrap();
        let copy = WorkspacePath::new("source.conflict.md").unwrap();
        let address = format!("id:{DOC}");
        let fragment = format!("^{BLOCK}");
        let disk = format!("---\ntitle: 旧标题\naero:\n  id: {DOC}\n---\n\n**原文** ^{BLOCK}\n");
        workspace.create_bytes(&path, disk.as_bytes()).unwrap();
        let (doc, stamp) = Editor::load(workspace.clone(), path.clone()).unwrap();
        let (source, _) =
            cx.add_window_view(|_, cx| Editor::new(workspace.clone(), path.clone(), doc, stamp, cx));
        cx.run_until_parked();
        let label = |cx: &mut TestAppContext| {
            target.read_with(cx, |e, _| e.navigation_label(&address, &fragment, None))
        };
        assert_eq!(label(cx).as_deref(), Some("旧标题 › 原文"));
        workspace.create_bytes(&copy, disk.replace("原文", "磁盘冲突").as_bytes()).unwrap();
        source.update(cx, |e, cx| {
            e.doc
                .edit(Edit::replace(0..e.doc.len(), disk.replace("旧标题", "新标题").replace("原文", "草稿")))
                .unwrap();
            e.after_doc_change(cx);
            e.set_banner(Some(Banner::Conflict { copy: copy.clone() }), cx);
        });
        cx.run_until_parked();
        assert_eq!(label(cx).as_deref(), Some("新标题 › 草稿"));
        target.read_with(cx, |e, cx| {
            assert!(e.source_conflict(&path, cx));
            assert!(matches!(e.live_embed(&address, Some(&fragment), None, cx),
                Some(super::EmbedView::Ready { source, .. }) if source.contains("草稿")));
            assert_eq!(e.doc.to_string(), destination);
        });
        assert_eq!(workspace.read(&path).unwrap().0.to_string(), disk);
        source.update(cx, |e, cx| {
            e.doc.undo().unwrap();
            e.after_doc_change(cx);
            e.set_banner(Some(Banner::ProtectedConflict), cx);
        });
        cx.run_until_parked();
        assert!(label(cx).is_none(), "ordinary duplicate identities remain ambiguous");
        std::fs::remove_file(workspace.fs_path(&copy)).unwrap();
        target.update(cx, |e, cx| e.invalidate_embeds(std::slice::from_ref(&copy), cx));
        cx.run_until_parked();
        assert_eq!(label(cx).as_deref(), Some("旧标题 › 原文"));
        source.update(cx, |e, cx| e.set_banner(None, cx));
        target.read_with(cx, |e, cx| assert!(!e.source_conflict(&path, cx)));
    }

    #[gpui_kit::test]
    fn deleted_live_source_invalidates_nested_references_and_recovers(cx: &mut TestAppContext) {
        use super::super::Editor;
        use super::EmbedView;
        let (_dir, workspace, _path, target) = super::super::tests::open(cx, "![[middle]]\n");
        let path = WorkspacePath::new("source.md").unwrap();
        let middle_path = WorkspacePath::new("middle.md").unwrap();
        workspace.create_bytes(&path, b"original source\n").unwrap();
        workspace.create_bytes(&middle_path, b"![[source]]\n").unwrap();
        let (doc, stamp) = Editor::load(workspace.clone(), path.clone()).unwrap();
        let (source, _) =
            cx.add_window_view(|_, cx| Editor::new(workspace.clone(), path.clone(), doc, stamp, cx));
        target.update(cx, |e, cx| e.refresh_embeds(cx));
        cx.run_until_parked();
        for restored in ["original source\n", "new source\n"] {
            target.read_with(cx, |e, cx| {
                assert!(matches!(
                    e.live_embed("source", None, Some(&middle_path), cx),
                    Some(EmbedView::Ready { .. })
                ));
                assert!(matches!(
                    e.embed_view_from("source", None, Some(&middle_path)),
                    EmbedView::Ready { .. }
                ));
            });
            std::fs::remove_file(workspace.fs_path(&path)).unwrap();
            source.update(cx, |e, cx| e.mark_deleted(cx));
            target.read_with(cx, |e, cx| {
                assert!(
                    matches!(
                        e.live_embed("source", None, Some(&middle_path), cx),
                        Some(EmbedView::Failed(_))
                    ),
                    "deleted source cannot render retained editor text"
                );
            });
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            target.read_with(cx, |e, _| {
                assert!(
                    matches!(e.embed_view_from("source", None, Some(&middle_path)), EmbedView::Failed(_)),
                    "nested cached source must also become unavailable"
                );
            });
            assert_eq!(
                source.read_with(cx, |e, _| e.doc.to_string()),
                "original source\n",
                "recovery buffer remains available to the user"
            );
            workspace.create_bytes(&path, restored.as_bytes()).unwrap();
            source.update(cx, |e, cx| e.check_external(cx));
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            assert!(!source.read_with(cx, |e, _| e.is_deleted()));
            target.read_with(cx, |e, cx| {
                assert!(matches!(e.live_embed("source", None, Some(&middle_path), cx), Some(EmbedView::Ready { source, .. }) if source == restored.trim_end()));
                assert!(matches!(e.embed_view_from("source", None, Some(&middle_path)), EmbedView::Ready { source, .. } if source == restored.trim_end()), "restoring identical bytes must notify subscribers too");
            });
        }
    }

    #[gpui_kit::test]
    fn embed_scans_coalesce_edits_and_reuse_a_current_snapshot(cx: &mut TestAppContext) {
        let (_dir, _workspace, _path, editor) = super::super::tests::open(cx, "![[first]]");
        editor.update(cx, |editor, cx| editor.refresh_embeds(cx));
        cx.run_until_parked();
        editor.update(cx, |editor, cx| {
            assert!(editor.embeds.targets.contains(&("first".into(), None)));
            assert_eq!(editor.embeds.scan_count, 1);
            for _ in 0..10 {
                editor.refresh_embeds(cx);
            }
            assert!(editor.embeds.scan.is_none());
            for target in ["middle", "latest"] {
                editor.doc.edit(Edit::replace(0..editor.doc.len(), format!("![[{target}]]"))).unwrap();
                editor.refresh_embeds(cx);
            }
            assert_eq!(editor.embeds.scan_count, 1, "scan must not run in the editing callback");
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.embeds.scan_count, 2);
            assert_eq!(editor.embeds.targets.len(), 1);
            assert!(editor.embeds.targets.contains(&("latest".into(), None)));
            assert!(editor.embeds.scan.is_none());
        });
    }

    #[gpui_kit::test]
    fn embed_scan_rejects_a_reply_from_before_reload_even_at_the_same_version(cx: &mut TestAppContext) {
        let (_dir, _workspace, _path, editor) = super::super::tests::open(cx, "![[old]]");
        let visual = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        editor.update(visual, |editor, cx| {
            let old = editor.embed_revision(cx);
            let stamp = editor.stamp;
            editor.install_document(Document::from_text("![[new]]"), stamp, cx);
            assert_eq!(old.version, editor.doc.version());
            editor.receive_embed_scan(old, [("old".into(), None)].into_iter().collect(), cx);
            assert!(!editor.embeds.targets.contains(&("old".into(), None)));
        });
        visual.run_until_parked();
        editor.read_with(visual, |editor, _| {
            assert_eq!(editor.embeds.targets.len(), 1);
            assert!(editor.embeds.targets.contains(&("new".into(), None)));
        });
    }

    #[gpui_kit::test]
    fn completed_embed_load_cannot_restore_an_evicted_entry(cx: &mut TestAppContext) {
        let (dir, _workspace, _path, editor) = super::super::tests::open(cx, "![[b]]");
        std::fs::write(dir.path().join("b.md"), "target body").unwrap();
        editor.update(cx, |editor, cx| {
            let key = ("b".into(), None);
            let path = WorkspacePath::new("b.md").unwrap();
            let task = editor.load_embed(key.clone(), path.clone(), None, 1, cx);
            editor.embeds.entries.insert(key.clone(), Entry::Loading { path, request: 1, _task: task });
            let Entry::Loading { _task, .. } = editor.embeds.entries.remove(&key).unwrap() else {
                unreachable!()
            };
            // Let an already accepted load finish after eviction to exercise
            // the callback guard rather than relying on task cancellation.
            _task.detach();
        });
        cx.run_until_parked();
        editor.read_with(cx, |editor, _| assert!(editor.embeds.entries.is_empty()));
    }

    #[test]
    fn embedded_source_keeps_markdown_and_drops_front_matter() {
        let doc = Document::from_text(
            "---\ntitle: T\n---\n\n# 一\n\n正文 **粗**\n\n## 二\n\n表格前 ^mark\n\n| A |\n| --- |\n| x |\n",
        );
        // 整篇：去掉 front matter，其余源码原样（渲染器负责画）
        let whole = slice(&doc, None).unwrap();
        assert!(whole.starts_with("# 一"), "{whole:?}");
        assert!(whole.contains("**粗**") && whole.contains("| --- |"));
        assert!(!whole.contains("title: T"));
        // 章节：含子标题，到下一个同级标题为止
        let first = slice(&doc, Some("一")).unwrap();
        assert!(first.starts_with("# 一") && first.contains("## 二"), "子标题要留在章节里: {first:?}");
        let second = slice(&doc, Some("二")).unwrap();
        assert!(second.starts_with("## 二") && second.contains("| x |"), "{second:?}");
        // 块：正好那一块，`^id` 一起带着（渲染时不显示）
        assert_eq!(slice(&doc, Some("^mark")).unwrap(), "表格前 ^mark");
        // 找不到的片段是错误，不是空内容
        assert!(slice(&doc, Some("没有这节")).is_err());
        assert!(slice(&doc, Some("^nope")).is_err());
        // 同级标题处截断
        let peers = Document::from_text("## 甲\n\n甲正文\n\n## 乙\n\n乙正文\n");
        assert_eq!(slice(&peers, Some("甲")).unwrap(), "## 甲\n\n甲正文");
    }

    #[test]
    fn front_matter_stripping_leaves_documents_without_it_alone() {
        assert_eq!(strip_front_matter("# T\n"), "# T\n");
        assert_eq!(strip_front_matter("---\na: 1\n---\n# T\n"), "# T\n");
        assert_eq!(strip_front_matter("---\r\na: 1\r\n---\r\n# T\r\n"), "# T\r\n");
        // 只有开头的 `---`（没有闭合）不算 front matter，原样保留
        assert_eq!(strip_front_matter("---\nnot closed\n"), "---\nnot closed\n");
    }
}
