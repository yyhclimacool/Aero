//! 文档底部的入链、出链、未链接提及与局部图谱，滚动交给外层 Editor。

use std::time::Duration;

use aero_core::{FileStamp, Snapshot, WorkspacePath};
use aero_index::Backlink;
use gpui_kit::assets::IconName;
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::search::{Phase, SearchService};

const LIMIT: usize = 200;

#[derive(Debug, PartialEq, Eq)]
struct OutgoingLink {
    label: String,
    url: String,
}

impl OutgoingLink {
    fn target_label(&self) -> String {
        let Some((target, fragment)) = aero_core::links::decode_note_url(&self.url) else {
            return self.url.clone();
        };
        let target = if target.is_empty() { "本文".into() } else { target };
        match fragment.filter(|fragment| !fragment.is_empty()) {
            Some(fragment) => format!("{target} › {fragment}"),
            None => target,
        }
    }
}

#[derive(Default)]
struct OutgoingLinks {
    links: Vec<OutgoingLink>,
    truncated: bool,
}

fn extract_outgoing(src: &str) -> OutgoingLinks {
    let mut analysis = aero_core::markup::analyze(src);
    // markup 为编辑器省略空标签的可点击区间，但仍留下相邻的开、闭隐藏区间。
    // 只给 AST 已确认的空标签填空格，再解析一次；不能扫描裸 []，否则会误认代码 / 转义。
    let empty_labels: Vec<_> = analysis
        .conceal
        .windows(2)
        .filter_map(|pair| {
            let (open, close) = (&pair[0], &pair[1]);
            let opening = src.get(open.clone())?;
            (open.end == close.start
                && (opening == "[" || opening == "![" || opening.starts_with("[["))
                && src.get(close.clone())?.starts_with(']'))
            .then_some(open.end)
        })
        .collect();
    let padded;
    let src = if empty_labels.is_empty() {
        src
    } else {
        let mut text = String::with_capacity(src.len() + empty_labels.len());
        let mut from = 0;
        for at in empty_labels {
            text.push_str(&src[from..at]);
            text.push(' ');
            from = at;
        }
        text.push_str(&src[from..]);
        padded = text;
        analysis = aero_core::markup::analyze(&padded);
        &padded
    };
    let mut page = OutgoingLinks::default();
    let mut seen = std::collections::HashSet::new();
    analysis.links.sort_by_key(|(range, _)| range.start);
    for (mut range, url) in analysis.links {
        if !seen.insert(url.clone()) {
            continue;
        }
        if page.links.len() == LIMIT {
            page.truncated = true;
            break;
        }
        // markup 的括号计数没有跳过转义的 ]；从标签起点恢复可见标签的边界。
        if src[..range.start].ends_with('[') && !src[..range.start].ends_with("[[") {
            range.end = markdown_label_end(src, range.start).unwrap_or(range.end);
        }
        let label =
            aero_core::index::plain_text(src.get(range).unwrap_or(""), &aero_core::BlockKind::Paragraph);
        let label = label.trim();
        page.links
            .push(OutgoingLink { label: if label.is_empty() { url.clone() } else { label.to_owned() }, url });
    }
    page
}

fn markdown_label_end(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut at = start;
    let mut depth = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'`' => {
                let count = bytes[at..].iter().take_while(|&&b| b == b'`').count();
                let delimiter = &src[at..at + count];
                if let Some(end) = src[at + count..].find(delimiter) {
                    at += count + end + count;
                    continue;
                }
                at += count;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

pub enum ReferenceOpened {
    Backlink(Backlink),
    Outgoing(String),
    Mention(crate::mentions::Mention),
    Graph(WorkspacePath),
}
impl EventEmitter<ReferenceOpened> for BacklinksView {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReferenceTab {
    Incoming,
    Outgoing,
    Mentions,
    Graph,
}

pub struct BacklinksView {
    service: Entity<SearchService>,
    note: Option<WorkspacePath>,
    hits: Vec<Backlink>,
    total: Option<u64>,
    matched: u64,
    /// 每页取多少条；测试里调小，正常使用 [`LIMIT`]。
    page_size: usize,
    /// 已翻到最后一页（这一页不足 `page_size` 条），再点也取不到更多。
    exhausted: bool,
    tab: ReferenceTab,
    mentions: Option<crate::mentions::MentionPage>,
    mentions_error: Option<String>,
    mentions_task: Option<Task<()>>,
    mentions_generation: u64,
    graph: Option<crate::local_graph::Graph>,
    graph_error: Option<String>,
    graph_task: Option<Task<()>>,
    graph_generation: u64,
    graph_depth: usize,
    graph_view: crate::local_graph::Viewport,
    graph_bounds: Option<Bounds<Pixels>>,
    selected_block: Option<String>,
    only_block: bool,
    editor_subscription: Option<Subscription>,
    editor_epoch: u64,
    outgoing: OutgoingLinks,
    outgoing_key: Option<(FileStamp, u64)>,
    outgoing_task: Option<Task<()>>,
    outgoing_loading: bool,
    generation: u64,
    loading: bool,
    error: Option<String>,
    query: Option<Task<()>>,
    _subscription: Subscription,
}

impl BacklinksView {
    pub fn new(service: Entity<SearchService>, cx: &mut Context<Self>) -> Self {
        // 初次建库完成，以及保存 / 重命名 / 删除 / 外部变化完成后都会通知。
        let subscription = cx.observe(&service, |this, _, cx| this.refresh(cx));
        Self {
            service,
            note: None,
            hits: Vec::new(),
            total: None,
            matched: 0,
            page_size: LIMIT,
            exhausted: false,
            tab: ReferenceTab::Incoming,
            mentions: None,
            mentions_error: None,
            mentions_task: None,
            mentions_generation: 0,
            graph: None,
            graph_error: None,
            graph_task: None,
            graph_generation: 0,
            graph_depth: crate::local_graph::DEFAULT_DEPTH,
            graph_view: crate::local_graph::Viewport::default(),
            graph_bounds: None,
            selected_block: None,
            only_block: false,
            editor_subscription: None,
            editor_epoch: 0,
            outgoing: OutgoingLinks::default(),
            outgoing_key: None,
            outgoing_task: None,
            outgoing_loading: false,
            generation: 0,
            loading: false,
            error: None,
            query: None,
            _subscription: subscription,
        }
    }

    pub(crate) fn presentation(&self) -> ReferenceTab {
        self.tab
    }

    pub(crate) fn set_presentation(&mut self, tab: ReferenceTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.refresh(cx);
        }
    }

    pub fn set_note(&mut self, note: Option<WorkspacePath>, cx: &mut Context<Self>) {
        if self.note == note {
            return;
        }
        self.note = note;
        self.graph_view.reset();
        self.graph_bounds = None;
        if self.tab != ReferenceTab::Graph {
            self.tab = ReferenceTab::Incoming;
        }
        self.selected_block = None;
        self.only_block = false;
        self.editor_subscription = None;
        self.editor_epoch += 1;
        self.outgoing_task = None;
        self.outgoing_key = None;
        self.outgoing = OutgoingLinks::default();
        self.outgoing_loading = false;
        self.refresh(cx);
    }

    pub fn set_editor(
        &mut self,
        editor: &Entity<crate::editor::Editor>,
        selected_block: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.editor_epoch += 1;
        let epoch = self.editor_epoch;
        self.editor_subscription = Some(cx.observe(editor, |this, editor, cx| {
            let editor = editor.read(cx);
            if this.note.as_ref() != Some(editor.path()) {
                return;
            }
            let selected_block = editor.selected_reference(cx);
            let (stamp, snapshot) = editor.reference_snapshot();
            this.set_selected_block(selected_block, cx);
            this.sync_outgoing(stamp, snapshot, cx);
        }));
        // connect_backlinks 正在 Editor::update 内，当前栈不能再次 read Editor。
        let editor = editor.downgrade();
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| {
                if epoch != this.editor_epoch {
                    return;
                }
                let Some(editor) = editor.upgrade() else { return };
                let editor = editor.read(cx);
                if this.note.as_ref() != Some(editor.path()) {
                    return;
                }
                let (stamp, snapshot) = editor.reference_snapshot();
                this.set_selected_block(selected_block, cx);
                this.sync_outgoing(stamp, snapshot, cx);
            });
        });
    }

    fn sync_outgoing(&mut self, stamp: FileStamp, snapshot: Snapshot, cx: &mut Context<Self>) {
        let Some(note) = self.note.clone() else { return };
        let key = (stamp, snapshot.version());
        if self.outgoing_key == Some(key) {
            return;
        }
        self.outgoing_key = Some(key);
        self.outgoing_task = None;
        self.outgoing_loading = true;
        self.outgoing_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            // Rope 物化和 Markdown 解析都在 debounce 之后、后台线程中进行。
            let links =
                cx.background_spawn(async move { extract_outgoing(&snapshot.text().to_string()) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.note.as_ref() != Some(&note) || this.outgoing_key != Some(key) {
                    return;
                }
                this.outgoing = links;
                this.outgoing_loading = false;
                this.outgoing_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_selected_block(&mut self, block: Option<String>, cx: &mut Context<Self>) {
        if block == self.selected_block {
            return;
        }
        self.selected_block = block;
        if self.only_block {
            self.only_block = self.selected_block.is_some();
            self.refresh(cx);
        } else {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn total(&self) -> Option<u64> {
        self.total
    }

    fn filter(&mut self, only_block: bool, cx: &mut Context<Self>) {
        if self.only_block == only_block {
            return;
        }
        self.only_block = only_block;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.graph_view.cancel_drag();
        self.graph_generation += 1;
        self.graph_task = None;
        self.graph = None;
        self.graph_error = None;
        if self.tab == ReferenceTab::Graph {
            self.load_graph(cx);
        }
        self.mentions_generation += 1;
        self.mentions_task = None;
        self.mentions = None;
        self.mentions_error = None;
        if self.tab == ReferenceTab::Mentions {
            self.load_mentions(cx);
        }
        self.generation += 1;
        self.query = None;
        self.error = None;
        self.hits.clear();
        self.total = None;
        self.matched = 0;
        self.exhausted = false;
        self.loading = false;
        cx.notify();
        let Some(note) = self.note.clone() else { return };
        if !matches!(self.service.read(cx).phase(), Phase::Idle) {
            return;
        }
        self.loading = true;
        let generation = self.generation;
        let fragment = self.selected_block.as_ref().filter(|_| self.only_block).map(|id| format!("^{id}"));
        let page_size = self.page_size;
        let task = self.service.read(cx).backlinks_page(note, fragment, page_size, 0, cx);
        self.query = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(page) => {
                        this.total = Some(page.total);
                        this.matched = page.matched;
                        this.exhausted = page.hits.len() < page_size;
                        this.hits = page.hits;
                    }
                    Err(error) => {
                        this.hits.clear();
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 还有没列出的反链时取下一页，追加到现有列表后面；翻页期间不改筛选条件。
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.error.is_some() || self.exhausted || self.hits.len() as u64 >= self.matched {
            return;
        }
        let Some(note) = self.note.clone() else { return };
        if !matches!(self.service.read(cx).phase(), Phase::Idle) {
            return;
        }
        self.loading = true;
        cx.notify();
        let generation = self.generation;
        let fragment = self.selected_block.as_ref().filter(|_| self.only_block).map(|id| format!("^{id}"));
        let page_size = self.page_size;
        let offset = self.hits.len();
        let task = self.service.read(cx).backlinks_page(note, fragment, page_size, offset, cx);
        self.query = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(page) => {
                        this.total = Some(page.total);
                        this.matched = page.matched;
                        this.exhausted = page.hits.len() < page_size;
                        for hit in page.hits {
                            // 来源在两页之间被改过的话，同一条引用可能落在两页里。
                            if !this.hits.iter().any(|existing| {
                                existing.path == hit.path
                                    && existing.range == hit.range
                                    && existing.source_hash == hit.source_hash
                            }) {
                                this.hits.push(hit);
                            }
                        }
                    }
                    Err(error) => {
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn load_graph(&mut self, cx: &mut Context<Self>) {
        if self.graph_task.is_some() || self.graph.is_some() {
            return;
        }
        let Some(note) = self.note.clone() else { return };
        self.graph_generation += 1;
        let generation = self.graph_generation;
        let task = self.service.read(cx).local_graph(note, self.graph_depth, cx);
        self.graph_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.graph_generation != generation {
                    return;
                }
                this.graph_task = None;
                match result {
                    Ok(graph) => {
                        if let Some(note) = &this.note {
                            this.graph_view.retain(note, &graph);
                        }
                        this.graph = Some(graph);
                    }
                    Err(error) => this.graph_error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn graph_point(&self, position: Point<Pixels>) -> Option<(Point<f32>, Point<f32>)> {
        let bounds = self.graph_bounds?;
        let size = point(f32::from(bounds.size.width), f32::from(bounds.size.height));
        if size.x <= 0. || size.y <= 0. {
            return None;
        }
        Some((
            point(
                f32::from(position.x - bounds.left()) / size.x,
                f32::from(position.y - bounds.top()) / size.y,
            ),
            size,
        ))
    }

    fn graph_drag_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.graph_view.is_dragging() {
            return;
        }
        cx.stop_propagation();
        if let Some((point, size)) = self.graph_point(event.position)
            && self.graph_view.update_drag(point, size)
        {
            cx.notify();
        }
    }

    fn graph_drag_end(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if !self.graph_view.is_dragging() {
            return;
        }
        cx.stop_propagation();
        if let Some((point, size)) = self.graph_point(event.position) {
            self.graph_view.update_drag(point, size);
        }
        if let Some(path) = self.graph_view.finish_drag()
            && self.note.as_ref() != Some(&path)
        {
            cx.emit(ReferenceOpened::Graph(path));
        }
        cx.notify();
    }

    fn graph_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.modifiers.platform {
            cx.propagate();
            return;
        }
        cx.stop_propagation();
        let Some((anchor, _)) = self.graph_point(event.position) else { return };
        let delta = f32::from(event.delta.pixel_delta(px(24.)).y);
        if delta == 0. {
            return;
        }
        self.graph_view.cancel_drag();
        self.graph_view.zoom_at((delta.clamp(-120., 120.) * 0.002).exp(), anchor);
        cx.notify();
    }

    fn change_graph_depth(&mut self, depth: usize, cx: &mut Context<Self>) {
        if self.graph_depth == depth {
            return;
        }
        self.graph_depth = depth;
        self.graph_view.cancel_drag();
        self.graph = None;
        self.graph_error = None;
        self.graph_task = None;
        self.load_graph(cx);
    }

    fn render_graph(&self, graph: &crate::local_graph::Graph, cx: &Context<Self>) -> AnyElement {
        use crate::local_graph::{NODE_HEIGHT, NODE_WIDTH};
        let center = self.note.as_ref().expect("graph has an active note").clone();
        let positions = crate::local_graph::positions(graph, &center);
        let edges: Vec<_> = graph
            .edges
            .iter()
            .map(|edge| {
                let source =
                    self.graph_view.screen(self.graph_view.position(&edge.source, positions[&edge.source]));
                let target =
                    self.graph_view.screen(self.graph_view.position(&edge.target, positions[&edge.target]));
                (source, target)
            })
            .collect();
        let border = cx.theme().border;
        let line_color = cx.theme().muted_foreground;
        let measuring = cx.weak_entity();
        let painting = cx.weak_entity();
        let generation = self.graph_generation;
        let graph_node = |path: WorkspacePath, title: String, label: String| {
            let world = self.graph_view.position(&path, positions[&path]);
            let position = self.graph_view.screen(world);
            let current = path == center;
            let selector =
                if current { format!("graph-center:{path}") } else { format!("graph-node:{path}") };
            v_flex()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .absolute()
                .left(relative(position.x))
                .top(relative(position.y))
                .ml(px(-NODE_WIDTH / 2.))
                .mt(px(-NODE_HEIGHT / 2.))
                .w(px(NODE_WIDTH))
                .h(px(NODE_HEIGHT))
                .px_2()
                .gap_1()
                .justify_center()
                .rounded_md()
                .bg(if current { cx.theme().accent } else { cx.theme().background })
                .border_1()
                .border_color(border)
                .text_sm()
                .cursor_pointer()
                .child(
                    div()
                        .truncate()
                        .text_color(if current { cx.theme().foreground } else { cx.theme().info })
                        .child(title),
                )
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(label))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        if this.graph_generation != generation {
                            return;
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        if let Some((pointer, _)) = this.graph_point(event.position) {
                            this.graph_view.start_drag(path.clone(), world, pointer);
                        }
                    }),
                )
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .children((1..=3).map(|depth| {
                        let selector = format!("graph-depth-{depth}");
                        div().debug_selector(move || selector.clone()).child(
                            Button::new(SharedString::from(format!("graph-depth-{depth}")))
                                .ghost()
                                .xsmall()
                                .label(format!("{depth} 跳"))
                                .selected(self.graph_depth == depth)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.change_graph_depth(depth, cx)),
                                ),
                        )
                    }))
                    .child(div().debug_selector(|| "graph-zoom-out".into()).child(
                        Button::new("graph-zoom-out").ghost().xsmall().label("缩小").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.graph_view.zoom_at(1. / 1.2, point(0.5, 0.5));
                                cx.notify();
                            },
                        )),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{:.0}%", self.graph_view.zoom() * 100.)),
                    )
                    .child(div().debug_selector(|| "graph-zoom-in".into()).child(
                        Button::new("graph-zoom-in").ghost().xsmall().label("放大").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.graph_view.zoom_at(1.2, point(0.5, 0.5));
                                cx.notify();
                            },
                        )),
                    ))
                    .child(div().debug_selector(|| "graph-reset".into()).child(
                        Button::new("graph-reset").ghost().xsmall().label("重置").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.graph_view.reset();
                                cx.notify();
                            },
                        )),
                    )),
            )
            .child(
                div()
                    .id("local-graph")
                    .debug_selector(|| "local-graph".into())
                    .relative()
                    .w_full()
                    .h(px(360.))
                    .overflow_hidden()
                    .on_scroll(cx.listener(Self::graph_scroll))
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let _ = measuring.update(cx, |this, _| this.graph_bounds = Some(bounds));
                            },
                            move |bounds, _, window, _| {
                                let moving = painting.clone();
                                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                    if phase.capture() {
                                        let _ = moving.update(cx, |this, cx| this.graph_drag_move(event, cx));
                                    }
                                });
                                let ending = painting.clone();
                                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                    if phase.capture() && event.button == MouseButton::Left {
                                        let _ = ending.update(cx, |this, cx| this.graph_drag_end(event, cx));
                                    }
                                });
                                let mut builder = PathBuilder::stroke(px(1.));
                                for (source, target) in &edges {
                                    let source =
                                        point(bounds.size.width * source.x, bounds.size.height * source.y);
                                    let target =
                                        point(bounds.size.width * target.x, bounds.size.height * target.y);
                                    let delta = target - source;
                                    let dx = f32::from(delta.x);
                                    let dy = f32::from(delta.y);
                                    let length = (dx * dx + dy * dy).sqrt();
                                    if length < 1. {
                                        continue;
                                    }
                                    let cut = ((NODE_WIDTH / 2.) / dx.abs().max(0.001))
                                        .min((NODE_HEIGHT / 2.) / dy.abs().max(0.001))
                                        .min(0.45);
                                    let start = bounds.origin + source + delta * cut;
                                    let end = bounds.origin + target - delta * cut;
                                    builder.move_to(start);
                                    builder.line_to(end);
                                    let unit = point(px(dx / length), px(dy / length));
                                    let normal = point(-unit.y, unit.x);
                                    builder.move_to(end - unit * 6. + normal * 3.);
                                    builder.line_to(end);
                                    builder.line_to(end - unit * 6. - normal * 3.);
                                }
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, line_color);
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(graph_node(center.clone(), graph.title.clone(), "当前笔记".into()))
                    .children(graph.neighbors.iter().map(|node| {
                        let direction = match (node.incoming, node.outgoing) {
                            (true, true) => " · 双向",
                            (true, false) => " · 入链",
                            (false, true) => " · 出链",
                            _ => "",
                        };
                        graph_node(
                            node.path.clone(),
                            node.title.clone(),
                            format!("{} 跳{direction}", node.distance),
                        )
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("拖动节点调整位置，点击打开笔记；⌘ + 滚轮缩放，箭头指向链接目标。"),
            )
            .into_any_element()
    }

    fn load_mentions(&mut self, cx: &mut Context<Self>) {
        if self.mentions_task.is_some() || self.mentions.is_some() {
            return;
        }
        let Some(note) = self.note.clone() else { return };
        self.mentions_generation += 1;
        let generation = self.mentions_generation;
        let task = self.service.read(cx).unlinked_mentions(note, cx);
        self.mentions_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.mentions_generation != generation {
                    return;
                }
                this.mentions_task = None;
                match result {
                    Ok(page) => this.mentions = Some(page),
                    Err(error) => this.mentions_error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[cfg(test)]
    fn mentions(&self) -> &[crate::mentions::Mention] {
        self.mentions.as_ref().map_or(&[], |page| page.hits.as_slice())
    }

    #[cfg(test)]
    fn mentions_loading(&self) -> bool {
        self.mentions_task.is_some()
    }

    fn render_mention(&self, hit: &crate::mentions::Mention, ix: usize, cx: &Context<Self>) -> AnyElement {
        let hit = hit.clone();
        let link_color = cx.theme().info;
        let hover = cx.theme().list_hover;
        v_flex()
            .id(("mention", ix))
            .debug_selector(move || format!("mention-{ix}"))
            .w_full()
            .min_w_0()
            .gap_1()
            .py_2()
            .text_sm()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(div().text_color(link_color).child(hit.title.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{} · {}", hit.path, hit.name)),
            )
            .child(div().truncate().child(hit.body.clone()))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ReferenceOpened::Mention(hit.clone()));
            }))
            .into_any_element()
    }

    #[cfg(test)]
    pub fn hits(&self) -> &[Backlink] {
        &self.hits
    }

    fn render_hit(&self, ix: usize, cx: &Context<Self>) -> AnyElement {
        let hit = self.hits[ix].clone();
        let hint = format!("{}\n{}", hit.path, hit.label);
        let link_color = cx.theme().info;
        h_flex()
            .id(SharedString::from(format!("backlink-{ix}")))
            .debug_selector(move || format!("backlink-{ix}"))
            .w_full()
            .min_w_0()
            .gap_2()
            .py_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .cursor_pointer()
            .hover(move |s| s.text_color(link_color))
            .child(Icon::new(IconName::FileText).size(px(18.)).text_color(link_color))
            .child(div().flex_1().min_w_0().truncate().child(hit.title.clone()))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ReferenceOpened::Backlink(hit.clone()));
            }))
            .into_any_element()
    }

    fn render_outgoing(&self, ix: usize, cx: &Context<Self>) -> AnyElement {
        let link = &self.outgoing.links[ix];
        let url = link.url.clone();
        let target = link.target_label();
        let label = if link.label == link.url { target.clone() } else { link.label.clone() };
        let link_color = cx.theme().info;
        h_flex()
            .id(SharedString::from(format!("outgoing-link-{ix}")))
            .debug_selector(move || format!("outgoing-link-{ix}"))
            .w_full()
            .min_w_0()
            .gap_2()
            .py_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .cursor_pointer()
            .hover(move |s| s.text_color(link_color))
            .child(Icon::new(IconName::FileText).size(px(18.)).text_color(link_color))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(target.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ReferenceOpened::Outgoing(url.clone()));
            }))
            .into_any_element()
    }
}

impl Render for BacklinksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let outgoing_status = if self.note.is_none() {
            "打开一篇笔记以查看链接。".to_owned()
        } else if self.outgoing_loading || self.outgoing_key.is_none() {
            "正在更新本文链接…".to_owned()
        } else if self.outgoing.links.is_empty() {
            "本文还没有引用链接。".to_owned()
        } else if self.outgoing.truncated {
            format!("按地址去重，仅显示前 {LIMIT} 条链接。")
        } else {
            format!("{} 条链接", self.outgoing.links.len())
        };
        let status = if self.note.is_none() {
            "打开一篇笔记以查看反链。".to_owned()
        } else if let Some(error) = &self.error {
            format!("无法读取反链：{error}")
        } else {
            match self.service.read(cx).phase() {
                Phase::Failed(_) => "索引不可用，暂时无法查看反链。".to_owned(),
                Phase::Opening | Phase::Syncing { .. } => "索引中，完成后显示反链…".to_owned(),
                Phase::Idle if self.loading => "正在更新反链…".to_owned(),
                Phase::Idle if self.matched == 0 => {
                    if self.only_block {
                        "此块还没有反向链接。".into()
                    } else {
                        "还没有其他笔记链接到这里。".into()
                    }
                }
                Phase::Idle if self.matched > self.hits.len() as u64 && self.exhausted => {
                    format!("共 {} 条反向链接，显示 {} 条；其余来源已变化。", self.matched, self.hits.len())
                }
                Phase::Idle if self.matched > self.hits.len() as u64 => {
                    format!("共 {} 条反向链接，显示 {} 条。", self.matched, self.hits.len())
                }
                Phase::Idle => format!("{} 条反向链接", self.matched),
            }
        };
        let incoming_count = self.total.map_or_else(|| "…".to_owned(), |total| total.to_string());
        let outgoing_count = if self.outgoing_key.is_none() {
            "…".to_owned()
        } else {
            format!("{}{}", self.outgoing.links.len(), if self.outgoing.truncated { "+" } else { "" })
        };
        let foreground = cx.theme().foreground;
        let tab = |tab: ReferenceTab, label: String| {
            let active = self.tab == tab;
            let (id, active_id) = match tab {
                ReferenceTab::Incoming => ("references-tab-incoming", "references-incoming-active"),
                ReferenceTab::Outgoing => ("references-tab-outgoing", "references-outgoing-active"),
                ReferenceTab::Mentions => ("references-tab-mentions", "references-mentions-active"),
                ReferenceTab::Graph => ("references-tab-graph", "references-graph-active"),
            };
            div()
                .id(id)
                .debug_selector(move || id.into())
                .relative()
                .py_3()
                .text_sm()
                .text_color(if active { foreground } else { muted })
                .cursor_pointer()
                .child(label)
                .when(active, |el| {
                    el.child(
                        div()
                            .debug_selector(move || active_id.into())
                            .absolute()
                            .bottom(px(-1.))
                            .left_0()
                            .right_0()
                            .h(px(3.))
                            .rounded_md()
                            .bg(foreground),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.tab != tab {
                        this.tab = tab;
                        match tab {
                            ReferenceTab::Mentions => this.load_mentions(cx),
                            ReferenceTab::Graph => this.load_graph(cx),
                            _ => {}
                        }
                        cx.notify();
                    }
                }))
        };
        let rows: Vec<_> = match self.tab {
            ReferenceTab::Graph => {
                self.graph.as_ref().map_or_else(Vec::new, |graph| vec![self.render_graph(graph, cx)])
            }
            ReferenceTab::Outgoing => {
                (0..self.outgoing.links.len()).map(|ix| self.render_outgoing(ix, cx)).collect()
            }
            ReferenceTab::Incoming => (0..self.hits.len()).map(|ix| self.render_hit(ix, cx)).collect(),
            ReferenceTab::Mentions => self.mentions.as_ref().map_or_else(Vec::new, |page| {
                page.hits.iter().enumerate().map(|(ix, hit)| self.render_mention(hit, ix, cx)).collect()
            }),
        };
        let has_more = self.tab == ReferenceTab::Incoming
            && self.error.is_none()
            && !self.exhausted
            && self.matched > self.hits.len() as u64;
        let more = has_more.then(|| {
            let remaining = self.matched - self.hits.len() as u64;
            div()
                .id("backlinks-load-more")
                .debug_selector(|| "backlinks-load-more".into())
                .w_full()
                .py_2()
                .text_sm()
                .text_color(cx.theme().info)
                .cursor_pointer()
                .child(format!("加载更多（还有 {remaining} 条）"))
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.load_more(cx);
                }))
                .into_any_element()
        });
        let status = match self.tab {
            ReferenceTab::Graph => Some(if self.note.is_none() {
                "打开一篇笔记以查看局部图谱。".into()
            } else if let Some(error) = &self.graph_error {
                format!("无法读取局部图谱：{error}")
            } else if let Some(graph) = &self.graph {
                if graph.neighbors.is_empty() {
                    format!("{} 跳范围内还没有关联笔记。", self.graph_depth)
                } else if graph.truncated {
                    format!(
                        "图谱已截断：最多 {} 个节点（含本文）和 {} 条连线。",
                        crate::local_graph::NODE_LIMIT,
                        crate::local_graph::EDGE_LIMIT
                    )
                } else {
                    format!(
                        "{} 篇关联笔记 · {} 条连线 · {} 跳范围",
                        graph.neighbors.len(),
                        graph.edges.len(),
                        self.graph_depth
                    )
                }
            } else {
                "正在读取局部图谱…".into()
            }),
            ReferenceTab::Outgoing => (self.outgoing_loading
                || self.outgoing_key.is_none()
                || self.outgoing.links.is_empty()
                || self.outgoing.truncated)
                .then_some(outgoing_status),
            ReferenceTab::Incoming => (self.loading
                || self.error.is_some()
                || self.matched == 0
                || self.matched > self.hits.len() as u64
                || !matches!(self.service.read(cx).phase(), Phase::Idle))
            .then_some(status),
            ReferenceTab::Mentions => Some(if self.note.is_none() {
                "打开一篇笔记以查看未链接提及。".into()
            } else if let Some(error) = &self.mentions_error {
                format!("无法读取未链接提及：{error}")
            } else if let Some(page) = &self.mentions {
                if page.hits.is_empty() {
                    "还没有其他笔记提到本文的名字。".into()
                } else if page.truncated {
                    format!("仅显示前 {} 条未链接提及。", page.hits.len())
                } else {
                    format!("{} 条未链接提及", page.hits.len())
                }
            } else {
                "正在查找未链接提及…".into()
            }),
        };
        let results_id = match self.tab {
            ReferenceTab::Incoming => "backlink-results",
            ReferenceTab::Outgoing => "outgoing-links",
            ReferenceTab::Mentions => "mention-results",
            ReferenceTab::Graph => "graph-results",
        };
        v_flex()
            .id("document-links")
            .debug_selector(|| "document-links".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .gap_6()
                    .flex_wrap()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(tab(ReferenceTab::Incoming, format!("本文被引用({incoming_count})")))
                    .child(tab(ReferenceTab::Outgoing, format!("本文引用({outgoing_count})")))
                    .child(tab(ReferenceTab::Mentions, "未链接提及".into()))
                    .child(tab(ReferenceTab::Graph, "局部图谱".into())),
            )
            .when_some(
                self.selected_block.clone().filter(|_| self.tab == ReferenceTab::Incoming),
                |el, block| {
                    el.child(
                        gpui_kit::component::h_flex()
                            .px_3()
                            .pt_2()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .id("backlinks-all")
                                    .cursor_pointer()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .when(!self.only_block, |el| el.bg(cx.theme().accent))
                                    .child("整篇笔记")
                                    .on_click(cx.listener(|this, _, _, cx| this.filter(false, cx))),
                            )
                            .child(
                                div()
                                    .id("backlinks-block")
                                    .debug_selector(|| "backlinks-block".into())
                                    .cursor_pointer()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .when(self.only_block, |el| el.bg(cx.theme().accent))
                                    .child(format!("此块的引用 · ^{block}"))
                                    .on_click(cx.listener(|this, _, _, cx| this.filter(true, cx))),
                            ),
                    )
                },
            )
            .when_some(status, |el, status| el.child(div().py_2().text_xs().text_color(muted).child(status)))
            .child(
                v_flex()
                    .id(results_id)
                    .debug_selector(move || results_id.into())
                    .w_full()
                    .min_w_0()
                    .pt_2()
                    .children(rows)
                    .children(more),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use aero_core::{Document, Edit, FileStamp, Workspace, WorkspacePath};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::{BacklinksView, extract_outgoing};
    use crate::editor::Editor;
    use crate::search::SearchService;

    #[gpui_kit::test]
    fn reference_tabs_show_one_list_and_keep_selection_during_updates(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};
        let f = fixture(cx);
        f.view.update(cx, |view, _| {
            view.total = Some(1);
            view.matched = 1;
            view.hits = vec![aero_index::Backlink {
                path: WorkspacePath::new("source.md").unwrap(),
                title: "来源文档".into(),
                range: 0..5,
                body: "正文".into(),
                source: "[[a]]".into(),
                label: "a".into(),
                source_hash: 0,
            }];
            view.outgoing_key = Some((stamp(1), 0));
            view.outgoing = extract_outgoing("[[target|目标文档]]");
        });
        let view = f.view.clone();
        let (_, cx) = cx.add_window_view(|_, _| ReferenceFixture(view));
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(cx);
        let incoming = cx.debug_bounds("references-tab-incoming").expect("incoming tab");
        let outgoing = cx.debug_bounds("references-tab-outgoing").expect("outgoing tab");
        assert_eq!(incoming.top(), outgoing.top());
        assert!(cx.debug_bounds("references-incoming-active").is_some());
        assert!(cx.debug_bounds("backlink-0").is_some());
        assert!(cx.debug_bounds("outgoing-link-0").is_none());
        assert!(cx.debug_bounds("backlink-rich-0").is_none());
        cx.simulate_click(outgoing.center(), Modifiers::default());
        draw(cx);
        assert!(cx.debug_bounds("references-outgoing-active").is_some());
        assert!(cx.debug_bounds("outgoing-link-0").is_some());
        assert!(cx.debug_bounds("backlink-0").is_none());
        f.view.update(cx, |view, cx| view.set_selected_block(Some("one".into()), cx));
        draw(cx);
        assert!(cx.debug_bounds("references-outgoing-active").is_some());
        assert!(cx.debug_bounds("backlinks-block").is_none());
        cx.simulate_click(incoming.center(), Modifiers::default());
        draw(cx);
        assert!(cx.debug_bounds("backlinks-block").is_some());
        assert!(cx.debug_bounds("outgoing-link-0").is_none());
    }

    struct ReferenceFixture(Entity<BacklinksView>);
    impl gpui_kit::Render for ReferenceFixture {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            self.0.clone()
        }
    }

    #[test]
    fn outgoing_note_target_labels_hide_internal_url_encoding() {
        let link = super::OutgoingLink {
            label: "别名".into(),
            url: aero_core::links::encode_note_url("相关资料", Some("使用:说明")),
        };
        assert_eq!(link.target_label(), "相关资料 › 使用:说明");
        let local = super::OutgoingLink {
            label: "跳转".into(),
            url: aero_core::links::encode_note_url("", Some("^one")),
        };
        assert_eq!(local.target_label(), "本文 › ^one");
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        _data: tempfile::TempDir,
        workspace: Arc<Workspace>,
        view: Entity<BacklinksView>,
    }

    fn fixture(cx: &mut TestAppContext) -> Fixture {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let service = cx.new(|cx| SearchService::new(workspace.clone(), data.path().into(), cx));
        // outgoing 不依赖可用索引，也不读取链接目标。
        cx.update(|cx| service.read(cx).close_blocking());
        let view = cx.new(|cx| BacklinksView::new(service, cx));
        view.update(cx, |view, cx| view.set_note(Some(WorkspacePath::new("a.md").unwrap()), cx));
        Fixture { _dir: dir, _data: data, workspace, view }
    }

    fn stamp(hash: u64) -> FileStamp {
        FileStamp { mtime: SystemTime::UNIX_EPOCH, size: 0, hash }
    }

    fn advance(cx: &mut TestAppContext, millis: u64) {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn outgoing_snapshot_debounces_changes_but_not_selection_notifications(cx: &mut TestAppContext) {
        let f = fixture(cx);
        let mut doc = Document::from_text("[[first]]");
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(1), doc.snapshot(), cx));
        advance(cx, 100);
        f.view.update(cx, |view, cx| {
            view.set_selected_block(Some("block".into()), cx);
            view.sync_outgoing(stamp(1), doc.snapshot(), cx);
        });
        advance(cx, 49);
        f.view.read_with(cx, |view, _| assert!(view.outgoing.links.is_empty()));
        advance(cx, 1);
        f.view.read_with(cx, |view, _| {
            assert_eq!(view.outgoing.links[0].label, "first");
            assert!(!view.outgoing_loading);
            assert!(view.outgoing_task.is_none());
        });
        doc.edit(Edit::replace(0..doc.len(), "[[second]]")).unwrap();
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(1), doc.snapshot(), cx));
        advance(cx, 100);
        doc.edit(Edit::replace(0..doc.len(), "[[latest]]")).unwrap();
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(1), doc.snapshot(), cx));
        advance(cx, 50);
        f.view.read_with(cx, |view, _| assert_eq!(view.outgoing.links[0].label, "first"));
        advance(cx, 100);
        f.view.read_with(cx, |view, _| assert_eq!(view.outgoing.links[0].label, "latest"));
    }

    #[gpui_kit::test]
    fn outgoing_same_note_and_backlink_refresh_preserve_cached_links(cx: &mut TestAppContext) {
        let f = fixture(cx);
        let doc = Document::from_text("[[cached]]");
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(1), doc.snapshot(), cx));
        advance(cx, 150);
        f.view.update(cx, |view, cx| {
            view.set_note(Some(WorkspacePath::new("a.md").unwrap()), cx);
            view.refresh(cx);
            view.sync_outgoing(stamp(1), doc.snapshot(), cx);
            assert_eq!(view.outgoing.links[0].label, "cached");
            assert!(view.outgoing_task.is_none());
            assert!(!view.outgoing_loading);
            view.set_note(None, cx);
            view.sync_outgoing(stamp(1), doc.snapshot(), cx);
            assert!(view.outgoing_key.is_none());
            assert!(view.outgoing_task.is_none());
            assert!(view.outgoing.links.is_empty());
        });
    }

    #[gpui_kit::test]
    fn outgoing_stamp_change_reloads_even_when_document_version_restarts(cx: &mut TestAppContext) {
        let f = fixture(cx);
        let first = Document::from_text("[[first]]").snapshot();
        let reload = Document::from_text("[[reloaded]]").snapshot();
        assert_eq!(first.version(), reload.version());
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(1), first, cx));
        advance(cx, 150);
        f.view.update(cx, |view, cx| view.sync_outgoing(stamp(2), reload, cx));
        advance(cx, 150);
        f.view.read_with(cx, |view, _| assert_eq!(view.outgoing.links[0].label, "reloaded"));
    }

    #[gpui_kit::test]
    fn outgoing_note_switch_clears_results_key_and_pending_work(cx: &mut TestAppContext) {
        let f = fixture(cx);
        f.view.update(cx, |view, cx| {
            view.sync_outgoing(stamp(1), Document::from_text("[[old]]").snapshot(), cx)
        });
        advance(cx, 150);
        f.view.update(cx, |view, cx| {
            view.sync_outgoing(stamp(2), Document::from_text("[[stale]]").snapshot(), cx);
            view.set_selected_block(Some("old-block".into()), cx);
            view.set_note(Some(WorkspacePath::new("b.md").unwrap()), cx);
            assert!(view.outgoing.links.is_empty());
            assert!(view.outgoing_key.is_none());
            assert!(view.outgoing_task.is_none());
            assert!(!view.outgoing_loading);
            assert!(view.selected_block.is_none());
        });
        advance(cx, 300);
        f.view.read_with(cx, |view, _| assert!(view.outgoing.links.is_empty()));
        f.view.update(cx, |view, cx| {
            view.set_note(Some(WorkspacePath::new("a.md").unwrap()), cx);
            view.sync_outgoing(stamp(1), Document::from_text("[[old]]").snapshot(), cx);
        });
        advance(cx, 150);
        f.view.read_with(cx, |view, _| assert_eq!(view.outgoing.links[0].label, "old"));
        f.view.update(cx, |view, cx| view.set_note(None, cx));
        advance(cx, 300);
        f.view.read_with(cx, |view, _| assert!(view.outgoing.links.is_empty()));
    }

    #[gpui_kit::test]
    fn outgoing_editor_connection_is_deferred_and_ignores_other_notes(cx: &mut TestAppContext) {
        let f = fixture(cx);
        let editor = cx.new(|cx| {
            Editor::new(
                f.workspace.clone(),
                WorkspacePath::new("a.md").unwrap(),
                Document::from_text("[[connected]]"),
                stamp(1),
                cx,
            )
        });
        // connect_backlinks 在 Editor 的可变借用中调用 set_editor。
        editor.update(cx, |editor, cx| editor.connect_backlinks(f.view.clone(), cx));
        advance(cx, 150);
        f.view.read_with(cx, |view, _| assert_eq!(view.outgoing.links[0].label, "connected"));
        editor.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        f.view.read_with(cx, |view, _| assert!(view.outgoing_task.is_none()));
        editor.update(cx, |editor, cx| editor.set_path(WorkspacePath::new("other.md").unwrap(), cx));
        cx.run_until_parked();
        f.view.read_with(cx, |view, _| assert!(view.outgoing_task.is_none()));
        f.view.update(cx, |view, cx| {
            view.set_note(Some(WorkspacePath::new("b.md").unwrap()), cx);
            view.set_editor(&editor, None, cx);
        });
        advance(cx, 300);
        f.view.read_with(cx, |view, _| {
            assert!(view.outgoing.links.is_empty());
            assert!(view.outgoing_key.is_none());
        });
    }

    fn pairs(src: &str) -> Vec<(String, String)> {
        extract_outgoing(src).links.into_iter().map(|link| (link.label, link.url)).collect()
    }

    #[test]
    fn outgoing_links_preserve_order_labels_and_distinct_fragments() {
        let source = "[[笔记#章节|**中文**别名]] [*网站* `代码`](https://example.com)\n\
            [[笔记#章节|重复]] [[#^block]] [[笔记#另一节]]";
        assert_eq!(
            pairs(source),
            vec![
                ("中文别名".into(), aero_core::links::encode_note_url("笔记", Some("章节"))),
                ("网站 代码".into(), "https://example.com".into()),
                ("#^block".into(), aero_core::links::encode_note_url("", Some("^block"))),
                ("笔记#另一节".into(), aero_core::links::encode_note_url("笔记", Some("另一节"))),
            ]
        );
    }

    #[test]
    fn outgoing_links_resolve_references_autolinks_and_escaped_labels() {
        let source = "[**参考**][ref] [简写][] [快捷] <https://auto.example>\n\
            https://bare.example <hi@example.com> [中\\]文](https://escaped.example)\n\n\
            [ref]: https://reference.example \"标题\"\n\
            [简写]: https://collapsed.example\n\
            [快捷]: https://shortcut.example\n\
            [unused]: https://unused.example\n";
        assert_eq!(
            pairs(source),
            vec![
                ("参考".into(), "https://reference.example".into()),
                ("简写".into(), "https://collapsed.example".into()),
                ("快捷".into(), "https://shortcut.example".into()),
                ("https://auto.example".into(), "https://auto.example".into()),
                ("https://bare.example".into(), "https://bare.example".into()),
                ("hi@example.com".into(), "mailto:hi@example.com".into()),
                ("中]文".into(), "https://escaped.example".into()),
            ]
        );
    }

    #[test]
    fn outgoing_links_exclude_code_escapes_and_unused_definitions() {
        let source = r#"`[[inline]] [code](https://inline.example)`

```md
[[fenced]] [code](https://fenced.example)
```

    [[indented]] [code](https://indented.example)

\[[escaped]] \[escaped](relative.md) \[](empty.md)

[unused]: https://unused.example

[[actual]]
"#;
        assert_eq!(pairs(source), vec![("actual".into(), "aero://note/actual".into())]);
    }

    #[test]
    fn outgoing_links_fall_back_to_url_for_empty_labels() {
        assert_eq!(
            pairs("[](empty.md) [ ](space.md) [[笔记|]] [][ref]\n\n[ref]: reference.md\n"),
            vec![
                ("empty.md".into(), "empty.md".into()),
                ("space.md".into(), "space.md".into()),
                (
                    aero_core::links::encode_note_url("笔记", None),
                    aero_core::links::encode_note_url("笔记", None)
                ),
                ("reference.md".into(), "reference.md".into()),
            ]
        );
    }

    #[test]
    fn outgoing_links_limit_counts_unique_urls_not_occurrences() {
        let source =
            (0..200).map(|i| format!("[first {i}](note-{i}.md) [again](note-{i}.md)\n")).collect::<String>();
        let page = extract_outgoing(&source);
        assert_eq!(page.links.len(), 200);
        assert!(!page.truncated);
        assert_eq!(page.links[199].label, "first 199");
        let page = extract_outgoing(&format!("{source}[more](overflow.md)"));
        assert_eq!(page.links.len(), 200);
        assert!(page.truncated);
    }

    fn wait_idle(cx: &mut TestAppContext, service: &Entity<SearchService>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            let phase = cx.update(|cx| service.read(cx).phase());
            if phase == crate::search::Phase::Idle {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "索引一直没就绪：{phase:?}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// 未链接提及：打开这一页才扫盘；点一行发出 `ReferenceOpened::Mention`。
    #[gpui_kit::test]
    fn mentions_tab_scans_on_open_and_clicking_a_row_emits_the_mention(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};
        use std::cell::RefCell;
        use std::rc::Rc;
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rust.md"), "---\ntitle: Rust 笔记\n---\n\n正文\n").unwrap();
        std::fs::write(dir.path().join("a.md"), "我喜欢 Rust 笔记。\n").unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let service = cx.new(|cx| SearchService::new(workspace.clone(), data.path().into(), cx));
        let view = cx.new(|cx| BacklinksView::new(service.clone(), cx));
        view.update(cx, |view, cx| view.set_note(Some(WorkspacePath::new("rust.md").unwrap()), cx));
        let (_, cx) = cx.add_window_view(|_, _| ReferenceFixture(view.clone()));
        let opened = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let opened = opened.clone();
            cx.subscribe(&view, move |_, event: &super::ReferenceOpened, _| {
                if let super::ReferenceOpened::Mention(hit) = event {
                    opened.borrow_mut().push((hit.path.to_string(), hit.name.clone()));
                }
            })
            .detach();
        });
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(cx);
        view.read_with(cx, |view, _| {
            assert!(view.mentions().is_empty(), "没打开这一页时不扫盘");
            assert!(!view.mentions_loading());
        });
        let tab = cx.debug_bounds("references-tab-mentions").expect("未链接提及标签页");
        cx.simulate_click(tab.center(), Modifiers::default());
        draw(cx);
        view.read_with(cx, |view, _| assert_eq!(view.mentions().len(), 1));
        assert!(cx.debug_bounds("mention-0").is_some());
        assert!(cx.debug_bounds("backlink-results").is_none());
        let row = cx.debug_bounds("mention-0").unwrap();
        cx.simulate_click(row.center(), Modifiers::default());
        draw(cx);
        assert_eq!(*opened.borrow(), vec![("a.md".to_owned(), "Rust 笔记".to_owned())]);
        cx.update(|_, cx| service.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn mentions_refresh_and_note_switch_discard_previous_results(cx: &mut TestAppContext) {
        use super::ReferenceTab;
        let f = fixture(cx);
        std::fs::write(f._dir.path().join("a.md"), "正文\n").unwrap();
        std::fs::write(f._dir.path().join("b.md"), "提到 a。\n").unwrap();
        f.view.update(cx, |view, cx| {
            view.tab = ReferenceTab::Mentions;
            view.load_mentions(cx);
        });
        cx.run_until_parked();
        f.view.read_with(cx, |view, _| assert_eq!(view.mentions().len(), 1));
        std::fs::write(f._dir.path().join("b.md"), "没有提及。\n").unwrap();
        f.view.update(cx, |view, cx| view.refresh(cx));
        cx.run_until_parked();
        f.view.read_with(cx, |view, _| assert!(view.mentions().is_empty()));
        f.view.update(cx, |view, cx| {
            view.refresh(cx);
            view.set_note(Some(WorkspacePath::new("b.md").unwrap()), cx);
        });
        cx.run_until_parked();
        f.view.read_with(cx, |view, _| {
            assert!(view.mentions.is_none(), "旧任务不能填回旧笔记结果");
            assert_eq!(view.tab, ReferenceTab::Incoming);
            assert!(!view.mentions_loading());
        });
    }

    #[gpui_kit::test]
    fn load_more_appends_the_next_page_until_every_backlink_is_listed(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("target.md"), "body\n").unwrap();
        std::fs::write(dir.path().join("source.md"), "[[target]] ".repeat(5)).unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let service = cx.new(|cx| SearchService::new(workspace.clone(), data.path().into(), cx));
        wait_idle(cx, &service);
        let view = cx.new(|cx| BacklinksView::new(service.clone(), cx));
        view.update(cx, |view, cx| {
            view.page_size = 2;
            view.set_note(Some(WorkspacePath::new("target.md").unwrap()), cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| ReferenceFixture(view.clone()));
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.hits().len(), 2, "第一页按页大小取");
            assert_eq!(view.matched, 5);
        });
        let more = cx.debug_bounds("backlinks-load-more").expect("还有未显示的反链时给出加载更多");
        cx.simulate_click(more.center(), Modifiers::default());
        draw(cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.hits().len(), 4);
            assert_eq!(view.matched, 5);
        });
        let more = cx.debug_bounds("backlinks-load-more").expect("第二页后仍可继续加载");
        cx.simulate_click(more.center(), Modifiers::default());
        draw(cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.hits().len(), 5);
            assert_eq!(view.matched, 5);
            let ranges: std::collections::BTreeSet<_> =
                view.hits().iter().map(|hit| (hit.range.start, hit.range.end)).collect();
            assert_eq!(ranges.len(), 5, "翻页不能重复同一条引用");
        });
        assert!(cx.debug_bounds("backlinks-load-more").is_none(), "全部列出后不再给加载更多");
        cx.update(|_, cx| service.read(cx).close_blocking());
    }
}
