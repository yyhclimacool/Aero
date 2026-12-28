//! 块级 Live Preview 编辑器（`ui_design.md` 第 5、6 节；方案第 9 节），M1a 子集。
//!
//! 结构：
//! - 文档真身是 `aero_core::Document`（Rope + 块树 + undo 栈）；
//! - 浏览态：每个编辑单位（[`units::Unit`]）用 `TextView::markdown` 渲染；
//! - 编辑态：只有聚焦单位换成一个 `TextareaState`，它的文本与文档中 `focused.range` 这一段一一对应。
//!   控件每次 `Change` 都被收缩成一次最小 `Edit` 写回 Document。解析优先更新局部段落，
//!   长文档的结构变化通过后台快照重解析，回写时校验文档版本和编辑器会话。
//!
//! 聚焦的"真相"是 `focused.range`（随编辑漂移的字节区间），而不是块 id：这样把段落删空、
//! 或粘贴出多个块时，控件仍然有归属，不会因为块消失而失焦。

mod backlinks_ui;
mod block_menu;
mod block_ops;
mod block_refs_ui;
mod clipboard_ui;
pub(crate) use clipboard_ui::{insert_tree_after, restore_pending_cuts};
pub(crate) use sync_picker::insert_tree;
mod color_menu;
mod colors_ui;
mod embeds_ui;
mod empty_slots;
mod find;
mod heading_jump;
mod highlight_ui;
mod images_ui;
mod inline_format_ui;
mod inline_links_ui;
mod io;
#[cfg(test)]
mod layout_tests;
mod link_preview;
mod live_sources;
mod math_ui;
mod merge_ui;
mod navigation;
mod ops;
mod pairs;
mod pairs_ui;
mod parsing;
mod pdf_reader;
mod presenter;
mod preview;
mod property_bar;
mod rich_ui;
mod selected_input;
mod slash;
pub(crate) mod source_cache;
mod sync_picker;
mod table;
mod tags;
mod tags_ui;
#[cfg(test)]
mod tests;
mod text_ops;
mod toolbar;
mod units;
mod viewport;
mod wiki;
mod wiki_ui;

use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aero_core::{
    Block, BlockId, BlockKind, Document, Edit, FileStamp, Workspace, WorkspaceError, WorkspacePath,
};
use gpui_kit::base::input::{Backspace, Delete, Escape, InputEvent, Textarea, TextareaState};
use gpui_kit::base::text::TextViewStyle;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use images_ui::ImageViewer;

pub use link_preview::set_preview_mode;

/// 「聚焦时显示源码」（9.1）。关掉时聚焦块隐藏标记；工作区从 `state.toml` 写入。
#[derive(Clone, Copy, Debug, Default)]
pub struct FocusSource(pub bool);

impl gpui_kit::Global for FocusSource {}

pub fn focus_shows_source(cx: &App) -> bool {
    cx.try_global::<FocusSource>().map(|mode| mode.0).unwrap_or(false)
}

pub fn set_focus_shows_source(on: bool, cx: &mut App) {
    cx.set_global(FocusSource(on));
}

use crate::actions::{
    BlockDown, BlockUp, BlurEditor, ConvertBlock, CopySelectedBlocks, CutSelectedBlocks,
    DeleteSelectedBlocks, DocRedo, DocUndo, EditLink, EditSelectedBlock, ExtendBlockDown, ExtendBlockUp,
    FormatInline, LinkAlias, ListOutdent, MenuConfirm, OpenCharacterPalette, SelectBlockDown, SelectBlockUp,
    SplitBlock,
};
use crate::colors::Paint;
use ops::{BlockType, Plan};
use slash::SlashAction;

enum ListLevelOutcome {
    NotList,
    Consumed,
}
use text_ops::*;
use units::{Unit, unit_at};

/// 自动保存的静默间隔（`ui_design.md` 10.1）。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// 相邻输入并入同一个 undo 组的时间窗口（方案 9.5）。
const COALESCE_WINDOW: Duration = Duration::from_millis(600);
/// 轮询磁盘文件 mtime/size 的兜底间隔（主要靠 workspace 监听推着 `check_external`；轮询只做一次 stat，够便宜）。
const EXTERNAL_POLL: Duration = Duration::from_secs(2);
/// "已重新载入"横幅自动消失的时间（`ui_design.md` 10.2）
const RELOADED_BANNER: Duration = Duration::from_secs(10);

pub const BODY_LINE_HEIGHT: f32 = 1.7;
/// 块 gutter（`⠿ +`，5.3）占的宽度，留在正文列左侧的内边距里
const GUTTER: f32 = 48.;
/// 列表标记列（24）+ 间距（4）：嵌套一层，正文右移这么多
const LIST_INDENT: f32 = 28.;

pub enum EditorEvent {
    /// 内容、光标或保存状态变化，状态栏据此刷新
    Changed,
    SaveFailed(String),
    /// 磁盘内容被别的程序改了，而这里没有未保存修改：已重载（方案 12）
    Reloaded,
    /// 编辑器在自己的路径之外还动了这些文件（冲突副本、删掉的副本、另存为）：文件树重扫、索引对齐
    PathsTouched(Vec<WorkspacePath>),
    /// 文件已在外部被删除：编辑器停止自动保存并显示横幅；工作区让文件树与索引跟上
    Deleted,
    /// 横幅上的"打开副本"
    OpenRequested(WorkspacePath),
    /// A rendered reference already resolved against its own source directory.
    OpenNoteFragment {
        path: WorkspacePath,
        fragment: Option<String>,
    },
    /// 预览里点了 wikilink：已解码的目标与可选片段（`target` 为空 = 同篇锚点 `[[#h]]`），工作区负责解析与打开
    LinkClicked {
        target: String,
        fragment: Option<String>,
    },
    /// `[[显示名]](相对路径)`：路径相对当前笔记目录，不创建缺失目标。
    WorkspaceLink {
        path: String,
        fragment: Option<String>,
    },
    /// 预览里点了正文标签（`#tag`）：工作区按这个标签搜索。
    TagClicked {
        tag: String,
    },
    /// 横幅上的"关闭"：工作区丢掉这个编辑器。
    CloseRequested,
    /// 已提交事务删除了本文件；若当前页被关闭，返回相关父文档。
    TransactionRemoved(Option<WorkspacePath>),
    HistoryRequested {
        token: String,
        redo: bool,
    },
    TransactionRequested(crate::workspace::files::Operation),
    /// 工作区提供本次菜单的笔记目录；返回时按 generation 丢弃旧请求。
    LinkCompletionRequested(u64),
    TagCompletionRequested(u64),
    /// 异步保存成功落盘；工作区据此增量更新索引
    Saved(crate::diagnostics::Operation),
}

impl EventEmitter<EditorEvent> for Editor {}

/// 文档顶部的非模态横幅（`ui_design.md` 10.2）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Banner {
    /// 蓝：磁盘版本已重新载入（无未保存修改时不做合并，直接换），10 s 自动消失
    Reloaded,
    Merged,
    /// 黄：外部修改与未保存修改冲突，磁盘版本已另存为副本；本地版本已照常落盘
    Conflict {
        copy: WorkspacePath,
    },
    /// A file operation found an external version while the editor held a local draft.
    ProtectedConflict,
    /// 红：文件已在外部被删除；自动保存停止，内容保留
    Deleted,
}

/// 横幅上的一个按钮：元素 id、文字、点击时做的事。
type BannerAction = (&'static str, &'static str, Box<dyn Fn(&mut Editor, &mut Window, &mut Context<Editor>)>);

/// 磁盘上这篇文件相对编辑器所知指纹的状态。
enum Disk {
    Unchanged,
    Changed(Vec<u8>),
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SaveState {
    Clean,
    Dirty,
    Saving,
    Saved(Instant),
    Failed(String),
}

/// `/` 菜单态（6 / 7.1）：`/query` 字面留在文档里，确认时删掉再转换当前块；Esc 只关菜单、保留字符。
struct SlashMenu {
    /// `/` 在文档中的偏移
    anchor: usize,
    /// 所在编辑区间的起点：删命令时最多把它前面的空格吃到这里
    block_start: usize,
    query: String,
    /// 过滤后的候选（固定条目或 7.7 的颜色）
    matches: Vec<slash::Match>,
    selected: usize,
}

/// 块选中态（`ui_design.md` 6）：连续几个编辑单位被整块选中，没有文本光标。
/// 以单位下标记：`anchor` 是起点，`head` 随 ↑↓ 移动（⇧↑↓ 只动 `head`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSelection {
    anchor: usize,
    head: usize,
}

impl BlockSelection {
    fn first(&self) -> usize {
        self.anchor.min(self.head)
    }

    fn last(&self) -> usize {
        self.anchor.max(self.head)
    }

    fn contains(&self, ix: usize) -> bool {
        (self.first()..=self.last()).contains(&ix)
    }
}

/// 定位某个块之后怎么滚：搜索命中放到视口上 1/3；键盘移动块选区只保证看得见。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevealMode {
    Center,
    Visible,
}

struct Focused {
    /// 控件文本对应的文档区间，随编辑漂移
    range: Range<usize>,
    /// 区间起点上的编辑单位（渲染时决定把控件画在哪个块的位置）；没有块时为 `None`
    id: Option<BlockId>,
    /// Enter 直接换行（代码块等）还是拆块
    enter_newline: bool,
    /// 公式源码在弹窗里改，文档流里仍是渲染结果。
    math_popup: bool,
    /// A newly split empty slot has no Markdown paragraph yet. Materialize
    /// its inherited explicit style with the first committed text input.
    empty_attrs: Option<aero_core::Attrs>,
    textarea: Entity<TextareaState>,
    pairs: pairs::State,
    highlight: highlight_ui::SourceHighlight,
    _pair_keys: Subscription,
    _subscription: Subscription,
    _cursor_subscription: Subscription,
}

pub(crate) struct ViewPosition {
    id: Option<BlockId>,
    part: Option<presenter::Part>,
    offset: usize,
    text: String,
}

pub struct Editor {
    workspace: Arc<Workspace>,
    path: WorkspacePath,
    doc: Document,
    base: aero_core::Rope,
    window: Option<AnyWindowHandle>,
    /// 外观偏好（13.2）：正文字体、字号与正文列宽。跟着全局走，变了就重排。
    appearance: crate::appearance::Appearance,
    _appearance_subscription: Subscription,
    /// 上次读 / 写磁盘时文件的指纹，用来发现外部修改（5.5）
    stamp: FileStamp,
    units: Vec<Unit>,
    unit_indices: std::collections::HashMap<BlockId, usize>,
    unit_structure: Vec<(BlockId, BlockKind, aero_core::Attrs, usize)>,
    gutter_reaches: std::collections::HashMap<BlockId, Pixels>,
    viewport: viewport::Viewport,
    parse_task: Option<Task<()>>,
    parse_window: Option<AnyWindowHandle>,
    preview: Entity<preview::PreviewState>,
    _preview_subscription: Subscription,
    _live_subscription: Subscription,
    link_preview: link_preview::LinkPreview,
    backlinks: Option<Entity<crate::backlinks::BacklinksView>>,
    backlinks_subscription: Option<Subscription>,
    references_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// 嵌入内容缓存（`![[笔记]]` / `#章节` / `^块`）
    embeds: embeds_ui::Embeds,
    /// 重内容渲染服务（9.9）；没连上时图片按源码显示
    images: Option<Entity<crate::render::RenderService>>,
    images_subscription: Option<Subscription>,
    imports: images_ui::Imports,
    rich: rich_ui::RichUi,
    /// 全屏看图：双击图片打开，`Space` / `Esc` / 点击关闭
    viewer: Option<ImageViewer>,
    /// 上一帧的 HiDPI 倍率：图片 / 公式按它算设备像素（渲染块时拿不到 `Window`）
    scale: f32,
    focused: Option<Focused>,
    empty_slots: Vec<empty_slots::EmptySlot>,
    /// 块选中态；与 `focused` 互斥
    selection: Option<BlockSelection>,
    selected_node: Option<BlockId>,
    text_drag_anchor: Option<BlockId>,
    text_drag_start: Option<usize>,
    text_drag_pointer: Option<Point<Pixels>>,
    text_drag_scroll_task: Option<Task<()>>,
    text_selection: Option<selected_input::TextSelection>,
    select_all_progress: Option<selected_input::SelectAllProgress>,
    sync_picker: Option<sync_picker::SyncPicker>,
    /// 点在图片上：`(块, 这一段里的第几张)`。只给这张图画选中框，不给整块上底色
    selected_image: Option<(BlockId, usize)>,
    picker_open: bool,
    slash: Option<SlashMenu>,
    /// 颜色菜单（7.7）；开着时焦点在它的过滤输入框上
    color_menu: Option<colors_ui::ColorMenu>,
    /// 块菜单（5.3）
    block_menu: Option<block_menu::BlockMenu>,
    hovered_block: Option<BlockId>,
    /// 拖拽块时的插入线
    block_drop: Option<block_menu::BlockDropHint>,
    dragging_block: bool,
    unit_bounds: Vec<(BlockId, Bounds<Pixels>)>,
    /// 这一篇暂时整篇显示源码（9.1「查看源码」）。不写入笔记。
    note_source: bool,
    /// 单独打开源码的块。
    source_blocks: HashSet<BlockId>,
    /// 文字类块的控件，浏览与编辑共用（见 `presenter`）
    presenters: std::collections::HashMap<presenter::Key, presenter::Presenter>,
    /// 在没编辑的文字里按下的链接，松开时还在它上面才打开
    pending_link: Option<(presenter::Key, String)>,
    /// 在没编辑的文字里按下的标签，松开时还在它上面才搜索
    pending_tag: Option<(presenter::Key, String)>,
    hovered_link: Option<(presenter::Key, SharedString, Bounds<Pixels>)>,
    /// 可折叠 callout 的展开状态（块 id → 是否展开），只在界面上，不写进笔记
    callout_folds: std::collections::HashMap<BlockId, bool>,
    /// 上一帧每张表表头各格的矩形（拖列宽、冻结列宽用）
    table_layout: Rc<std::cell::RefCell<std::collections::HashMap<BlockId, Vec<Bounds<Pixels>>>>>,
    table_resize: Option<table::ResizeState>,
    /// 拖图片四角时的实时宽度；松手才写回 `|宽度`
    image_resize: Option<images_ui::ImageResize>,
    /// 正在编辑的那张表的列宽比例：打字时列宽不跟着内容伸缩
    table_frozen: Option<(BlockId, Vec<f32>)>,
    /// 选区浮动工具条（5.9）与它的延迟出现计时
    toolbar: Option<toolbar::Toolbar>,
    toolbar_task: Option<Task<()>>,
    /// 块选中态里"选区头"那一块的矩形，每帧更新；颜色菜单靠它定位
    head_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    wiki: Option<wiki::Menu>,
    wiki_generation: u64,
    tag_menu: Option<tags::Menu>,
    tag_generation: u64,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    navigation: navigation::Navigation,
    /// 下一帧把这个块滚到合适位置（搜索命中定位、块选区移动）
    reveal: Option<BlockId>,
    /// 最近一次定位到的块；浏览历史记位置用，不会随滚动动画结束而清空
    position: Option<BlockId>,
    reveal_mode: RevealMode,
    reveal_generation: u64,
    /// 短暂高亮的块（定位后 1.5 s）
    highlight: Option<BlockId>,
    /// 文档内查找条（5.8）；没开时为 `None`
    find: Option<find::Find>,
    /// 标题跳转浮层（`⌘⇧O`）；没开时为 `None`
    heading_jump: Option<heading_jump::HeadingJump>,
    /// 属性条里正在改的那条属性（5.1）；没在改时为 `None`
    property_edit: Option<property_bar::PropertyEdit>,
    highlight_task: Option<Task<()>>,
    banner: Option<Banner>,
    banner_task: Option<Task<()>>,
    dirty: bool,
    save_state: SaveState,
    save_task: Option<Task<()>>,
    io: io::IoState,
    last_edit_at: Option<Instant>,
    /// 正在把点击重放给刚出现的控件（见 `focus_block_at`），此时再收到的点击不要再重放
    replaying_click: bool,
    _poll_task: Task<()>,
}

impl Editor {
    /// 从磁盘读取笔记。读失败时由调用方展示错误，不构造编辑器。
    pub fn load(
        workspace: Arc<Workspace>,
        path: WorkspacePath,
    ) -> Result<(Document, FileStamp), WorkspaceError> {
        let operation = crate::diagnostics::Operation::new("note_read_parse", Default::default());
        let result = operation.scope(|| {
            let (bytes, stamp) = workspace.read_bytes(&path)?;
            operation.stage(
                "read_done",
                crate::diagnostics::Facts { bytes: bytes.len() as u64, ..Default::default() },
            );
            let doc = source_cache::parse(&workspace, &path, bytes, stamp)
                .map_err(|_| WorkspaceError::Utf8 { path: workspace.fs_path(&path) })?;
            operation.stage("parse_done", Default::default());
            Ok((doc.as_ref().clone(), stamp))
        });
        operation.finish(if result.is_ok() {
            crate::diagnostics::Outcome::Ok
        } else {
            crate::diagnostics::Outcome::Failed
        });
        result
    }

    pub fn new(
        workspace: Arc<Workspace>,
        path: WorkspacePath,
        mut doc: Document,
        stamp: FileStamp,
        cx: &mut Context<Self>,
    ) -> Self {
        let base = doc.text().clone();
        crate::workspace::history::attach(workspace.id(), &path, &mut doc, cx);
        doc.track_edits();
        let units = units::units(&doc);
        let unit_structure = viewport::structure(&doc);
        let gutter_reaches = viewport::gutter_reaches(&doc);
        let preview = cx.new(|_| preview::PreviewState::default());
        let preview_subscription = cx.observe(&preview, |_, _, cx| cx.notify());
        live_sources::publish(&workspace, &path, &doc, cx.weak_entity(), cx);
        let live_subscription = cx.observe_global::<live_sources::LiveSources>(|this, cx| {
            this.embeds.revision = None;
            this.refresh_embeds(cx);
            cx.notify();
        });
        let appearance_subscription = cx.observe_global::<crate::appearance::Appearance>(|this, cx| {
            this.appearance = crate::appearance::appearance(cx);
            this.presenters.clear();
            this.viewport.invalidate();
            cx.notify();
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EXTERNAL_POLL).await;
                if this.update(cx, |this, cx| this.check_external(cx)).is_err() {
                    break;
                }
            }
        });
        Editor {
            workspace,
            path,
            doc,
            base,
            window: None,
            appearance: crate::appearance::appearance(cx),
            _appearance_subscription: appearance_subscription,
            stamp,
            unit_indices: units.iter().enumerate().map(|(ix, unit)| (unit.id, ix)).collect(),
            unit_structure,
            gutter_reaches,
            viewport: viewport::Viewport::default(),
            parse_task: None,
            parse_window: None,
            units,
            preview,
            _preview_subscription: preview_subscription,
            _live_subscription: live_subscription,
            link_preview: link_preview::LinkPreview::default(),
            backlinks: None,
            backlinks_subscription: None,
            references_bounds: Rc::default(),
            embeds: embeds_ui::Embeds::default(),
            images: None,
            images_subscription: None,
            imports: Default::default(),
            rich: Default::default(),
            viewer: None,
            scale: 1.,
            focused: None,
            empty_slots: Vec::new(),
            selection: None,
            selected_node: None,
            text_drag_anchor: None,
            text_drag_start: None,
            text_drag_pointer: None,
            text_drag_scroll_task: None,
            text_selection: None,
            select_all_progress: None,
            sync_picker: None,
            selected_image: None,
            picker_open: false,
            slash: None,
            color_menu: None,
            block_menu: None,
            hovered_block: None,
            block_drop: None,
            dragging_block: false,
            unit_bounds: Vec::new(),
            note_source: false,
            source_blocks: HashSet::new(),
            presenters: Default::default(),
            pending_link: None,
            pending_tag: None,
            hovered_link: None,
            callout_folds: Default::default(),
            table_layout: Rc::default(),
            table_resize: None,
            image_resize: None,
            table_frozen: None,
            toolbar: None,
            toolbar_task: None,
            head_bounds: Rc::default(),
            wiki: None,
            wiki_generation: 0,
            tag_menu: None,
            tag_generation: 0,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            navigation: navigation::Navigation::default(),
            reveal: None,
            position: None,
            reveal_mode: RevealMode::Center,
            reveal_generation: 0,
            highlight: None,
            highlight_task: None,
            find: None,
            heading_jump: None,
            property_edit: None,
            banner: None,
            banner_task: None,
            dirty: false,
            save_state: SaveState::Clean,
            save_task: None,
            io: io::IoState::default(),
            last_edit_at: None,
            replaying_click: false,
            _poll_task: poll,
        }
    }

    pub fn path(&self) -> &WorkspacePath {
        &self.path
    }

    pub(crate) fn history_transaction(&self, redo: bool) -> Option<&str> {
        self.doc.history_transaction(redo)
    }

    pub(crate) fn finish_transaction(
        &mut self,
        token: &str,
        change: &aero_core::transaction::FileChange,
        direction: Option<bool>,
        stamp: Option<FileStamp>,
        cx: &mut Context<Self>,
    ) {
        if !self.io.pending_cuts.is_empty()
            && self.io.pending_cuts.last().is_none_or(|pending| pending != token)
            && let Ok(restored) = restore_pending_cuts(&self.doc, &self.io.pending_cuts)
        {
            self.doc = restored;
            self.invalidate_pending_cuts(cx);
        }
        self.focused = None;
        self.selection = None;
        self.selected_node = None;
        match direction {
            Some(true) => {
                self.doc.redo();
            }
            Some(false) => {
                self.doc.undo();
            }
            None => {
                let after = change
                    .after
                    .as_deref()
                    .and_then(|b| Document::from_bytes(b).ok())
                    .unwrap_or_default()
                    .to_string();
                let edits = vec![Edit::replace(0..self.doc.len(), after)];
                if self.doc.history_transaction(false) == Some(token) {
                    let _ = self.doc.amend_transaction(edits, token);
                } else {
                    if let Ok(restored) = self.doc.without_transaction(token) {
                        self.doc = restored;
                    }
                    let _ = self.doc.edit_transaction(
                        vec![Edit::replace(
                            0..self.doc.len(),
                            change
                                .after
                                .as_deref()
                                .and_then(|b| Document::from_bytes(b).ok())
                                .unwrap_or_default()
                                .to_string(),
                        )],
                        token,
                    );
                }
            }
        }
        self.after_doc_change(cx);
        self.save_task = None;
        self.dirty = false;
        self.io.strict_save = false;
        self.save_state = SaveState::Clean;
        if let Some(stamp) = stamp {
            self.stamp = stamp;
            self.base = self.doc.text().clone();
            self.set_banner(None, cx);
        } else {
            self.mark_deleted(cx);
        }
        self.resume_io(cx);
        cx.notify();
    }

    pub fn set_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = open;
        if open {
            self.cancel_link_preview(cx);
            self.slash = None;
            self.color_menu = None;
            self.hide_toolbar(cx);
            self.wiki = None;
            self.tag_menu = None;
        } else {
            // 同帧恢复再转移焦点可能不触发 Blur，下一帧按命令执行后的实际焦点收尾。
            // 命令自己打开了弹层（颜色菜单）时焦点在弹层上，不算失焦。
            cx.on_next_frame(window, |this, window, cx| {
                if !this.picker_open
                    && this.color_menu.is_none()
                    && this
                        .focused
                        .as_ref()
                        .is_some_and(|focused| !focused.textarea.focus_handle(cx).is_focused(window))
                {
                    this.exit_edit(cx);
                }
            });
        }
    }

    pub fn command_available(&self, action: &dyn Action) -> bool {
        if action.as_any().is::<DocUndo>() {
            self.doc.can_undo()
        } else if action.as_any().is::<DocRedo>() {
            self.doc.can_redo()
        } else if action.as_any().is::<FormatInline>() {
            self.focused.is_some() || self.text_selection.is_some()
        } else if action.as_any().is::<EditLink>() || action.as_any().is::<OpenCharacterPalette>() {
            self.focused.is_some()
        } else if let Some(action) = action.as_any().downcast_ref::<ConvertBlock>() {
            let Some(focused) = &self.focused else { return false };
            let Some(target) = BlockType::from_shortcut(action.0) else { return false };
            unit_at(&self.units, focused.range.start)
                .is_none_or(|ix| ops::conversion_available(&self.doc, &self.units[ix], target))
        } else {
            false
        }
    }

    /// 文件已被工作区重命名 / 移动：换掉路径，内容与脏状态不变。
    pub fn set_path(&mut self, path: WorkspacePath, cx: &mut Context<Self>) {
        self.wiki = None;
        self.tag_menu = None;
        self.rich.cancel_export();
        self.io.epoch += 1;
        self.io.checking = None;
        let old_path = std::mem::replace(&mut self.path, path);
        self.repath_link_preview(&old_path, cx);
        self.publish_live(cx);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// 标签页和窗口用的名字：front matter 的 `title`，没有则是文件名。正文里不画这一行。
    pub fn title(&self) -> String {
        self.front_matter_title().map(|(_, t)| t).unwrap_or_else(|| self.path.stem().to_owned())
    }

    pub(crate) fn has_front_matter_title(&self) -> bool {
        self.front_matter_title().is_some()
    }

    /// front matter 里 `title:` 值在文档中的区间与文本。
    fn front_matter_title(&self) -> Option<(Range<usize>, String)> {
        self.doc.front_matter_title()
    }

    pub fn save_state(&self) -> &SaveState {
        &self.save_state
    }

    pub fn word_count(&self) -> usize {
        self.doc.word_count()
    }

    /// 浏览态聚焦（键盘可用，但没有光标）。
    pub fn focus_browse(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// 给索引用的快照：路径、源文本、磁盘指纹。
    pub(crate) fn mirror_block(
        &self,
        editor: Entity<Editor>,
        pane: u64,
        block: BlockId,
        source: String,
        cx: &mut App,
    ) -> AnyElement {
        if self.doc.blocks().find(block).is_some_and(|block| block.kind == BlockKind::MathBlock) {
            return self.render_math_block(&source, cx);
        }
        let mut states = std::collections::HashMap::new();
        if let Some(service) = &self.images {
            for formula in aero_core::highlight::inline_formulas(&source) {
                let state = service.update(cx, |service, cx| {
                    service.math(
                        &formula.latex,
                        false,
                        self.appearance.body_font_size,
                        self.scale,
                        cx.theme().foreground,
                        cx,
                    )
                });
                states.insert(formula.latex, state);
            }
        }
        preview::markdown(
            SharedString::from(format!("mirror-rich:{pane}:{}", block.0)),
            source.into(),
            self.text_view_style(cx),
            preview::PreviewContext {
                state: self.preview.clone(),
                editor,
                block,
                reveal: self.reveal_generation,
                origin: Some(self.path.clone()),
            },
        )
        .plugin(math_ui::MirrorFormula {
            states,
            scale: self.scale,
            line_height: self.appearance.body_font_size * BODY_LINE_HEIGHT,
        })
        .into_any_element()
    }

    pub(crate) fn mirror_fragments(&self) -> Vec<(BlockId, String)> {
        self.doc
            .blocks()
            .roots
            .iter()
            .filter(|block| !matches!(block.kind, BlockKind::Marker | BlockKind::FrontMatter))
            .map(|block| (block.id, self.doc.slice(self.doc.content_range(block)).to_string()))
            .collect()
    }

    pub(crate) fn swap_viewport(
        &mut self,
        scroll: &mut ScrollHandle,
        cursor: &mut Option<ViewPosition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.focused.as_ref().map(|f| ViewPosition {
            id: f.id,
            part: self.presenter_for(f.id, &f.range).map(|key| key.part),
            offset: f.textarea.read(cx).cursor(),
            text: self.doc.slice(f.range.clone()).to_string(),
        });
        let target = cursor.take();
        *cursor = current;
        self.exit_edit(cx);
        std::mem::swap(&mut self.scroll, scroll);
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, window, cx| {
                this.ensure_current_parse();
                let at = target
                    .and_then(|saved| {
                        let unit = this.units.iter().find(|unit| Some(unit.id) == saved.id)?;
                        let range = unit
                            .selection_parts(&this.doc)
                            .into_iter()
                            .find(|(key, _)| Some(key.part) == saved.part)
                            .map(|(_, range)| range)
                            .unwrap_or_else(|| unit.range.clone());
                        let text = this.doc.slice(range.clone()).to_string();
                        let mut offset = saved.offset;
                        if let Some(edit) = text_ops::minimal_edit(0, &saved.text, &text) {
                            offset = if offset >= edit.range.end {
                                offset.saturating_add_signed(edit.delta())
                            } else if offset > edit.range.start {
                                edit.range.start + edit.text.len()
                            } else {
                                offset
                            };
                        }
                        Some(range.start + clamp_to_char_boundary(&text, offset))
                    })
                    .unwrap_or(this.doc.len());
                this.focus_at(at, None, window, cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn index_snapshot(&self) -> (WorkspacePath, String, FileStamp) {
        let projected =
            self.pending_cut_snapshot().and_then(|(doc, tokens)| restore_pending_cuts(&doc, &tokens).ok());
        let doc = projected.as_ref().unwrap_or(&self.doc);
        (self.path.clone(), doc.to_string(), self.stamp)
    }

    /// 浏览历史用：当前所在块在 `aero_core::index::indexable_leaves` 里的序号（与搜索命中的 `ord` 同一套编号）。
    /// 正在编辑的块优先，其次是上次定位到的块；没有可用的位置时为 `None`。
    pub fn position_ordinal(&self) -> Option<u32> {
        let leaves = aero_core::index::indexable_leaves(&self.doc);
        let id = self.focused.as_ref().and_then(|f| f.id).or(self.position)?;
        let unit = self.units.iter().find(|unit| unit.id == id)?;
        let at = unit.range.start;
        let ix = leaves.iter().position(|block| self.doc.content_range(block).end > at)?;
        Some(ix as u32)
    }

    /// 搜索命中定位：第 `ord` 个可索引块（`aero_core::index::indexable_leaves` 的下标）滚到可见位置并短暂高亮。
    /// 索引可能落后于文档，`ord` 越界时定位到最后一个块。
    pub fn reveal_indexed_block(&mut self, ord: u32, cx: &mut Context<Self>) {
        let leaves = aero_core::index::indexable_leaves(&self.doc);
        let Some(block) = leaves.get(ord as usize).or(leaves.last()) else { return };
        let range = self.doc.content_range(block);
        let id = self
            .units
            .iter()
            .find(|unit| unit.range.start <= range.start && range.end <= unit.range.end)
            .map_or(block.id, |unit| unit.id);
        self.reveal_block(id, cx);
    }

    /// 反链来源定位：版本已经变化时拒绝使用旧位置。
    pub fn reveal_backlink(&mut self, hit: &aero_index::Backlink, cx: &mut Context<Self>) -> bool {
        self.reveal_reference(&hit.path, &hit.range, hit.source_hash, cx)
    }

    pub fn reveal_mention(&mut self, hit: &crate::mentions::Mention, cx: &mut Context<Self>) -> bool {
        self.reveal_reference(&hit.path, &hit.range, hit.source_hash, cx)
    }

    fn reveal_reference(
        &mut self,
        path: &WorkspacePath,
        range: &std::ops::Range<usize>,
        source_hash: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if &self.path != path
            || self.stamp.hash != source_hash
            || matches!(self.save_state, SaveState::Dirty | SaveState::Saving | SaveState::Failed(_))
        {
            return false;
        }
        let Some(unit) =
            self.units.iter().find(|unit| unit.range.start <= range.start && range.end <= unit.range.end)
        else {
            return false;
        };
        self.reveal_block(unit.id, cx);
        true
    }

    /// wikilink 标题片段跳转：按标题文本定位（与右侧大纲同源），找不到返回 false、什么都不动。
    /// 比对去掉行内标记（`**`、`` ` ``、`[[ ]]` 等）、忽略大小写与首尾空白；先找完全相等的，再退到去标记后相等的。
    pub fn reveal_heading(&mut self, heading: &str, cx: &mut Context<Self>) -> bool {
        let headings = self.headings();
        let wanted = heading.trim();
        let wanted_key = heading_key(wanted);
        let exact = headings.iter().find(|(_, text, _)| text == wanted);
        let Some((_, _, id)) =
            exact.or_else(|| headings.iter().find(|(_, text, _)| heading_key(text) == wanted_key))
        else {
            return false;
        };
        self.reveal_block_id(*id, cx);
        true
    }

    /// 按块 id 定位。引用 / callout 的标题没有独立的编辑单位，定位其容器并展开折叠预览。
    fn reveal_block_id(&mut self, id: BlockId, cx: &mut Context<Self>) {
        let range =
            self.doc.blocks().iter().find(|(_, b)| b.id == id).map(|(_, b)| self.doc.content_range(b));
        let id = range
            .and_then(|range| {
                self.units.iter().find(|u| u.range.start <= range.start && range.end <= u.range.end)
            })
            .map_or(id, |u| u.id);
        self.reveal_block(id, cx);
    }

    /// 标题与显式块 ID 使用不同命名空间；重复 ID 拒绝猜测。
    pub fn reveal_fragment(&mut self, fragment: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(id) = fragment.strip_prefix('^') {
            let id = aero_core::block_refs::resolve(&self.doc, id)?;
            let b = self.doc.blocks().iter().find(|(_, b)| b.id == id).unwrap().1;
            let range = self.doc.content_range(b);
            let unit = self
                .units
                .iter()
                .find(|u| u.range.start <= range.start && range.end <= u.range.end)
                .or_else(|| {
                    self.units.iter().find(|u| range.start <= u.range.start && u.range.end <= range.end)
                })
                .ok_or("此块没有可显示的内容")?;
            self.reveal_block(unit.id, cx);
            Ok(())
        } else if self.reveal_heading(fragment, cx) {
            Ok(())
        } else {
            Err(format!("没有标题「{fragment}」"))
        }
    }

    /// 滚到块可见位置（视口上 1/3）并短暂高亮。
    fn reveal_block(&mut self, id: BlockId, cx: &mut Context<Self>) {
        // 定位到折叠着的 callout：展开它，高亮褪去后也保持展开
        if self.doc.blocks().find(id).is_some_and(|b| matches!(b.kind, BlockKind::Callout { .. })) {
            self.callout_folds.insert(id, true);
            let parent = self.doc.range_of(self.doc.blocks().find(id).expect("revealed callout"));
            for (_, block) in
                self.doc.blocks().iter().filter(|(_, block)| matches!(block.kind, BlockKind::Callout { .. }))
            {
                let range = self.doc.range_of(block);
                if parent.start <= range.start && range.end <= parent.end {
                    self.callout_folds.insert(block.id, true);
                }
            }
        }
        self.reveal_generation += 1;
        self.reveal = Some(id);
        self.position = Some(id);
        self.reveal_mode = RevealMode::Center;
        self.highlight = Some(id);
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                if this.highlight == Some(id) {
                    this.highlight = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub fn highlighted_block(&self) -> Option<BlockId> {
        self.highlight
    }

    /// 松手落位后高亮 300 ms（`ui_design.md` 6 拖拽态）。
    pub(super) fn pulse_block(&mut self, id: BlockId, cx: &mut Context<Self>) {
        self.highlight = Some(id);
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |this, cx| {
                if this.highlight == Some(id) {
                    this.highlight = None;
                    cx.notify();
                }
            });
        }));
    }

    /// 定位块的滚动：在块的子元素布局完成后算出它相对滚动容器的位置——`Center` 放到视口上 1/3 处，
    /// `Visible` 只在块超出视口时把它挪进来。改 offset 在本帧已经来不及生效，所以顺手 `notify` 再画一帧。
    fn reveal_listener(
        &self,
        id: BlockId,
        cx: &Context<Self>,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let scroll = self.scroll.clone();
        let mode = self.reveal_mode;
        let this = cx.weak_entity();
        move |bounds, _window, cx| {
            let Some(target) = bounds.first() else { return };
            let container = scroll.bounds();
            if container.size.height <= px(0.) {
                return;
            }
            let delta = match mode {
                RevealMode::Center => target.origin.y - (container.origin.y + container.size.height / 3.),
                RevealMode::Visible => {
                    let margin = px(16.);
                    if target.origin.y < container.origin.y + margin {
                        target.origin.y - (container.origin.y + margin)
                    } else if target.bottom_right().y > container.bottom_right().y - margin {
                        (target.bottom_right().y - (container.bottom_right().y - margin))
                            .min(target.origin.y - (container.origin.y + margin))
                    } else {
                        px(0.)
                    }
                }
            };
            let offset = scroll.offset();
            scroll.set_offset(point(offset.x, (offset.y - delta).min(px(0.))));
            let _ = this.update(cx, |this, cx| {
                if this.reveal == Some(id) {
                    this.reveal = None;
                    cx.notify();
                }
            });
        }
    }

    /// 标题树（刻度固定成大纲时用）：`(level, 文本, 块 id)`。
    pub fn headings(&self) -> Vec<(u8, String, BlockId)> {
        aero_core::headings::list(&self.doc).into_iter().map(|h| (h.level, h.text, h.id)).collect()
    }

    /// 新建笔记后直接进入编辑态（光标在文末的空段落）。
    pub fn start_writing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.append_paragraph(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn test_focus_unit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        assert!(!self.io.suspended, "transaction must release input");
        self.focus_unit(index, self.units[index].range.len(), window, cx);
    }

    #[cfg(test)]
    pub(crate) fn test_unit_input(&self, index: usize) -> Option<Entity<TextareaState>> {
        self.presenters
            .get(&presenter::Key { id: self.units[index].id, part: presenter::Part::Unit })
            .map(|presenter| presenter.textarea.clone())
    }

    /// 大纲点击：把该块置为编辑态（光标在块尾），并滚到可见位置。
    pub fn focus_block(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.units.iter().position(|u| u.id == id) {
            let len = self.units[ix].range.len();
            self.focus_unit(ix, len, window, cx);
        }
    }

    /// 公式源码放到弹窗里。文档里的块继续画渲染结果，高度不因为源码而变。
    fn open_math_popup(
        &mut self,
        range: Range<usize>,
        id: Option<BlockId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = range.len();
        self.focus_range(range, id, true, cursor, window, cx);
        if let Some(focused) = &mut self.focused {
            focused.math_popup = true;
        }
        self.refresh_markup(cx);
        cx.notify();
    }

    /// 公式弹窗。不进文档流，所以预览块的位置和高度保持原样。
    fn render_math_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let focused = self.focused.as_ref()?;
        if !focused.math_popup {
            return None;
        }
        let theme = cx.theme();
        let origin = focused.id.and_then(|id| {
            self.unit_bounds
                .iter()
                .find(|(block, _)| *block == id)
                .map(|(_, bounds)| bounds.origin + point(px(0.), bounds.size.height + px(8.)))
        });
        let origin = origin.unwrap_or_else(|| point(px(80.), px(120.)));
        let textarea = focused.textarea.clone();
        Some(
            deferred(
                anchored().position(origin).snap_to_window_with_margin(px(8.)).child(
                    v_flex()
                        .id("math-editor")
                        .debug_selector(|| "math-editor".into())
                        .occlude()
                        .w(px(440.))
                        .max_h(px(320.))
                        .p_3()
                        .gap_2()
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(10.))
                        .shadow_lg()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(focused) = &this.focused {
                                    focused.textarea.update(cx, |textarea, cx| textarea.focus(window, cx));
                                }
                            }),
                        )
                        .child(div().text_size(px(12.)).text_color(theme.muted_foreground).child("公式"))
                        .child(
                            div()
                                .w_full()
                                .font_family(theme.mono_font_family.clone())
                                .text_size(theme.mono_font_size)
                                .line_height(relative(1.6))
                                .bg(theme.muted)
                                .text_color(theme.foreground)
                                .rounded(px(6.))
                                .p_2()
                                .child(Textarea::new(&textarea)),
                        ),
                ),
            )
            .into_any_element(),
        )
    }

    /// 点击浏览态的块：进入编辑态，然后把这次点击重放给刚出现的控件，由它按像素位置放光标。
    /// 渲染文本与源码只差行内标记（`**`、`[[`），所以落点是"近似到字符"；不重放的话光标总在块尾。
    /// 控件要先画一帧才有布局，而 `on_next_frame` 的回调在绘制之前跑，所以隔两帧再派发。
    fn focus_block_at(
        &mut self,
        id: BlockId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_block(id, window, cx);
        if self.focused.as_ref().is_some_and(|focused| focused.math_popup)
            || self.replaying_click
            || !self.is_focused_block(id)
        {
            return;
        }
        let this = cx.weak_entity();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                let Some(editor) = this.upgrade() else { return };
                if !editor.read(cx).is_focused_block(id) {
                    return;
                }
                editor.update(cx, |e, _| e.replaying_click = true);
                let modifiers = Modifiers::default();
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                    }),
                    cx,
                );
                editor.update(cx, |e, _| e.replaying_click = false);
            });
        });
    }

    // ---- 聚焦 ----

    fn focus_unit(&mut self, ix: usize, cursor: usize, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.units[ix].id;
        // 独占一段的图片：只选中这张图，不给整块上底色，也不打开源码。
        if self.keeps_rendered_image(id, cx) {
            self.select_image(id, 0, window, cx);
            return;
        }
        self.selected_image = None;
        let unit = &self.units[ix];
        if matches!(unit.kind, BlockKind::MathBlock) {
            let (range, id) = (unit.range.clone(), unit.id);
            self.open_math_popup(range, Some(id), window, cx);
            return;
        }
        let (range, id, nl) = (unit.range.clone(), Some(unit.id), unit.enter_inserts_newline());
        let (unit_id, kind) = (unit.id, unit.kind.clone());
        let text = self.doc.slice(range.clone()).to_string();
        // 表格和 callout 按格子 / 标题与正文分别编辑，键盘进来时落到光标所在的那一格
        if self.hides_markers(cx) && !self.block_shows_source(unit_id) {
            match kind {
                BlockKind::CodeFence { info } => {
                    if let Some(inner) = self.editable_fence_body(unit_id, &info, &text) {
                        let local = cursor.clamp(inner.start, inner.end) - inner.start;
                        let abs = range.start + inner.start..range.start + inner.end;
                        self.focus_range(abs, id, true, local, window, cx);
                        return;
                    }
                }
                BlockKind::Table if self.focus_table_at(unit_id, cursor, window, cx) => {
                    return;
                }
                BlockKind::Callout { .. } => {
                    if let Some((key, body)) =
                        self.units[ix].selection_parts(&self.doc).into_iter().find(|(key, body)| {
                            matches!(
                                key.part,
                                presenter::Part::Nested(..)
                                    | presenter::Part::NestedCell(..)
                                    | presenter::Part::NestedTitle(..)
                            ) && body.start <= range.start + cursor
                                && range.start + cursor <= body.end
                        })
                    {
                        let local = range.start + cursor - body.start;
                        self.focus_range(
                            body,
                            Some(key.id),
                            !matches!(
                                key.part,
                                presenter::Part::NestedCell(..) | presenter::Part::NestedTitle(..)
                            ),
                            local,
                            window,
                            cx,
                        );
                        return;
                    }
                    if let Some(parts) = callout_edit_parts(&text) {
                        let (part, local, nl) = if cursor <= parts.title.end || parts.body.is_empty() {
                            (parts.title.clone(), cursor.clamp(parts.title.start, parts.title.end), false)
                        } else {
                            (parts.body.clone(), cursor.clamp(parts.body.start, parts.body.end), true)
                        };
                        let abs = range.start + part.start..range.start + part.end;
                        self.focus_range(abs, id, nl, local - part.start, window, cx);
                        return;
                    }
                }
                _ => {}
            }
        }
        if self.images.is_some()
            && self.hides_markers(cx)
            && !self.block_shows_source(unit_id)
            && let Some(local) = math_ui::inline_formula_containing(&text, cursor)
        {
            self.open_math_popup(range.start + local.start..range.start + local.end, id, window, cx);
            return;
        }
        self.focus_range(range, id, nl, cursor, window, cx);
    }

    /// 聚焦文档偏移 `offset` 处的单位；那里没有块（空段落）时聚焦一个空区间。
    fn focus_at(
        &mut self,
        offset: usize,
        cursor: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offset = offset.min(self.doc.len());
        // 正好落在某个单位上；否则若 offset 与下一个单位之间只有同一行的空白（段首空格被 Markdown 忽略），
        // 也算落在那个单位上
        let hit = unit_at(&self.units, offset)
            .or_else(|| {
                // History operations can end at a hidden attribute / ID
                // suffix. That position still belongs to the original body.
                self.units.iter().rposition(|u| {
                    u.range.end < offset
                        && self
                            .doc
                            .blocks()
                            .find(u.id)
                            .is_some_and(|block| !block.attrs.is_empty() || block.persisted_id.is_some())
                        && aero_core::properties::owned_range(&self.doc, u.id)
                            .is_some_and(|owned| offset <= owned.end)
                })
            })
            .or_else(|| {
                let ix = self.units.iter().position(|u| u.range.start >= offset)?;
                let gap = self.doc.slice(offset..self.units[ix].range.start).to_string();
                gap.chars().all(|c| c == ' ' || c == '\t').then_some(ix)
            });
        match hit {
            Some(ix) => {
                let cursor = cursor.unwrap_or(offset.saturating_sub(self.units[ix].range.start));
                self.focus_unit(ix, cursor, window, cx)
            }
            None => self.focus_range(offset..offset, None, false, 0, window, cx),
        }
    }

    fn focus_range(
        &mut self,
        range: Range<usize>,
        id: Option<BlockId>,
        enter_newline: bool,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_link_preview(cx);
        let text = self.doc.slice(range.clone()).to_string();
        let cursor = clamp_to_char_boundary(&text, cursor.min(text.len()));
        // 这一段已经有控件在画（浏览态也是它）：接着用它，字一个像素都不动。
        let textarea = match self.presenter_for(id, &range).and_then(|key| self.presenters.get(&key)) {
            Some(p) => p.textarea.clone(),
            None => cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 100_000)),
        };
        textarea.update(cx, |ta, cx| {
            if ta.value().as_ref() != text {
                ta.set_value(text, window, cx);
            }
            ta.set_selected_range(cursor..cursor, cx);
            ta.focus(window, cx);
        });
        self.install_focus(range, id, enter_newline, textarea, window, cx);
    }

    /// 把 `textarea` 设为编辑中的那一段：订阅它的输入、光标与按键。文字与光标由调用方备好。
    pub(super) fn install_focus(
        &mut self,
        range: Range<usize>,
        id: Option<BlockId>,
        enter_newline: bool,
        textarea: Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let facts = crate::diagnostics::Facts {
            doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
            version: self.doc.version(),
            bytes: range.len() as u64,
            ..Default::default()
        };
        crate::diagnostics::measure("editor_focus", facts, || {
            self.install_focus_impl(range, id, enter_newline, textarea, window, cx)
        });
    }

    fn install_focus_impl(
        &mut self,
        range: Range<usize>,
        id: Option<BlockId>,
        enter_newline: bool,
        textarea: Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_selection.is_some() {
            let selection = textarea.read(cx).selected_range();
            let reversed = textarea.read(cx).is_selection_reversed();
            self.clear_text_selection(cx);
            textarea.update(cx, |input, cx| input.set_selected_range_with_direction(selection, reversed, cx));
        }
        let subscription = cx.subscribe_in(&textarea, window, Self::on_input_event);
        let editor = cx.weak_entity();
        let pair_keys = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = editor.update(cx, |this, cx| this.observe_pair_key(event, window, cx));
        });
        let mut last_selection = None;
        let mut last_text: Option<SharedString> = None;
        let cursor_subscription = cx.observe_in(&textarea, window, move |this, textarea, window, cx| {
            if this.focused.as_ref().is_some_and(|f| f.textarea == textarea) {
                let selection = textarea.read(cx).selected_range();
                let value = textarea.read(cx).value();
                let typing = last_text.as_ref().is_some_and(|text| *text != value);
                last_text = Some(value);
                if last_selection.as_ref() != Some(&selection) {
                    last_selection = Some(selection.clone());
                    // 光标移进 `$…$` 时改到弹窗，段落预览保持不动。正在打字（刚打完 `$x`）时不弹，
                    // 否则闭合的 `$` 会被当成新字符。
                    if selection.is_empty()
                        && !typing
                        && !this.input_composing(window, cx)
                        && this.images.is_some()
                        && this.focused.as_ref().is_some_and(|focused| !focused.math_popup)
                        && !this.note_source
                        && !this
                            .focused
                            .as_ref()
                            .and_then(|focused| focused.id)
                            .is_some_and(|id| this.source_blocks.contains(&id))
                        && let Some(local) =
                            math_ui::inline_formula_containing(&textarea.read(cx).value(), selection.start)
                    {
                        let (start, id) = {
                            let focused = this.focused.as_ref().unwrap();
                            (focused.range.start, focused.id)
                        };
                        this.open_math_popup(start + local.start..start + local.end, id, window, cx);
                        return;
                    }
                    if this.normalize_caret(&textarea, cx) {
                        return;
                    }
                    // 选区停下来 300 ms 后浮出工具条（5.9）
                    this.schedule_toolbar(cx);
                    cx.notify();
                }
            }
            if this.focused.as_ref().is_some_and(|f| f.textarea == textarea && f.pairs.pending.is_some())
                && this.input_composing(window, cx)
            {
                this.focused.as_mut().unwrap().pairs.pending = None;
            }
            if this.focused.as_ref().is_some_and(|f| f.textarea == textarea)
                && (this.wiki.is_some() || this.tag_menu.is_some())
                && let Some(f) = &this.focused
                && textarea.read(cx).value().as_ref() == this.doc.slice(f.range.clone())
            {
                if this.wiki.is_some() && !this.wiki_is_current(cx) {
                    this.wiki = None;
                    cx.notify();
                }
                if this.tag_menu.is_some() && !this.tag_is_current(cx) {
                    this.tag_menu = None;
                    cx.notify();
                }
            }
        });
        self.last_edit_at = None;
        log::debug!("focus {:?} id={:?}", range, id);
        self.selection = None;
        self.selected_node = None;
        self.wiki = None;
        self.tag_menu = None;
        match self.presenter_key_of(&textarea) {
            Some(presenter::Key { id, part: presenter::Part::Cell(..) }) => self.freeze_table(id),
            _ => self.table_frozen = None,
        }
        self.focused = Some(Focused {
            range,
            id,
            enter_newline,
            math_popup: false,
            empty_attrs: None,
            textarea,
            pairs: Default::default(),
            highlight: Default::default(),
            _pair_keys: pair_keys,
            _subscription: subscription,
            _cursor_subscription: cursor_subscription,
        });
        let empty_attrs = self
            .empty_slots
            .iter()
            .find(|slot| self.focused.as_ref().is_some_and(|f| f.range == slot.range))
            .map(|slot| slot.attrs.clone());
        self.inherit_empty_style(empty_attrs, cx);
        self.sync_diagram_preview(true, cx);
        self.refresh_markup(cx);
        cx.notify();
    }

    /// 默认藏标记。偏好、整篇源码、或这一块的「编辑源码」打开时，回到现在的源码态。
    pub fn hides_markers(&self, cx: &App) -> bool {
        !self.note_source && !focus_shows_source(cx)
    }

    pub fn note_source(&self) -> bool {
        self.note_source
    }

    pub fn sync_presentation(&mut self, cx: &mut Context<Self>) {
        self.exit_edit(cx);
        self.presenters.clear();
        cx.notify();
    }

    pub fn toggle_note_source(&mut self, cx: &mut Context<Self>) {
        self.note_source = !self.note_source;
        self.sync_presentation(cx);
    }

    fn block_shows_source(&self, id: BlockId) -> bool {
        self.source_blocks.contains(&id)
    }

    pub(super) fn toggle_block_source(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_blocks.contains(&id) {
            self.source_blocks.remove(&id);
            self.exit_edit(cx);
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        self.source_blocks.insert(id);
        self.exit_edit(cx);
        self.presenters.retain(|key, _| key.id != id);
        self.focus_block(id, window, cx);
    }

    fn conceal_focused(&self, cx: &App) -> bool {
        if self.focused.as_ref().is_some_and(|focused| focused.math_popup) {
            return false;
        }
        if !self.hides_markers(cx) {
            return false;
        }
        let Some(focused) = &self.focused else { return false };
        let Some(id) = focused.id else { return false };
        if self.source_blocks.contains(&id) {
            return false;
        }
        if self.editing_code() {
            return false;
        }
        if self.presenter_key_of(&focused.textarea).is_some() {
            return true;
        }
        // 夹在行内公式之间的那段文字：公式留在预览里，文字照样藏标记
        let Some(block) = self.doc.blocks().find(id) else { return false };
        if !matches!(block.kind, BlockKind::Paragraph | BlockKind::Heading { .. }) {
            return false;
        }
        let text = self.doc.slice(self.doc.content_range(block)).to_string();
        !preview::is_image_embed(text.trim()) && aero_core::rich_content::pdf_embed(&text).is_none()
    }

    fn refresh_markup(&mut self, cx: &mut Context<Self>) {
        let Some(focused) = &self.focused else { return };
        let textarea = focused.textarea.clone();
        if let Some(key) = self.presenter_key_of(&textarea) {
            self.restyle_presenter(key, cx);
            return;
        }
        let range = focused.range.clone();
        let mut markup = if self.conceal_focused(cx) {
            let text = textarea.read(cx).value().to_string();
            let analysis = aero_core::markup::analyze(&text);
            self.presenter_markup(&text, &analysis, &presenter::Extra::default(), cx)
        } else {
            gpui_kit::base::input::Markup::default()
        };
        markup.styles.extend(self.find_highlights(&range, cx));
        textarea.update(cx, |textarea, cx| textarea.set_markup(markup, cx));
    }

    /// 光标不停在藏起来的行首标记（`# `、`> `）前面，也不停在隐藏字节中间：
    /// 在那里打字会拆坏标记，让语法露出来。返回是否挪了光标。
    fn normalize_caret(&mut self, textarea: &Entity<TextareaState>, cx: &mut Context<Self>) -> bool {
        if !self.conceal_focused(cx) {
            return false;
        }
        let ta = textarea.read(cx);
        let selection = ta.selected_range();
        if !selection.is_empty() {
            return false;
        }
        let text = ta.value().to_string();
        let caret = selection.start;
        let analysis = self.body_analysis(self.focused.as_ref().and_then(|f| f.id), &text, Some(selection));
        let conceal: Vec<_> =
            analysis.conceal.iter().filter(|range| !analysis.hard_breaks.contains(range)).cloned().collect();
        let target = analysis
            .hard_breaks
            .iter()
            .find(|range| range.start < caret && caret < range.end)
            .map_or_else(|| text_ops::settle_caret(&conceal, &text, caret), |range| range.end);
        if target == caret {
            return false;
        }
        textarea.update(cx, |ta, cx| ta.set_selected_range(target..target, cx));
        true
    }

    /// 标题正文开头再打 `## `（井号和文字之间有空格）时，改这一级标题，不把符号留在标题里。
    fn retarget_typed_heading(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.hides_markers(cx) {
            return false;
        }
        let Some(focused) = &self.focused else { return false };
        let textarea = focused.textarea.clone();
        let text = textarea.read(cx).value().to_string();
        let cursor = textarea.read(cx).selected_range().start;
        let Some((rewritten, new_cursor)) = text_ops::typed_heading_rewrite(&text, cursor) else {
            return false;
        };
        let Some(ix) = self.focused_unit() else { return false };
        if !matches!(self.units[ix].kind, BlockKind::Heading { .. }) {
            return false;
        }
        let start = self.units[ix].range.start;
        let end = self.units[ix].range.end;
        if self.doc.slice(start..end) != text {
            return false;
        }
        let rewritten_len = rewritten.len();
        if let Err(err) = self.doc.edit_coalescing(Edit::replace(start..end, rewritten.clone())) {
            log::error!("heading retarget rejected: {err}");
            return false;
        }
        if self.doc.len() >= 256 * 1024 {
            if let Some(focused) = &mut self.focused {
                focused.range.end = start + rewritten_len;
            }
            textarea.update(cx, |ta, cx| {
                ta.set_value(rewritten, window, cx);
                ta.set_selected_range(new_cursor..new_cursor, cx);
            });
            self.after_doc_change(cx);
            return true;
        }
        // 区间还指着替换前的字节，缩短后会落进后面的汉字中间
        self.focused = None;
        self.after_doc_change(cx);
        self.focus_at(start + new_cursor, None, window, cx);
        true
    }

    /// `- ` / `1. ` 打完后，解析已经把它变成列表；把控件收成列表项正文，标记留给列表容器画。
    fn promote_typed_prefix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.hides_markers(cx) {
            return false;
        }
        let Some(focused) = &self.focused else { return false };
        let textarea = focused.textarea.clone();
        let text = textarea.read(cx).value().to_string();
        let cursor = textarea.read(cx).selected_range().start;
        let Some(prefix) = ops::typed_prefix_len(&text, cursor) else { return false };
        let doc_pos = focused.range.start + cursor.min(text.len());
        let Some(ix) = unit_at(&self.units, doc_pos) else { return false };
        let unit_text = self.doc.slice(self.units[ix].range.clone()).to_string();
        if unit_text == text {
            return false;
        }
        let content_cursor = cursor.saturating_sub(prefix).min(unit_text.len());
        self.focus_unit(ix, content_cursor, window, cx);
        true
    }

    /// 退出编辑态（不改焦点）。失焦即落盘（10.1）。
    fn exit_edit(&mut self, cx: &mut Context<Self>) {
        self.cancel_link_preview(cx);
        self.slash = None;
        self.color_menu = None;
        self.hide_toolbar(cx);
        self.wiki = None;
        self.tag_menu = None;
        self.table_frozen = None;
        self.rich.clear_preview();
        if self.focused.take().is_some() {
            self.last_edit_at = None;
            self.save_now(cx);
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    /// 编辑态里的 Esc（文本控件的 `Escape` 冒泡到这里）：先关菜单 / 标题编辑；否则退出编辑并选中刚才的块
    /// （`ui_design.md` 6："Esc 两段式退出"）。光标在没有块的空位上时直接回浏览态。
    fn on_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_navigation(cx);
        self.cancel_link_preview(cx);
        if self.close_image_viewer(window, cx) {
            return;
        }
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.close_color_menu(window, cx) {
            return;
        }
        if self.close_block_menu(cx) {
            return;
        }
        if let Some(selection) = self.text_selection {
            self.clear_text_selection(cx);
            self.focus_at(selection.head, None, window, cx);
            return;
        }
        if self.selected_node.take().is_some() {
            cx.notify();
            return;
        }
        if self.cancel_block_drag(window, cx) {
            return;
        }
        if self.dismiss_toolbar(cx) {
            return;
        }
        if self.tag_menu.take().is_some() || self.wiki.take().is_some() {
            cx.notify();
            return;
        }
        if self.slash.take().is_some() {
            cx.notify();
            return;
        }
        if self.focused.is_none() && self.selected_image.take().is_some() {
            cx.notify();
            return;
        }
        match self.focused_unit() {
            Some(ix) => self.select_blocks(ix, ix, window, cx),
            None => self.blur_to_browse(window, cx),
        }
    }

    /// 块选中态里的 Esc（或程序化的 `BlurEditor`）：回浏览态。没什么可退的就 propagate。
    fn on_blur_editor(&mut self, _: &BlurEditor, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_block_menu(cx) {
            return;
        }
        if let Some(selection) = self.text_selection {
            self.clear_text_selection(cx);
            self.focus_at(selection.head, None, window, cx);
            return;
        }
        self.cancel_link_preview(cx);
        if self.close_image_viewer(window, cx) {
            return;
        }
        if self.cancel_block_drag(window, cx) {
            return;
        }
        let busy = self.slash.is_some()
            || self.focused.is_some()
            || self.selection.is_some()
            || self.selected_node.is_some();
        if busy {
            self.blur_to_browse(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn cancel_block_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.dragging_block && self.block_drop.is_none() {
            return false;
        }
        self.dragging_block = false;
        self.block_drop = None;
        cx.stop_active_drag(window);
        cx.notify();
        true
    }

    fn blur_to_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tag_menu.take().is_some() || self.wiki.take().is_some() {
            cx.notify();
            return;
        }
        if self.slash.take().is_some() {
            cx.notify();
            return;
        }
        self.exit_edit(cx);
        let blocks = self.selection.take();
        if self.selected_node.take().is_some() || blocks.is_some() {
            cx.notify();
        }
        self.focus_handle.focus(window, cx);
    }

    // ---- 块选中态（`ui_design.md` 6） ----

    #[cfg(test)]
    pub fn selected_blocks(&self) -> Option<Range<usize>> {
        self.selection.map(|s| s.first()..s.last() + 1)
    }

    /// 选中 `anchor..=head` 这些单位：退出编辑态（落盘），焦点回容器，`head` 那块滚到可见处。
    fn select_blocks(&mut self, anchor: usize, head: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_text_selection(cx);
        self.selected_node = None;
        if self.units.is_empty() {
            self.blur_to_browse(window, cx);
            return;
        }
        let last = self.units.len() - 1;
        let (anchor, head) = (anchor.min(last), head.min(last));
        self.slash = None;
        self.exit_edit(cx);
        self.selected_image = None;
        self.selection = Some(BlockSelection { anchor, head });
        self.reveal = Some(self.units[head].id);
        self.reveal_mode = RevealMode::Visible;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// ↑↓：选区收成一块并移动；⇧↑↓：只动 `head`。到头了就停。没有选区时 propagate。
    fn move_selection(&mut self, delta: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sel) = self.selection else {
            cx.propagate();
            return;
        };
        let last = self.units.len().saturating_sub(1) as isize;
        let head = (sel.head as isize + delta).clamp(0, last) as usize;
        let anchor = if extend { sel.anchor } else { head };
        self.select_blocks(anchor, head, window, cx);
    }

    fn on_select_up(&mut self, _: &SelectBlockUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, false, window, cx);
    }

    fn on_select_down(&mut self, _: &SelectBlockDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, false, window, cx);
    }

    /// ⇧↑ / ⇧↓：块选中态里扩展选区；编辑态里光标已在首 / 末行时，字符选区升级为块选区（当前块 + 相邻块）。
    fn extend_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.extend_text_selection(delta, window, cx) {
            return;
        }
        if self.selection.is_some() {
            self.move_selection(delta, true, window, cx);
            return;
        }
        let Some((text, cursor)) = self.textarea_text_and_cursor(cx) else {
            cx.propagate();
            return;
        };
        let (line, _) = line_col(&text, cursor);
        let at_edge = if delta < 0 { line == 0 } else { line + 1 == line_count(&text) };
        let Some(ix) = self.focused_unit().filter(|_| at_edge) else {
            cx.propagate();
            return;
        };
        let last = self.units.len().saturating_sub(1) as isize;
        let head = (ix as isize + delta).clamp(0, last) as usize;
        self.select_blocks(ix, head, window, cx);
    }

    fn on_extend_up(&mut self, _: &ExtendBlockUp, window: &mut Window, cx: &mut Context<Self>) {
        self.extend_selection(-1, window, cx);
    }

    fn on_extend_down(&mut self, _: &ExtendBlockDown, window: &mut Window, cx: &mut Context<Self>) {
        self.extend_selection(1, window, cx);
    }

    fn unit_under_pointer(&self, position: Point<Pixels>) -> Option<BlockId> {
        self.unit_bounds
            .iter()
            .find(|(id, bounds)| bounds.contains(&position) && self.unit_index(*id).is_some())
            .map(|(id, _)| *id)
    }

    fn stop_text_drag(&mut self) {
        self.text_drag_anchor = None;
        self.text_drag_pointer = None;
        self.text_drag_scroll_task = None;
    }

    fn text_drag_scroll_delta(&self, position: Point<Pixels>) -> Pixels {
        let bounds = self.scroll.bounds();
        if bounds.size.height <= px(0.) || position.x < bounds.left() || position.x > bounds.right() {
            return px(0.);
        }
        let margin = px(32.).min(bounds.size.height / 4.);
        if position.y < bounds.top() + margin {
            (bounds.top() + margin - position.y).min(px(24.))
        } else if position.y > bounds.bottom() - margin {
            -(position.y - bounds.bottom() + margin).min(px(24.))
        } else {
            px(0.)
        }
    }

    fn scroll_text_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_drag_scroll_task.is_some() {
            return;
        }
        self.text_drag_scroll_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let active = this
                    .update_in(cx, |this, window, cx| {
                        let Some(position) =
                            this.text_drag_pointer.filter(|_| this.text_drag_anchor.is_some())
                        else {
                            return false;
                        };
                        if this.io.suspended || this.input_composing(window, cx) {
                            return false;
                        }
                        let delta = this.text_drag_scroll_delta(position);
                        let before = this.scroll.offset();
                        let max = this.scroll.max_offset().y.max(px(0.));
                        let offset = point(before.x, (before.y + delta).clamp(-max, px(0.)));
                        if offset.y != before.y {
                            this.scroll.set_offset(offset);
                            cx.notify();
                        }
                        let bounds = this.scroll.bounds();
                        let inside = point(
                            position.x,
                            position.y.clamp(bounds.top() + px(1.), bounds.bottom() - px(1.)),
                        );
                        this.track_text_drag(
                            &MouseMoveEvent {
                                position: inside,
                                pressed_button: Some(MouseButton::Left),
                                modifiers: Modifiers::default(),
                            },
                            window,
                            cx,
                        );
                        this.text_drag_pointer = Some(position);
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        }));
    }

    fn track_text_drag(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.stop_text_drag();
            return;
        }
        let Some(anchor) = self.text_drag_anchor else { return };
        if self.dragging_block || cx.has_active_drag() || self.input_composing(window, cx) {
            return;
        }
        let Some(anchor_index) = self.unit_index(anchor) else { return };
        let selecting = self.selection.filter(|selection| selection.anchor == anchor_index);
        if selecting.is_none() && self.text_selection.is_none() && self.focused_block_id() != Some(anchor) {
            return;
        }
        self.text_drag_pointer = Some(event.position);
        if self.text_drag_scroll_delta(event.position) != px(0.) {
            self.scroll_text_drag(window, cx);
        }
        let Some(head) = self.unit_under_pointer(event.position).and_then(|id| self.unit_index(id)) else {
            return;
        };
        if let Some(start) = self.text_drag_start
            && let Some(end) = self.text_position_at(event.position, cx)
            && self.units[anchor_index.min(head)..=anchor_index.max(head)]
                .iter()
                .all(|unit| !unit.selection_parts(&self.doc).is_empty())
        {
            let same_input = self.presenters.values().any(|p| {
                p.range.start <= start && start <= p.range.end && p.range.start <= end && end <= p.range.end
            });
            if same_input && self.text_selection.is_none() {
                return;
            }
            self.select_text_range(start, end, window, cx);
            cx.stop_propagation();
            return;
        }
        if selecting.is_none() && head == anchor_index {
            return;
        }
        self.clear_text_selection(cx);
        if selecting.is_none_or(|selection| selection.head != head) {
            self.select_blocks(anchor_index, head, window, cx);
        }
        cx.stop_propagation();
    }

    fn on_edit_selected(&mut self, _: &EditSelectedBlock, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selection.map(|s| s.head).or_else(|| self.selected_edit_unit(cx)) else {
            cx.propagate();
            return;
        };
        self.focus_unit(ix, self.units[ix].range.len(), window, cx);
    }

    fn selection_targets(&self) -> Vec<BlockId> {
        if let Some(id) = self.selected_node {
            return block_ops::targets(&self.doc, [id]);
        }
        let Some(sel) = self.selection else { return Vec::new() };
        let ids = self.units[sel.first()..=sel.last()]
            .iter()
            // Empty quote/highlight placeholders are virtual paragraphs.
            .filter(|unit| !unit.range.is_empty() || !matches!(unit.kind, BlockKind::Paragraph))
            .map(|unit| unit.id);
        block_ops::targets(&self.doc, ids)
    }

    /// ⌫ / ⌦：删掉选中的块，一个撤销组；选区落到原位置上的下一块（没有就上一块；文档空了回浏览态）。
    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        self.delete_block_targets(&self.selection_targets(), window, cx);
    }

    fn delete_block_targets(&mut self, ids: &[BlockId], window: &mut Window, cx: &mut Context<Self>) {
        let edits = block_ops::deletions(&self.doc, &self.doc.to_string(), ids);
        let Some(last) = edits.last() else { return };
        let at = last.range.start;
        if let Err(err) = self.doc.edit_group(edits) {
            log::error!("edit rejected: {err}");
            return;
        }
        self.finish_block_removal(at, window, cx);
    }

    fn finish_block_removal(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = None;
        self.selection = None;
        self.selected_node = None;
        self.last_edit_at = None;
        self.after_doc_change(cx);
        self.ensure_current_parse();
        if !self.units.is_empty() {
            let ix = self.units.partition_point(|unit| unit.range.end < at).min(self.units.len() - 1);
            self.select_blocks(ix, ix, window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
    }

    fn on_delete_selected(&mut self, _: &DeleteSelectedBlocks, window: &mut Window, cx: &mut Context<Self>) {
        if self.replace_selected_text("", window, cx) {
            return;
        }
        if self.selection.is_none()
            && let Some((id, _)) = self.selected_image.take()
            && let Some(ix) = self.unit_index(id)
        {
            self.selection = Some(BlockSelection { anchor: ix, head: ix });
        }
        if self.selection.is_some() || self.selected_node.is_some() {
            self.delete_selected(window, cx);
        } else {
            cx.propagate();
        }
    }

    // ---- 块 gutter（`ui_design.md` 5.3） ----

    fn unit_index(&self, id: BlockId) -> Option<usize> {
        self.unit_indices.get(&id).copied()
    }

    /// 点图片：只记住这张图，方便画选中框和 ⌫ 删除，不给整块上选中底色。
    pub(super) fn select_image(
        &mut self,
        id: BlockId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_edit(cx);
        self.selection = None;
        self.selected_node = None;
        self.selected_image = Some((id, index));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn selected_image_index(&self, id: BlockId) -> Option<usize> {
        self.selected_image.and_then(|(block, index)| (block == id).then_some(index))
    }

    /// gutter 的 `⠿`：进入块选中态；拖动走 `on_drag`。
    fn select_block_by_id(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        if self.doc.blocks().find(id).is_some_and(|block| {
            aero_core::containers::is_editable(&block.kind)
                || matches!(block.kind, BlockKind::List { .. } | BlockKind::ListItem { .. })
        }) {
            self.select_node(id, window, cx);
        } else if let Some(ix) = self.unit_index(id) {
            self.select_blocks(ix, ix, window, cx);
        }
    }

    fn select_node(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_text_selection(cx);
        self.exit_edit(cx);
        self.selection = None;
        self.selected_image = None;
        self.selected_node = Some(id);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn on_copy_selected(&mut self, _: &CopySelectedBlocks, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_selected_text(cx) {
            return;
        }
        self.ensure_current_parse();
        let ids = self.selection_targets();
        if ids.is_empty() {
            cx.propagate();
        } else {
            self.copy_block_targets(&ids, cx);
        }
    }

    fn on_cut_selected(&mut self, _: &CutSelectedBlocks, window: &mut Window, cx: &mut Context<Self>) {
        if self.copy_selected_text(cx) {
            self.replace_selected_text("", window, cx);
            return;
        }
        self.ensure_current_parse();
        let ids = self.selection_targets();
        if ids.is_empty() {
            cx.propagate();
        } else {
            self.cut_blocks(&ids, window, cx);
        }
    }

    // ---- 控件事件 ----

    fn on_input_event(
        &mut self,
        textarea: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_current = self.focused.as_ref().is_some_and(|f| &f.textarea == textarea);
        if !is_current {
            return;
        }
        match event {
            InputEvent::Change => self.on_change(window, cx),
            // ⏎ 由 SplitBlock 动作截获（见 actions.rs）；⇧⏎ 软换行由控件自己插入，随后的 Change 已经写回
            InputEvent::PressEnter { .. } | InputEvent::Focus => {}
            // 弹层（命令面板、颜色菜单）暂借焦点，保留控件和选区供命令执行，但仍按失焦规则保存。
            InputEvent::Blur if self.picker_open || self.color_menu.is_some() => self.save_now(cx),
            InputEvent::Blur => self.exit_edit(cx),
        }
    }

    /// 控件文本 → 文档：收缩成最小编辑写回。
    fn on_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let facts = crate::diagnostics::Facts {
            doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
            version: self.doc.version(),
            bytes: self.doc.len() as u64,
            ..Default::default()
        };
        crate::diagnostics::measure("edit_input", facts, || self.on_change_impl(window, cx));
    }

    fn on_change_impl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_selection.is_some() {
            if self.input_composing(window, cx) {
                return;
            }
            if let Some(focused) = &self.focused {
                let before = self.doc.slice(focused.range.clone()).to_string();
                let after = focused.textarea.read(cx).value();
                if let Some(edit) = minimal_edit(0, &before, &after) {
                    self.replace_selected_text(&edit.text, window, cx);
                }
            }
            return;
        }
        self.parse_window = Some(window.window_handle());
        self.sanitize_cell(window, cx);
        let paired = self.complete_pairs(window, cx);
        if self.fill_empty_highlight(window, cx) {
            return;
        }
        if self.hides_markers(cx)
            && !self.note_source
            && !self.input_composing(window, cx)
            && let Some(f) = &self.focused
            && let Some(id) = f.id
            && !self.source_blocks.contains(&id)
        {
            let content_id = self.presenter_for(Some(id), &f.range).map_or(id, presenter::Key::content_id);
            let prefix = aero_core::containers::continuation(&self.doc, content_id);
            let old = self.doc.slice(f.range.clone()).to_string();
            let textarea = f.textarea.clone();
            let current = textarea.read(cx).value();
            let selection = textarea.read(cx).selected_range();
            let (text, selection) = aero_core::containers::repair_prefixes(
                &current,
                &prefix,
                old.starts_with(&prefix),
                selection,
            );
            if text != current.as_ref() {
                textarea.update(cx, |ta, cx| {
                    ta.set_value(text, window, cx);
                    ta.set_selected_range(selection, cx);
                });
            }
        }
        let Some(f) = self.focused.as_mut() else { return };
        let new_text = f.textarea.read(cx).value();
        let old_text = self.doc.slice(f.range.clone()).to_string();
        let Some(mut edit) = minimal_edit(f.range.start, &old_text, &new_text) else { return };

        let now = Instant::now();
        let small = !edit.text.contains('\n') && edit.text.len() <= 8 && edit.range.len() <= 8;
        let coalesce =
            !paired && small && self.last_edit_at.is_some_and(|t| now.duration_since(t) < COALESCE_WINDOW);
        let delta = edit.delta();
        let materialized_style =
            old_text.trim().is_empty() && !new_text.trim().is_empty() && f.empty_attrs.is_some();
        if materialized_style {
            let cursor = f.textarea.read(cx).cursor();
            let start = f.range.start;
            let (styled, cursor) =
                match empty_slots::styled_input(&new_text, cursor, f.empty_attrs.as_ref().unwrap()) {
                    Ok(styled) => styled,
                    Err(err) => {
                        log::error!("empty paragraph style rejected: {err}");
                        return;
                    }
                };
            let keeps_body = !new_text.contains(['\n', '\r']) && styled.starts_with(new_text.as_ref());
            edit = Edit::replace(f.range.clone(), styled);
            if let Err(err) = self.doc.edit(edit) {
                log::error!("edit rejected: {err}");
                return;
            }
            if keeps_body {
                // Retain the input client on an ordinary first commit. Large
                // documents can keep their normal background parse path, and
                // subsequent letters coalesce with this input and its style.
                f.range.end = start + new_text.len();
                self.last_edit_at = (!paired).then_some(now);
                self.after_doc_change(cx);
                self.update_wiki(window, cx);
                self.update_tags(cx);
                self.update_slash(cx);
                self.refresh_markup(cx);
                self.settle_image_embed(window, cx);
                return;
            }
            self.focused = None;
            self.last_edit_at = None;
            self.after_doc_change(cx);
            self.ensure_current_parse();
            self.focus_at(start + cursor, None, window, cx);
            self.update_wiki(window, cx);
            self.update_tags(cx);
            self.update_slash(cx);
            self.settle_image_embed(window, cx);
            return;
        }
        let result = if coalesce { self.doc.edit_coalescing(edit) } else { self.doc.edit(edit) };
        if let Err(err) = result {
            log::error!("edit rejected: {err}");
            return;
        }
        f.range.end = (f.range.end as isize + delta).max(f.range.start as isize) as usize;
        self.last_edit_at = (!paired).then_some(now);
        self.after_doc_change(cx);
        self.update_wiki(window, cx);
        self.update_tags(cx);
        self.update_slash(cx);
        if !self.promote_typed_prefix(window, cx) && !self.retarget_typed_heading(window, cx) {
            self.refresh_markup(cx);
        }
        self.settle_image_embed(window, cx);
    }

    fn fill_empty_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(focused) = self.focused.as_ref().filter(|f| f.range.is_empty()) else { return false };
        let Some(id) = focused.id else { return false };
        let Some(block) = self.doc.blocks().find(id) else { return false };
        if !matches!(&block.kind, BlockKind::Directive { name } if name == "highlight")
            || !block.children.is_empty()
            || self.input_composing(window, cx)
        {
            return false;
        }
        let input = focused.textarea.read(cx);
        let raw = input.value();
        if raw.is_empty() {
            return false;
        }
        let at = focused.range.start;
        let cursor = input.cursor();
        let prefix = aero_core::containers::continuation(&self.doc, id);
        let mut text = format!("{prefix}{}", raw.replace('\n', &format!("\n{prefix}")));
        let offset = at + cursor + (1 + raw[..cursor].bytes().filter(|&b| b == b'\n').count()) * prefix.len();
        if at < self.doc.len() && self.doc.slice(at..at + 1) != "\n" {
            text.push('\n');
        }
        self.structural_edit(Edit::insert(at, text), offset, window, cx);
        true
    }

    /// 这一段已经变成整段图片嵌入时，退出文本框，改回和预览同一张图。
    fn settle_image_embed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.focused_unit() else { return };
        if self.keeps_rendered_image(self.units[ix].id, cx) {
            self.select_blocks(ix, ix, window, cx);
        }
    }

    /// 实时预览里，整段只有图片嵌入时不进源码框。显式「查看源码」仍打开文本。
    fn keeps_rendered_image(&self, id: BlockId, cx: &App) -> bool {
        self.hides_markers(cx) && !self.block_shows_source(id) && self.unit_is_image_embed(id)
    }

    fn on_open_character_palette(
        &mut self,
        _: &OpenCharacterPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(focused) = &self.focused else {
            cx.propagate();
            return;
        };
        let textarea = focused.textarea.clone();
        if !textarea.focus_handle(cx).is_focused(window) || !textarea.read(cx).is_editable() {
            cx.propagate();
            return;
        }
        let selection = textarea.read(cx).selected_range();
        self.slash = None;
        self.hide_toolbar(cx);
        self.last_edit_at = None;
        // Next-frame callbacks precede paint; the native input handler needs one complete paint first.
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, window, cx| {
                if this.focused.as_ref().is_some_and(|focused| focused.textarea == textarea)
                    && textarea.focus_handle(cx).is_focused(window)
                    && textarea.read(cx).is_editable()
                    && textarea.read(cx).selected_range() == selection
                {
                    window.show_character_palette();
                }
            });
        });
        cx.notify();
    }

    // ---- `/` 菜单（7.1） ----

    /// 每次控件文本变化后：光标前有 `/query` 就开着菜单并实时过滤，否则关掉。
    fn update_slash(&mut self, cx: &mut Context<Self>) {
        if self.wiki.is_some() || self.tag_menu.is_some() {
            self.slash = None;
            return;
        }
        let Some((text, cursor)) = self.textarea_text_and_cursor(cx) else { return };
        let Some(f) = self.focused.as_ref() else { return };
        // 代码块等源码单位里 `/` 只是字符
        if f.enter_newline {
            return;
        }
        let next = slash::trigger(&text, cursor).and_then(|(at, query)| {
            let matches = slash::filter(query);
            (!matches.is_empty()).then(|| (f.range.start + at, query.to_owned(), matches))
        });
        let block_start = f.range.start;
        match next {
            Some((anchor, query, matches)) => {
                let selected = match self.slash.as_ref() {
                    Some(m) if m.anchor == anchor && m.query == query => m.selected.min(matches.len() - 1),
                    _ => 0,
                };
                self.slash = Some(SlashMenu { anchor, block_start, query, matches, selected });
            }
            None => self.slash = None,
        }
        cx.notify();
    }

    fn slash_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(m) = self.slash.as_mut() {
            let n = m.matches.len() as isize;
            m.selected = ((m.selected as isize + delta).rem_euclid(n)) as usize;
            cx.notify();
        }
    }

    /// 确认菜单条目：删掉 `/query`，再把所在块转换成目标类型（或插入日期、上色）。合成一个撤销组。
    fn slash_confirm(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.slash.take() else { return };
        let Some(&hit) = index.or(Some(menu.selected)).and_then(|i| menu.matches.get(i)) else { return };
        let action = match hit {
            slash::Match::Item(ix) => slash::ITEMS[ix].action,
            slash::Match::Color(ix) => SlashAction::Color(ix),
        };
        // 命令前面的空格（"hello /h" 里的那个）一起删掉，但不越过编辑区间起点。
        // 按字符串裁而不是逐字节回退：`/` 前面可能是多字节字符（"段落 /红色"），按字节切会切在半个字上
        let before = self.doc.slice(menu.block_start..menu.anchor).to_string();
        let start = menu.anchor - (before.len() - before.trim_end_matches(' ').len());
        let command = start..menu.anchor + 1 + menu.query.len();
        if let SlashAction::Convert(target) = action
            && let Some(reason) = unit_at(&self.units, menu.block_start).and_then(|ix| {
                ops::conversion_reason(
                    &self.doc,
                    ops::conversion_target(&self.doc, &self.units[ix], target),
                    target,
                )
            })
        {
            use gpui_kit::component::WindowExt as _;
            window.push_notification(gpui_kit::component::notification::Notification::warning(reason), cx);
            return;
        }
        match action {
            SlashAction::SyncReference => self.open_sync_picker(command, false, window, cx),
            SlashAction::ChildDocument => {
                cx.emit(EditorEvent::TransactionRequested(crate::workspace::files::Operation::CreateChild {
                    parent: self.path.clone(),
                    before: self.doc.to_bytes(),
                    range: command,
                    journal: crate::paths::app_data_dir().join("transactions").join(self.workspace.id()),
                }));
            }
            SlashAction::Emoji => {
                self.structural_edit(Edit::delete(menu.anchor..command.end), menu.anchor, window, cx);
                self.on_open_character_palette(&OpenCharacterPalette, window, cx);
            }
            SlashAction::InsertDate => {
                let date = chrono::Local::now().format("%Y-%m-%d").to_string();
                let end = command.start + date.len();
                self.structural_edit(Edit::replace(command, date), end, window, cx);
            }
            SlashAction::Convert(target) => {
                if let Err(err) = self.doc.edit(Edit::delete(command.clone())) {
                    log::error!("edit rejected: {err}");
                    return;
                }
                self.focused = None;
                self.after_doc_change(cx);
                self.convert_at(command.start, target, true, window, cx);
            }
            // `/颜色` 与 `/红色`：先把命令本身删掉，再开菜单 / 直接给这一块上色
            SlashAction::OpenColors | SlashAction::Color(_) => {
                self.structural_edit(Edit::delete(command.clone()), command.start, window, cx);
                match action {
                    SlashAction::OpenColors => {
                        self.open_color_menu(window, cx);
                    }
                    SlashAction::Color(ix) => self.apply_menu_color(ix, cx),
                    _ => unreachable!("只有颜色两种"),
                }
            }
        }
    }

    /// 把 `offset` 所在的单位转成 `target`；那里没有块时写出骨架。`coalesce` 时并入上一个撤销组。
    fn convert_at(
        &mut self,
        offset: usize,
        target: BlockType,
        coalesce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = crate::diagnostics::Operation::new(
            "block_convert",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
                version: self.doc.version(),
                ..Default::default()
            },
        );
        let _scope = operation.enter();
        self.ensure_current_parse();
        // 落在单位上、或只隔着同一行的空白（"hello |" 里的光标）都算那个单位
        let hit = unit_at(&self.units, offset).or_else(|| {
            let ix = self.units.iter().rposition(|u| u.range.end <= offset)?;
            let gap = self.doc.slice(self.units[ix].range.end..offset).to_string();
            gap.chars().all(|c| c == ' ' || c == '\t').then_some(ix)
        });
        let plan = match hit {
            Some(ix) => {
                if let Some(reason) = ops::conversion_reason(
                    &self.doc,
                    ops::conversion_target(&self.doc, &self.units[ix], target),
                    target,
                ) {
                    use gpui_kit::component::WindowExt as _;
                    window.push_notification(
                        gpui_kit::component::notification::Notification::warning(reason),
                        cx,
                    );
                    operation.finish(crate::diagnostics::Outcome::Noop);
                    return;
                }
                ops::convert(&self.doc, &self.units, ix, target)
            }
            None => Some(ops::insert_block(offset, target)),
        };
        let Some(plan) = plan else {
            operation.finish(crate::diagnostics::Outcome::Noop);
            self.focus_at(offset, None, window, cx);
            return;
        };
        let result = if coalesce { self.doc.edit_coalescing(plan.edit) } else { self.doc.edit(plan.edit) };
        if let Err(err) = result {
            operation.finish(crate::diagnostics::Outcome::Failed);
            log::error!("edit rejected: {err}");
            return;
        }
        self.focused = None;
        self.after_doc_change(cx);
        self.focus_at(plan.focus_offset, None, window, cx);
        operation.finish(crate::diagnostics::Outcome::Ok);
    }

    /// `⌘⌥0–8`：转换当前块类型。
    fn on_convert_block(&mut self, action: &ConvertBlock, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        let Some(target) = BlockType::from_shortcut(action.0) else { return };
        let Some(f) = self.focused.as_ref() else {
            cx.propagate();
            return;
        };
        let offset = f.range.start;
        self.slash = None;
        self.convert_at(offset, target, false, window, cx);
    }

    fn change_focused_list_level(
        &mut self,
        direction: ops::ListLevelDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ListLevelOutcome {
        self.ensure_current_parse();
        if self.editing_code() {
            return ListLevelOutcome::NotList;
        }
        let Some(id) = self.focused_block_id() else { return ListLevelOutcome::NotList };
        let item = self
            .doc
            .blocks()
            .find(id)
            .filter(|block| matches!(block.kind, BlockKind::ListItem { .. }))
            .or_else(|| {
                aero_core::containers::ancestors(&self.doc, id)
                    .into_iter()
                    .rev()
                    .find(|block| matches!(block.kind, BlockKind::ListItem { .. }))
            });
        let Some(item) = item else { return ListLevelOutcome::NotList };
        if let Some(plan) = ops::change_list_level(&self.doc, item.id, direction) {
            self.apply_plan(plan, window, cx);
        }
        ListLevelOutcome::Consumed
    }

    fn on_list_outdent(&mut self, _: &ListOutdent, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        if matches!(
            self.change_focused_list_level(ops::ListLevelDirection::Outdent, window, cx),
            ListLevelOutcome::NotList
        ) {
            cx.propagate();
        }
    }

    fn on_menu_confirm(&mut self, _: &MenuConfirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.confirm_tag(None, window, cx) || self.confirm_wiki(None, false, window, cx) {
            return;
        }
        if self.slash.is_some() {
            self.slash_confirm(None, window, cx);
        } else if let Some(presenter::Key { id, part: presenter::Part::Cell(row, col) }) =
            self.focused.as_ref().and_then(|f| self.presenter_key_of(&f.textarea))
        {
            // 表格里 Tab 到下一格，行末换到下一行
            let next = presenter::Key { id, part: presenter::Part::Cell(row, col + 1) };
            let (row, col) = if self.presenters.contains_key(&next) { (row, col + 1) } else { (row + 1, 0) };
            self.move_table_cell(id, row, col, window, cx);
        } else if matches!(
            self.change_focused_list_level(ops::ListLevelDirection::Indent, window, cx),
            ListLevelOutcome::NotList
        ) {
            cx.propagate();
        }
    }

    /// 文本已改：重解析、刷新单位、标脏、排队保存。
    fn after_doc_change(&mut self, cx: &mut Context<Self>) {
        self.clear_text_selection(cx);
        self.cancel_link_preview(cx);
        self.refresh_parse(cx);
        self.publish_live(cx);
        self.refresh_embeds(cx);
        if let Some(f) = self.focused.as_mut() {
            // 单元格、callout 标题与正文从块中间开始：仍属于原来那一块，否则控件会在别处再画一份
            let prev = f.id;
            f.id = unit_at(&self.units, f.range.start)
                .filter(|&ix| {
                    let unit = &self.units[ix];
                    unit.range.start == f.range.start
                        || (Some(unit.id) == prev
                            && unit.range.start <= f.range.start
                            && f.range.end <= unit.range.end)
                })
                .map(|ix| self.units[ix].id);
        }
        self.clamp_selection();
        self.rich.export_menu = None;
        self.sync_diagram_preview(false, cx);
        self.refresh_find(cx);
        self.dirty = true;
        self.save_state = if self.io.writing { SaveState::Saving } else { SaveState::Dirty };
        self.schedule_save(cx);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// 一次不经控件的结构性编辑（拆块、合并、undo）：写回文档后把焦点放到 `offset`。
    fn structural_edit(
        &mut self,
        edit: Edit,
        focus_offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = crate::diagnostics::Operation::new(
            "structural_edit",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
                version: self.doc.version(),
                bytes: edit.text.len() as u64,
                ..Default::default()
            },
        );
        let _scope = operation.enter();
        self.ensure_current_parse();
        if let Err(err) = self.doc.edit(edit) {
            operation.finish(crate::diagnostics::Outcome::Failed);
            log::error!("edit rejected: {err}");
            return;
        }
        self.focused = None;
        self.after_doc_change(cx);
        self.focus_at(focus_offset, None, window, cx);
        operation.finish(crate::diagnostics::Outcome::Ok);
    }

    /// 当前聚焦区间起点上的单位下标。
    fn focused_unit(&self) -> Option<usize> {
        let f = self.focused.as_ref()?;
        unit_at(&self.units, f.range.start).filter(|&ix| self.units[ix].range.start == f.range.start)
    }

    /// 编辑中的这一段在表格里（整张表的源码，或其中一格）：写进去的 `|` 要转义。
    pub(super) fn focused_in_table(&self) -> bool {
        let Some(f) = self.focused.as_ref() else { return false };
        f.id.and_then(|id| self.units.iter().find(|u| u.id == id)).is_some_and(|u| u.kind == BlockKind::Table)
    }

    fn textarea_text_and_cursor(&self, cx: &App) -> Option<(String, usize)> {
        let f = self.focused.as_ref()?;
        let ta = f.textarea.read(cx);
        Some((ta.value().to_string(), ta.cursor()))
    }

    // ---- Enter / Backspace ----

    /// ⏎：段落末新建段落、段落中拆块；列表项续行、空项退出列表（6、7.3）。
    /// 代码块等多行单位 propagate，让文本控件自己插入换行。
    fn on_split_block(&mut self, _: &SplitBlock, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.confirm_tag(None, window, cx) || self.confirm_wiki(None, false, window, cx) {
            return;
        }
        if self.slash.is_some() {
            self.slash_confirm(None, window, cx);
            return;
        }
        self.ensure_current_parse();
        let Some((_, cursor)) = self.textarea_text_and_cursor(cx) else {
            cx.propagate();
            return;
        };
        let Some(f) = self.focused.as_ref() else {
            cx.propagate();
            return;
        };
        if let Some(key) = self.presenter_key_of(&f.textarea) {
            match key.part {
                presenter::Part::CalloutTitle => return self.enter_callout_body(key.id, window, cx),
                presenter::Part::Nested(..)
                | presenter::Part::NestedCell(..)
                | presenter::Part::NestedTitle(..) => {
                    cx.propagate();
                    return;
                }
                presenter::Part::Cell(row, col) => {
                    return self.move_table_cell(key.id, row + 1, col, window, cx);
                }
                _ if f.enter_newline && !self.editing_code() => return self.enter_in_quote(window, cx),
                _ => {}
            }
        }
        if f.enter_newline {
            cx.propagate();
            return;
        }
        let range = f.range.clone();
        let unit = self.focused_unit().map(|ix| self.units[ix].clone());
        let mut empty_attrs = f.empty_attrs.clone().or_else(|| {
            unit.as_ref()
                .filter(|u| u.is_text())
                .and_then(|u| self.doc.blocks().find(u.id))
                .map(|b| b.attrs.clone())
        });
        if let Some(attrs) = &mut empty_attrs {
            aero_core::properties::set(attrs, "aero-aliases", None);
            aero_core::properties::set(attrs, "aero-owner", None);
        }
        empty_attrs = empty_attrs.filter(|attrs| !attrs.is_empty());
        let plan = ops::split(&self.doc, unit.as_ref(), &range, cursor);
        self.apply_plan(plan, window, cx);
        self.inherit_empty_style(empty_attrs, cx);
    }

    fn inherit_empty_style(&mut self, attrs: Option<aero_core::Attrs>, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.focused
            && f.range.is_empty()
            && let Some(mut attrs) = attrs
        {
            aero_core::properties::set(&mut attrs, "aero-aliases", None);
            aero_core::properties::set(&mut attrs, "aero-owner", None);
            attrs.id = None;
            if attrs.is_empty() {
                return;
            }
            let alignment = aero_core::properties::Alignment::of(&attrs);
            f.textarea.update(cx, |ta, cx| {
                use aero_core::properties::Alignment;
                ta.set_text_align(
                    match alignment {
                        Alignment::Center => TextAlign::Center,
                        Alignment::Right => TextAlign::Right,
                        _ => TextAlign::Left,
                    },
                    cx,
                );
                ta.set_justify(alignment == Alignment::Justify, cx);
            });
            f.empty_attrs = Some(attrs.clone());
            if let Some(slot) = self.empty_slots.iter_mut().find(|slot| slot.range == f.range) {
                slot.attrs = attrs;
            } else {
                self.empty_slots.push(empty_slots::EmptySlot { range: f.range.clone(), attrs });
            }
        }
    }

    /// 引用 / callout 正文里的 ⏎：新起一行并带上 `> `（界面上看不见）。空的最后一行再按 ⏎ 离开引用。
    fn enter_in_quote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = self.focused.as_mut() else { return };
        let ta = f.textarea.clone();
        let (text, selection) = {
            let ta = ta.read(cx);
            (ta.value().to_string(), ta.selected_range())
        };
        let ls = line_start(&text, selection.start);
        let line_end = text[selection.end..].find('\n').map_or(text.len(), |i| selection.end + i);
        let line = &text[ls..line_end];
        if selection.is_empty()
            && line_end == text.len()
            && ls > 0
            && line.trim_start_matches('>').trim().is_empty()
        {
            let abs = f.range.start + ls - 1..f.range.start + text.len();
            self.structural_edit(Edit::replace(abs.clone(), "\n\n"), abs.start + 2, window, cx);
            return;
        }
        let depth =
            line.bytes().take_while(|b| *b == b'>' || *b == b' ').filter(|b| *b == b'>').count().max(1);
        let prefix = format!("\n{} ", ">".repeat(depth));
        f.pairs.pending = None;
        ta.update(cx, |ta, cx| ta.replace(prefix, window, cx));
        self.on_change(window, cx);
    }

    /// callout 标题里的 ⏎：到正文开头；还没有正文就先开一行。
    fn enter_callout_body(&mut self, id: BlockId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.doc.blocks().find(id) else { return };
        let range = self.doc.content_range(block);
        let src = self.doc.slice(range.clone()).to_string();
        let Some(parts) = callout_edit_parts(&src) else { return };
        if parts.body.is_empty() {
            let at = range.start + parts.title.end;
            self.structural_edit(Edit::insert(at, "\n> "), at + 3, window, cx);
        } else {
            let body = range.start + parts.body.start..range.start + parts.body.end;
            let cursor = src[parts.body.clone()].find(|c: char| c != '>' && c != ' ').unwrap_or(0);
            self.focus_range(body, Some(id), true, cursor, window, cx);
        }
    }

    /// ⌫ 在块首：列表项脱离列表；段落合并到上一块（保留上一块类型）；否则只移动光标。
    fn on_backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, cursor)) = self.textarea_text_and_cursor(cx) else {
            cx.propagate();
            return;
        };
        if cursor != 0 {
            cx.propagate();
            return;
        }
        self.backspace_at_block_start(window, cx);
    }

    /// 在隐藏了标记的文字里，⌫ / ⌦ 先于文本控件处理：删的是看得见的字，标记不被拆开。
    fn capture_deletion(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_composing(window, cx) || !self.conceal_focused(cx) {
            return;
        }
        let Some(f) = self.focused.as_ref() else { return };
        let ta = f.textarea.read(cx);
        let selection = ta.selected_range();
        if !selection.is_empty() {
            return;
        }
        let text = ta.value().to_string();
        let analysis = self.body_analysis(f.id, &text, Some(selection.clone()));
        let spans: Vec<Range<usize>> = analysis.spans().cloned().collect();
        let hidden_between = |start: usize, end: usize| {
            text[start..end].char_indices().all(|(offset, _)| analysis.conceals(start + offset))
        };
        let line_break = if forward {
            analysis.hard_breaks.iter().find(|range| {
                selection.start < range.end
                    && (range.start <= selection.start || hidden_between(selection.start, range.start))
            })
        } else {
            analysis.hard_breaks.iter().rev().find(|range| {
                range.start < selection.start
                    && (selection.start <= range.end || hidden_between(range.end, selection.start))
            })
        };
        let plan = if let Some(range) = line_break {
            Deletion::Range { range: range.clone(), caret: range.start }
        } else if forward {
            plan_delete(&text, &analysis.conceal, &spans, selection.start)
        } else {
            plan_backspace(&text, &analysis.conceal, &spans, selection.start)
        };
        match plan {
            Deletion::Native => {}
            Deletion::Nothing => cx.stop_propagation(),
            Deletion::AtStart => {
                cx.stop_propagation();
                self.backspace_at_block_start(window, cx);
            }
            Deletion::Range { range, caret } => {
                cx.stop_propagation();
                let f = self.focused.as_mut().expect("checked above");
                f.pairs.pending = None;
                f.textarea.clone().update(cx, |ta, cx| {
                    ta.set_selected_range(range, cx);
                    ta.replace("", window, cx);
                    ta.set_selected_range(caret..caret, cx);
                });
                self.on_change(window, cx);
            }
        }
    }

    /// 块首退格：列表项脱离列表、段落并入上一块，或移到上一块末尾。
    fn backspace_at_block_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        // 单元格、callout 的标题与正文、代码：开头退格不跨出这一格
        if self.editing_code()
            || self
                .focused
                .as_ref()
                .and_then(|f| self.presenter_key_of(&f.textarea))
                .is_some_and(|key| key.part != presenter::Part::Unit)
        {
            return;
        }
        let outcome = match self.focused_unit() {
            Some(ix) => ops::backspace_at_start(&self.doc, &self.units, ix),
            None => {
                let offset = self.focused.as_ref().map_or(0, |f| f.range.start);
                ops::backspace_at_empty_slot(&self.doc, &self.units, offset)
            }
        };
        match outcome {
            ops::Backspace::SelectContainer(id) => {
                self.select_node(id, window, cx);
            }
            ops::Backspace::Edit(plan) => self.apply_plan(plan, window, cx),
            ops::Backspace::MoveTo { unit, cursor } => self.focus_unit(unit, cursor, window, cx),
            ops::Backspace::StyleMismatch { unit, cursor } => {
                self.focus_unit(unit, cursor, window, cx);
                use gpui_kit::component::{WindowExt as _, notification::Notification};
                window.push_notification(Notification::warning("块样式不同，未合并"), cx);
            }
            ops::Backspace::Nothing => {}
        }
    }

    fn apply_plan(&mut self, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        self.structural_edit(plan.edit, plan.focus_offset, window, cx);
    }

    // ---- ↑ / ↓ 跨块 ----

    fn on_block_up(&mut self, _: &BlockUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_across_blocks(false, window, cx);
    }

    fn on_block_down(&mut self, _: &BlockDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_across_blocks(true, window, cx);
    }

    /// ↑ / ↓：光标在这一段的首 / 末**视觉行**时才离开这一段，否则交给文本控件在折行之间移动。
    /// 离开时保持光标的横向位置（9.4）：表格里到上 / 下一行的同一列，callout 标题与正文互通，
    /// 其余到上 / 下一个单位里离得最近的那个字。
    fn move_across_blocks(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        if self.input_composing(window, cx) {
            cx.propagate();
            return;
        }
        let delta = if down { 1 } else { -1 };
        if self.move_tag(delta, cx) || self.move_wiki(delta, cx) {
            return;
        }
        if self.slash.is_some() {
            self.slash_move(delta, cx);
            return;
        }
        let Some((text, cursor)) = self.textarea_text_and_cursor(cx) else {
            cx.propagate();
            return;
        };
        let Some(f) = self.focused.as_ref() else { return };
        let caret = f.textarea.read(cx).range_to_bounds(&(cursor..cursor));
        let area = f.textarea.read(cx).input_bounds();
        let at_edge = match caret {
            // 有布局时按视觉行判断：长段落折成几行，↓ 先在行间走
            Some(caret) if area.size.height > px(0.) => {
                if down {
                    caret.bottom() >= area.bottom() - px(1.)
                } else {
                    caret.top() <= area.top() + px(1.)
                }
            }
            _ => {
                let (line, _) = line_col(&text, cursor);
                if down { line + 1 == line_count(&text) } else { line == 0 }
            }
        };
        if !at_edge {
            cx.propagate();
            return;
        }
        let x = caret.map(|caret| caret.left());
        let key = self.presenter_key_of(&f.textarea);
        let id = f.id;
        let range = f.range.clone();
        // 表格：上 / 下一行的同一列；callout：标题 ↔ 正文
        let sibling = match key.map(|key| key.part) {
            Some(presenter::Part::Cell(row, col)) => {
                let row = if down { Some(row + 1) } else { row.checked_sub(1) };
                row.map(|row| presenter::Part::Cell(row, col))
            }
            Some(presenter::Part::CalloutTitle) if down => Some(presenter::Part::CalloutBody),
            Some(presenter::Part::CalloutBody) if !down => Some(presenter::Part::CalloutTitle),
            _ => None,
        };
        if let (Some(id), Some(part)) = (id, sibling)
            && let Some(target) = self.presenters.get(&presenter::Key { id, part })
            && !(part == presenter::Part::CalloutBody && target.range.is_empty())
        {
            let target = presenter::Key { id, part };
            self.focus_presenter_at_x(target, x, down, window, cx);
            return;
        }
        let col = cursor - line_start(&text, cursor);
        let target = if down {
            ops::down_target(&self.doc, &self.units, &range, col)
        } else {
            ops::up_target(&self.doc, &self.units, range.start, col)
        };
        match target {
            Some((ix, cursor)) => {
                if let Some(cell) = x.and_then(|x| self.table_cell_under(self.units[ix].id, x, down, cx)) {
                    self.focus_presenter_at_x(cell, x, down, window, cx);
                    return;
                }
                self.focus_unit(ix, cursor, window, cx);
                self.place_caret_at_x(x, down, cx);
            }
            None if down => {
                // 已是最后一块：非文本块（代码块、表格、callout 等）用 ↓ 离开时在文末补一个空段落
                let is_text = id
                    .and_then(|id| self.units.iter().find(|u| u.id == id))
                    .is_none_or(|u| u.is_text() && key.is_none_or(|k| k.part == presenter::Part::Unit));
                if !is_text || self.editing_code() {
                    self.append_paragraph(window, cx);
                }
            }
            None => {}
        }
    }

    /// 从上面进表格落在表头行、从下面进落在末行，列取横向位置 `x` 所在的那一列。
    fn table_cell_under(&self, id: BlockId, x: Pixels, first_row: bool, cx: &App) -> Option<presenter::Key> {
        let cells: Vec<(usize, usize)> = self
            .presenters
            .keys()
            .filter(|key| key.id == id)
            .filter_map(|key| match key.part {
                presenter::Part::Cell(row, col) => Some((row, col)),
                _ => None,
            })
            .collect();
        let row = if first_row { 0 } else { cells.iter().map(|(row, _)| *row).max()? };
        let key = |col| presenter::Key { id, part: presenter::Part::Cell(row, col) };
        let mut columns: Vec<usize> = cells.iter().filter(|(r, _)| *r == row).map(|(_, col)| *col).collect();
        columns.sort_unstable();
        let under = columns.iter().copied().find(|col| {
            let area = self.presenters[&key(*col)].textarea.read(cx).input_bounds();
            x < area.right() + px(8.)
        });
        under.or(columns.last().copied()).map(key)
    }

    /// 聚焦一段已经画出来的文字，光标放在离 `x` 最近的字上：从上面下来落在首行，从下面上来落在末行。
    fn focus_presenter_at_x(
        &mut self,
        key: presenter::Key,
        x: Option<Pixels>,
        from_above: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.presenters.get(&key) else { return };
        let (range, nl) = (p.range.clone(), p.enter_newline);
        let cursor = if from_above { 0 } else { range.len() };
        self.focus_range(range, Some(key.id), nl, cursor, window, cx);
        self.place_caret_at_x(x, from_above, cx);
    }

    /// 刚聚焦的那一段里，把光标挪到首行（`top`）或末行上离 `x` 最近的位置。控件还没布局时保持原样。
    fn place_caret_at_x(&mut self, x: Option<Pixels>, top: bool, cx: &mut Context<Self>) {
        let (Some(x), Some(f)) = (x, self.focused.as_ref()) else { return };
        let ta = f.textarea.clone();
        let area = ta.read(cx).input_bounds();
        if area.size.height <= px(0.) {
            return;
        }
        let line = ta.read(cx).line_height().unwrap_or(px(self.appearance.body_font_size * BODY_LINE_HEIGHT));
        let y = if top { area.top() + line / 2. } else { area.bottom() - line / 2. };
        let x = x.clamp(area.left(), area.right() - px(1.));
        if let Some(offset) = ta.read(cx).offset_for_point(point(x, y)) {
            ta.update(cx, |ta, cx| ta.set_selected_range(offset..offset, cx));
        }
    }

    /// 在文末新建空段落并聚焦。
    fn append_paragraph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        match ops::append_paragraph(&self.doc) {
            (Some(edit), at) => self.structural_edit(edit, at, window, cx),
            (None, at) => {
                self.focused = None;
                self.focus_at(at, None, window, cx);
            }
        }
    }

    /// 点击正文下方空白：聚焦最后一个段落尾，或新建段落。
    /// 图片和 PDF 虽然是段落，点它后面不能打开 `![[…]]` 源码，否则和正在看的画面对不上。
    fn on_click_tail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let continue_text = self.units.len().checked_sub(1).is_some_and(|ix| {
            let unit = &self.units[ix];
            unit.is_text() && unit.list.is_none() && !self.unit_is_fixed_embed(unit.id)
        });
        if continue_text {
            let ix = self.units.len() - 1;
            let len = self.units[ix].range.len();
            self.focus_unit(ix, len, window, cx);
            return;
        }
        self.append_paragraph(window, cx);
        if self.focused_unit().is_some_and(|ix| self.unit_is_fixed_embed(self.units[ix].id)) {
            self.exit_edit(cx);
            self.focus_handle.focus(window, cx);
        }
    }

    fn unit_is_fixed_embed(&self, id: BlockId) -> bool {
        self.unit_is_pdf_embed(id) || self.unit_is_image_embed(id)
    }

    fn unit_is_image_embed(&self, id: BlockId) -> bool {
        self.units.iter().find(|unit| unit.id == id).is_some_and(|unit| {
            preview::is_image_embed(self.doc.slice(unit.range.clone()).to_string().trim())
        })
    }

    fn unit_is_pdf_embed(&self, id: BlockId) -> bool {
        self.units.iter().find(|unit| unit.id == id).is_some_and(|unit| {
            aero_core::rich_content::pdf_embed(&self.doc.slice(unit.range.clone()).to_string()).is_some()
        })
    }

    // ---- 撤销 / 重做 ----

    fn on_undo(&mut self, _: &DocUndo, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(token) = self
            .doc
            .history_transaction(false)
            .filter(|token| crate::workspace::history::contains(self.workspace.id(), token, cx))
        {
            cx.emit(EditorEvent::HistoryRequested { token: token.into(), redo: false });
            return;
        }
        let operation = crate::diagnostics::Operation::new(
            "undo",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
                version: self.doc.version(),
                ..Default::default()
            },
        );
        if let Some(affected) = self.doc.undo() {
            if let Some(token) = self.doc.history_transaction(true)
                && self.io.pending_cuts.last().is_some_and(|pending| pending == token)
            {
                let token = token.to_owned();
                self.io.pending_cuts.pop();
                Self::forget_cut(&token, cx);
                self.io.strict_save = true;
            }
            operation.scope(|| self.after_history(affected, window, cx));
            operation.finish(crate::diagnostics::Outcome::Ok);
        } else {
            operation.finish(crate::diagnostics::Outcome::Noop);
        }
    }

    fn on_redo(&mut self, _: &DocRedo, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(token) = self
            .doc
            .history_transaction(true)
            .filter(|token| crate::workspace::history::contains(self.workspace.id(), token, cx))
        {
            cx.emit(EditorEvent::HistoryRequested { token: token.into(), redo: true });
            return;
        }
        let operation = crate::diagnostics::Operation::new(
            "redo",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
                version: self.doc.version(),
                ..Default::default()
            },
        );
        if let Some(affected) = self.doc.redo() {
            operation.scope(|| self.after_history(affected, window, cx));
            operation.finish(crate::diagnostics::Outcome::Ok);
        } else {
            operation.finish(crate::diagnostics::Outcome::Noop);
        }
    }

    /// 撤销 / 重做之后：光标放到受影响区间的末尾（编辑态下），像所有编辑器那样"跟着变化走"；
    /// 块选中态下改为选中受影响处的块（撤销一次块删除，被恢复的块就是选中的那块）。
    fn after_history(&mut self, affected: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.wiki = None;
        self.tag_menu = None;
        self.last_edit_at = None;
        let empty_attrs = self
            .focused
            .as_ref()
            .filter(|f| {
                let end =
                    f.id.and_then(|id| aero_core::properties::owned_range(&self.doc, id))
                        .map_or(f.range.end, |range| range.end);
                f.range.start <= affected.start && affected.start <= end
            })
            .and_then(|f| {
                f.empty_attrs.clone().or_else(|| {
                    f.id.and_then(|id| self.doc.blocks().find(id))
                        .filter(|b| matches!(b.kind, BlockKind::Paragraph | BlockKind::Heading { .. }))
                        .map(|b| b.attrs.clone())
                })
            });
        let was_editing = self.focused.take().is_some();
        let was_selecting = self.selection.is_some();
        self.after_doc_change(cx);
        if was_editing {
            self.focus_at(affected.end, None, window, cx);
            if self.focused.as_ref().is_some_and(|f| f.empty_attrs.is_none()) {
                self.inherit_empty_style(empty_attrs, cx);
            }
        } else if was_selecting {
            let ix = unit_at(&self.units, affected.start)
                .or_else(|| self.units.iter().position(|u| u.range.start >= affected.start))
                .unwrap_or(self.units.len().saturating_sub(1));
            self.select_blocks(ix, ix, window, cx);
        }
    }

    /// 单位变了（编辑、重载）之后让选区仍然落在合法下标上；没有单位就退出块选中态。
    fn clamp_selection(&mut self) {
        if let Some(sel) = self.selection.as_mut() {
            if self.units.is_empty() {
                self.selection = None;
            } else {
                let last = self.units.len() - 1;
                sel.anchor = sel.anchor.min(last);
                sel.head = sel.head.min(last);
            }
        }
    }

    // ---- 保存 ----

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.save_now(cx));
        }));
    }

    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        if !self.dirty || self.io.writing || self.io.suspended || self.io.pause_save || self.is_deleted() {
            return;
        }
        self.start_checked_write(io::MissingFile::Skip, cx);
    }

    fn start_write(&mut self, cx: &mut Context<Self>) {
        self.start_checked_write(io::MissingFile::Recreate, cx);
    }

    fn save_request(&self, missing_file: io::MissingFile) -> io::SaveRequest {
        io::SaveRequest {
            workspace: self.workspace.clone(),
            path: self.path.clone(),
            known: self.stamp,
            base: self.base.clone(),
            intent: if self.io.remove_after_save.is_some()
                || matches!(missing_file, io::MissingFile::Recreate)
            {
                io::SaveIntent::Snapshot
            } else {
                io::SaveIntent::Edit
            },
            conflict_base: self.conflict_path(),
            snapshot: self.doc.snapshot(),
            bom: self.doc.bom,
            ending: self.doc.line_ending,
            epoch: self.io.epoch,
            missing_file,
            pending_cut: self.pending_cut_snapshot(),
            strict: self.io.strict_save || self.io.pause_save || !self.io.pending_cuts.is_empty(),
        }
    }

    fn start_checked_write(&mut self, missing_file: io::MissingFile, cx: &mut Context<Self>) {
        if self.io.writing || self.io.suspended || self.io.pause_save {
            return;
        }
        let request = self.save_request(missing_file);
        let version = request.snapshot.version();
        let epoch = request.epoch;
        let operation = crate::diagnostics::Operation::new(
            "note_save",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &self.path),
                version,
                epoch: self.io.epoch,
                bytes: self.doc.len() as u64,
                ..Default::default()
            },
        );
        let expected_path = request.path.clone();
        self.io.checking = None;
        self.io.check_generation += 1;
        self.io.writing = true;
        self.save_state = SaveState::Saving;
        cx.emit(EditorEvent::Changed);
        let job = operation
            .scope(|| io::WriteJob::spawn(request.path.clone(), epoch, version, move || request.save()));
        self.io.pending = Some(job.clone());
        let write = cx.background_spawn(async move { job.wait() });
        cx.spawn(async move |this, cx| {
            let outcome = write.await;
            operation.stage("ui_apply", Default::default());
            let saved = outcome.result.is_ok();
            let _ = this.update(cx, |this, cx| {
                this.io.writing = false;
                this.io.pending = None;
                if this.io.epoch != epoch || this.path != expected_path {
                    operation.finish(crate::diagnostics::Outcome::Stale);
                    if this.save_state == SaveState::Saving {
                        this.save_state = if this.dirty { SaveState::Dirty } else { SaveState::Clean };
                    }
                    cx.emit(EditorEvent::Changed);
                    cx.notify();
                    return;
                }
                if let Some(copy) = outcome.conflict {
                    this.set_banner(Some(Banner::Conflict { copy: copy.clone() }), cx);
                    cx.emit(EditorEvent::PathsTouched(vec![copy]));
                }
                if outcome.protected_conflict {
                    this.set_banner(Some(Banner::ProtectedConflict), cx);
                }
                match outcome.result {
                    Ok(Some(saved)) => {
                        if saved.merge_base.is_some() {
                            this.rebase_saved(saved, operation.clone(), cx);
                            return;
                        }
                        this.stamp = saved.stamp;
                        this.base = saved.text;
                        this.doc.bom = saved.bom;
                        this.doc.line_ending = saved.ending;
                        this.update_local_link_names();
                        if this.doc.version() == version {
                            this.dirty = false;
                            this.io.strict_save = false;
                            if this.banner == Some(Banner::ProtectedConflict) {
                                this.set_banner(None, cx);
                            }
                            this.save_state = SaveState::Saved(Instant::now());
                            if let Some(copy) = this.io.remove_after_save.take() {
                                let file = this.workspace.fs_path(&copy);
                                cx.background_spawn(async move {
                                    if let Err(error) = std::fs::remove_file(file) {
                                        log::warn!("remove conflict copy: {error}");
                                    }
                                })
                                .detach();
                                cx.emit(EditorEvent::PathsTouched(vec![copy]));
                            }
                            cx.emit(EditorEvent::Saved(operation.clone()));
                        } else {
                            this.save_state = SaveState::Dirty;
                            this.schedule_save(cx);
                        }
                    }
                    Ok(None) => {
                        this.save_state = SaveState::Dirty;
                        this.mark_deleted(cx);
                    }
                    Err(message) => this.save_failed(message, cx),
                }
                cx.emit(EditorEvent::Changed);
                cx.notify();
            });
            operation.finish(if saved {
                crate::diagnostics::Outcome::Ok
            } else {
                crate::diagnostics::Outcome::Failed
            });
        })
        .detach();
    }

    /// Freeze disk activity while a rename transaction moves and rewrites files.
    pub(crate) fn suspend_io(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dirty {
            return false;
        }
        self.suspend_for_transaction(cx)
    }

    pub(crate) fn suspend_for_transaction(&mut self, cx: &mut Context<Self>) -> bool {
        if self.io.writing || self.io.suspended || self.has_pending_export() {
            return false;
        }
        self.save_task = None;
        self.io.checking = None;
        self.io.check_generation += 1;
        self.io.suspended = true;
        for presenter in self.presenters.values() {
            presenter.textarea.update(cx, |s, cx| s.set_disabled(true, cx));
        }
        true
    }

    pub(crate) fn resume_io(&mut self, cx: &mut Context<Self>) {
        self.io.pause_save = false;
        self.io.suspended = false;
        for presenter in self.presenters.values() {
            presenter.textarea.update(cx, |s, cx| s.set_disabled(false, cx));
        }
        self.check_external(cx);
        if self.dirty {
            self.schedule_save(cx);
        }
    }

    pub(crate) fn pause_transaction_saves(&mut self) {
        self.io.pause_save = true;
        self.save_task = None;
        self.io.checking = None;
        self.io.check_generation += 1;
    }

    pub(crate) fn protect_unsaved_transaction_state(&mut self) -> bool {
        let preserve = self.dirty || !self.io.pending_cuts.is_empty();
        self.io.strict_save |= preserve;
        preserve
    }

    fn pending_cut_snapshot(&self) -> Option<(Document, Vec<String>)> {
        (!self.io.pending_cuts.is_empty()).then(|| (self.doc.clone(), self.io.pending_cuts.clone()))
    }

    pub(crate) fn transaction_snapshot(&self) -> crate::workspace::files::NoteSnapshot {
        crate::workspace::files::NoteSnapshot {
            known: self.stamp,
            text: self.doc.snapshot(),
            bom: self.doc.bom,
            ending: self.doc.line_ending,
            pending_cut: self.pending_cut_snapshot(),
        }
    }

    pub(crate) fn finish_file_operation(
        &mut self,
        path: WorkspacePath,
        document: Result<(Document, FileStamp), WorkspaceError>,
        cx: &mut Context<Self>,
    ) {
        if self.path != path {
            self.set_path(path, cx);
        }
        match document {
            Ok((doc, stamp)) if stamp.hash != self.stamp.hash => self.install_document(doc, stamp, cx),
            Ok((_, stamp)) => self.stamp = stamp,
            Err(WorkspaceError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                self.mark_deleted(cx)
            }
            Err(error) => self.save_failed(format!("无法重载文件操作后的笔记：{error}"), cx),
        }
        self.resume_io(cx);
    }

    /// GPUI may drop its native-quit future without polling it. Both the latest
    /// snapshot and the accepted write are owned by an immediately started job.
    pub(crate) fn native_save_barrier(&mut self, cx: &mut Context<Self>) -> (io::SaveGuard, Task<()>) {
        self.save_task = None;
        self.io.checking = None;
        self.io.check_generation += 1;
        let request = self.save_request(io::MissingFile::Skip);
        let guard = request.finish(
            self.io.pending.clone(),
            self.dirty && !self.io.suspended && !self.is_deleted(),
            self.io.remove_after_save.take(),
        );
        let job = guard.job();
        let wait = cx.background_spawn(async move {
            let _ = job.wait();
        });
        (guard, wait)
    }

    pub fn has_pending_export(&self) -> bool {
        self.rich.export_in_progress() || self.imports.is_pending()
    }

    /// 同步落盘（切换笔记、退出前）。有外部修改时同样先留冲突副本，返回其路径。
    /// 文件已在外部被删时不写回（与 [`Self::save_now`] 一致），未保存内容随编辑器丢弃。
    #[cfg(test)]
    pub fn flush_sync(&mut self) -> Result<Option<WorkspacePath>, WorkspaceError> {
        if self.io.writing || self.io.suspended {
            return Err(WorkspaceError::Io {
                path: self.workspace.fs_path(&self.path),
                source: std::io::Error::other("正在保存，请稍后再试"),
            });
        }
        if self.has_pending_export() {
            return Err(WorkspaceError::Io {
                path: self.workspace.fs_path(&self.path),
                source: std::io::Error::other("正在导出图表，请完成后再试"),
            });
        }
        if !self.dirty || self.is_deleted() {
            return Ok(None);
        }
        self.save_task = None;
        if !self.io.pending_cuts.is_empty() || self.io.strict_save {
            let outcome = self.save_request(io::MissingFile::Skip).save();
            if let Some(saved) = outcome.result.map_err(|message| WorkspaceError::Io {
                path: self.workspace.fs_path(&self.path),
                source: std::io::Error::other(message),
            })? {
                self.stamp = saved.stamp;
                self.base = saved.text;
                self.dirty = false;
                self.save_state = SaveState::Saved(Instant::now());
            }
            return Ok(None);
        }
        let conflict = match self.disk_state()? {
            Disk::Changed(disk) => Some(self.backup_disk(&disk)?),
            Disk::Missing => {
                log::warn!("{}: deleted on disk; unsaved changes dropped", self.path.as_str());
                return Ok(None);
            }
            Disk::Unchanged => None,
        };
        let stamp = self.workspace.write_bytes(&self.path, &self.doc.to_bytes())?;
        self.stamp = stamp;
        self.base = self.doc.text().clone();
        self.dirty = false;
        self.save_state = SaveState::Saved(Instant::now());
        Ok(conflict)
    }

    // ---- 外部修改（方案 12：workspace 监听 + 2 s 轮询兜底 + 写前校验；不做三方合并） ----

    /// 磁盘文件相对编辑器所知指纹的状态：先比 mtime/size（不读内容），变了再比内容 hash。
    #[cfg(test)]
    fn disk_state(&mut self) -> Result<Disk, WorkspaceError> {
        let (state, stamp) = io::disk_state(&self.workspace, &self.path, self.stamp)?;
        if matches!(state, Disk::Unchanged) {
            self.stamp = stamp;
        }
        Ok(state)
    }

    /// 监听 / 轮询 / 窗口激活时调用：无未保存修改则重载，有则留冲突副本并立即落盘本地版本；
    /// 文件不见了进入"已删除"态，又出现了（比如从废纸篓放回）则解除。
    pub fn check_external(&mut self, cx: &mut Context<Self>) {
        if self.io.writing || self.io.suspended || self.io.pause_save || self.io.checking.is_some() {
            return;
        }
        let (workspace, path, stamp) = (self.workspace.clone(), self.path.clone(), self.stamp);
        let epoch = self.io.epoch;
        let version = self.doc.version();
        self.io.check_generation += 1;
        let generation = self.io.check_generation;
        self.io.checking = Some(cx.spawn(async move |this, cx| {
            let read_path = path.clone();
            let result = cx
                .background_spawn(async move {
                    let (state, stamp) = io::disk_state(&workspace, &read_path, stamp)?;
                    let document = match &state {
                        Disk::Changed(bytes) => Some(
                            Document::from_bytes(bytes)
                                .map_err(|_| WorkspaceError::Utf8 { path: workspace.fs_path(&read_path) }),
                        ),
                        _ => None,
                    };
                    Ok::<_, WorkspaceError>((state, stamp, document))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.io.epoch != epoch || this.path != path || this.io.check_generation != generation {
                    return;
                }
                this.io.checking = None;
                if this.io.writing || this.io.suspended {
                    return;
                }
                match result {
                    Ok((Disk::Missing, _, _)) => this.mark_deleted(cx),
                    Ok((Disk::Unchanged, stamp, _)) => {
                        this.stamp = stamp;
                        if this.is_deleted() {
                            this.set_banner(None, cx);
                            this.update_local_link_names();
                            if this.dirty {
                                this.schedule_save(cx);
                            }
                        }
                        if !this.dirty && matches!(this.save_state, SaveState::Failed(_)) {
                            this.save_state = SaveState::Clean;
                            cx.emit(EditorEvent::Changed);
                            cx.notify();
                        }
                    }
                    Ok((Disk::Changed(_), stamp, Some(document))) => {
                        if this.is_deleted() {
                            this.set_banner(None, cx);
                        }
                        if this.dirty || this.doc.version() != version {
                            this.save_now(cx);
                        } else if !this.io.pending_cuts.is_empty() {
                            this.set_banner(Some(Banner::ProtectedConflict), cx);
                            this.save_failed(format!("剪切来源已在磁盘上变化：{}", this.path), cx);
                        } else {
                            match document {
                                Ok(document) => {
                                    this.install_document(document, stamp, cx);
                                    this.set_banner(Some(Banner::Reloaded), cx);
                                }
                                Err(error) => this.save_failed(error.to_string(), cx),
                            }
                        }
                    }
                    Ok(_) => unreachable!(),
                    Err(error) => this.save_failed(format!("无法读取磁盘版本，已停止保存：{error}"), cx),
                }
            });
        }));
    }

    /// 用磁盘内容替换文档（undo 栈随之丢弃）。编辑态退回浏览态：旧的控件区间对新文本已无意义，
    /// 而这里拿不到 `Window` 去重新聚焦——无未保存修改时通常也没人正在打字。
    #[cfg(test)]
    fn reload(&mut self, disk: &[u8], stamp: FileStamp, cx: &mut Context<Self>) {
        let Ok(doc) = Document::from_bytes(disk) else {
            log::warn!("reload {}: not valid UTF-8, keeping in-memory version", self.path.as_str());
            return;
        };
        self.install_document(doc, stamp, cx);
    }

    fn install_document(&mut self, doc: Document, stamp: FileStamp, cx: &mut Context<Self>) {
        self.clear_text_selection(cx);
        self.text_drag_start = None;
        self.stop_text_drag();
        self.invalidate_pending_cuts(cx);
        self.io.strict_save = false;
        self.wiki = None;
        self.tag_menu = None;
        self.io.epoch += 1;
        self.io.check_generation += 1;
        self.io.checking = None;
        log::info!("reload {} (changed on disk)", self.path.as_str());
        self.cancel_link_preview(cx);
        self.focused = None;
        self.selected_node = None;
        self.text_drag_anchor = None;
        // 块 id 随新文档重排，旧的定位高亮会落到别的块上
        self.empty_slots.clear();
        self.highlight = None;
        self.highlight_task = None;
        self.base = doc.text().clone();
        self.doc = doc;
        crate::workspace::history::attach(self.workspace.id(), &self.path, &mut self.doc, cx);
        self.doc.track_edits();
        self.embeds.clear_content();
        self.update_local_link_names();
        self.stamp = stamp;
        self.refresh_units();
        self.refresh_embeds(cx);
        self.clamp_selection();
        self.preview.update(cx, |state, _| *state = preview::PreviewState::default());
        self.callout_folds.clear();
        self.dirty = false;
        self.save_task = None;
        self.last_edit_at = None;
        self.save_state = SaveState::Clean;
        self.publish_live(cx);
        cx.emit(EditorEvent::Reloaded);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    // ---- 横幅（10.2） ----

    #[cfg(test)]
    pub fn banner(&self) -> Option<&Banner> {
        self.banner.as_ref()
    }

    /// 文件已在外部被删除：不再自动保存，内容留在编辑器里。
    pub fn is_deleted(&self) -> bool {
        matches!(self.banner, Some(Banner::Deleted))
    }

    /// 专注模式那条 2 px 指示用：保存失败、磁盘冲突或笔记已在磁盘上被删。
    pub fn needs_attention(&self) -> bool {
        matches!(self.save_state(), SaveState::Failed(_)) || self.has_source_conflict() || self.is_deleted()
    }

    fn set_banner(&mut self, banner: Option<Banner>, cx: &mut Context<Self>) {
        let was_deleted = self.is_deleted();
        let conflict_changed = self.banner != banner
            && (self.has_source_conflict()
                || matches!(banner, Some(Banner::Conflict { .. } | Banner::ProtectedConflict)));
        self.banner_task = None;
        if matches!(banner, Some(Banner::Reloaded | Banner::Merged)) {
            let expected = banner.clone();
            self.banner_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RELOADED_BANNER).await;
                let _ = this.update(cx, |this, cx| {
                    if this.banner == expected {
                        this.banner = None;
                        cx.notify();
                    }
                });
            }));
        }
        self.banner = banner;
        if was_deleted != self.is_deleted() || conflict_changed {
            source_cache::invalidate(self.workspace.id(), std::slice::from_ref(&self.path));
            self.publish_live(cx);
        }
        cx.notify();
    }

    fn has_source_conflict(&self) -> bool {
        matches!(self.banner, Some(Banner::Conflict { .. } | Banner::ProtectedConflict))
    }

    fn mark_deleted(&mut self, cx: &mut Context<Self>) {
        if self.is_deleted() {
            return;
        }
        log::warn!("{}: deleted on disk", self.path.as_str());
        self.cancel_link_preview(cx);
        self.save_task = None;
        self.set_banner(Some(Banner::Deleted), cx);
        self.update_local_link_names();
        cx.emit(EditorEvent::Deleted);
        cx.emit(EditorEvent::Changed);
    }

    /// 横幅"保留我的"：副本留在 workspace 里，横幅消失。
    pub fn dismiss_banner(&mut self, cx: &mut Context<Self>) {
        self.set_banner(None, cx);
    }

    /// 横幅"使用磁盘版本"：把冲突副本的内容换进来并落盘到本笔记，副本删掉（内容已在这里，不会丢）。
    pub fn take_disk_version(&mut self, cx: &mut Context<Self>) {
        let banner = self.banner.clone();
        let (source, copy) = match &banner {
            Some(Banner::Conflict { copy }) => (copy.clone(), Some(copy.clone())),
            Some(Banner::ProtectedConflict) => (self.path.clone(), None),
            _ => return,
        };
        if self.io.writing || self.io.suspended || self.io.pause_save {
            return;
        }
        let (workspace, path) = (self.workspace.clone(), self.path.clone());
        let (epoch, version) = (self.io.epoch, self.doc.version());
        self.io.checking = None;
        self.io.check_generation += 1;
        let read_path = source.clone();
        let read = cx.background_spawn(async move { workspace.read(&read_path) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.io.epoch != epoch
                    || this.path != path
                    || this.io.writing
                    || this.io.suspended
                    || this.doc.version() != version
                    || this.banner != banner
                {
                    return;
                }
                match result {
                    Ok((doc, stamp)) => {
                        if let Some(copy) = copy {
                            this.install_document(doc, this.stamp, cx);
                            this.io.remove_after_save = Some(copy);
                            this.dirty = true;
                            this.save_state = SaveState::Dirty;
                            this.set_banner(None, cx);
                            this.save_now(cx);
                        } else {
                            this.install_document(doc, stamp, cx);
                            this.set_banner(Some(Banner::Reloaded), cx);
                        }
                    }
                    Err(error) => {
                        cx.emit(EditorEvent::SaveFailed(format!("无法读取磁盘版本 {source}：{error}")))
                    }
                }
            });
        })
        .detach();
    }

    /// 横幅"恢复"：把编辑器里的内容写回原路径。
    pub fn restore_deleted(&mut self, cx: &mut Context<Self>) {
        if self.io.suspended || !self.is_deleted() || self.save_state == SaveState::Saving {
            return;
        }
        self.set_banner(None, cx);
        self.save_task = None;
        self.dirty = true;
        self.start_write(cx);
    }

    /// 横幅"另存为…"：写到 workspace 内的另一条路径并改跟它。
    pub fn save_as(&mut self, path: WorkspacePath, cx: &mut Context<Self>) -> Result<(), WorkspaceError> {
        let operation = crate::diagnostics::Operation::new(
            "note_save_as",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&self.workspace, &path),
                version: self.doc.version(),
                bytes: self.doc.len() as u64,
                ..Default::default()
            },
        );
        if self.io.suspended
            || self.io.pause_save
            || self.io.writing
            || (self.io.strict_save && path == self.path)
            || (self.banner == Some(Banner::ProtectedConflict) && self.workspace.exists(&path))
        {
            return Err(WorkspaceError::Io {
                path: self.workspace.fs_path(&path),
                source: std::io::Error::other("请使用空闲的新路径另存编辑内容"),
            });
        }
        let projected = self
            .pending_cut_snapshot()
            .map(|(doc, tokens)| restore_pending_cuts(&doc, &tokens))
            .transpose()
            .map_err(|message| WorkspaceError::Io {
                path: self.workspace.fs_path(&path),
                source: std::io::Error::other(message),
            })?;
        let bytes = projected.as_ref().unwrap_or(&self.doc).to_bytes();
        let stamp = match operation.scope(|| {
            if self.banner == Some(Banner::ProtectedConflict) {
                self.workspace.create_bytes(&path, &bytes)
            } else {
                self.workspace.write_bytes(&path, &bytes)
            }
        }) {
            Ok(stamp) => stamp,
            Err(error) => {
                operation.finish(crate::diagnostics::Outcome::Failed);
                return Err(error);
            }
        };
        let old = std::mem::replace(&mut self.path, path.clone());
        if let Some(projected) = projected {
            self.install_document(projected, stamp, cx);
        }
        self.io.strict_save = false;
        self.stamp = stamp;
        self.base = self.doc.text().clone();
        self.dirty = false;
        self.save_task = None;
        self.save_state = SaveState::Saved(Instant::now());
        self.set_banner(None, cx);
        self.repath_link_preview(&old, cx);
        cx.emit(EditorEvent::PathsTouched(vec![old, path]));
        cx.emit(EditorEvent::Saved(operation.clone()));
        cx.emit(EditorEvent::Changed);
        operation.finish(crate::diagnostics::Outcome::Ok);
        Ok(())
    }

    /// "另存为…"的系统对话框：默认放在同目录，名字带 `-恢复`。
    fn prompt_save_as(&mut self, cx: &mut Context<Self>) {
        let dir = self.workspace.fs_path(&self.path);
        let dir = dir.parent().map(Path::to_path_buf).unwrap_or_else(|| self.workspace.root().to_path_buf());
        let suggested = format!("{}-恢复.md", self.path.stem());
        let root = self.workspace.root().to_path_buf();
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(target))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                let mut target = target;
                if target.extension().is_none() {
                    target.set_extension("md");
                }
                let result = WorkspacePath::from_fs(&root, &target)
                    .map_err(|_| format!("{} 不在当前 workspace 里", target.display()))
                    .and_then(|p| this.save_as(p, cx).map_err(|e| e.to_string()));
                if let Err(msg) = result {
                    cx.emit(EditorEvent::SaveFailed(format!("无法另存为：{msg}")));
                }
            });
        })
        .detach();
    }

    /// `<name>.conflict-<本地时间>.md`，与原文件同目录。
    fn conflict_path(&self) -> WorkspacePath {
        let time = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let name = format!("{}.conflict-{time}.md", self.path.stem());
        let parent = self.path.parent();
        let s = if parent.is_empty() { name } else { format!("{parent}/{name}") };
        WorkspacePath::new(&s).expect("conflict path derived from a valid note path")
    }

    /// 把磁盘版本另存为冲突副本，然后本地版本继续走正常保存（绝不静默覆盖外部修改）。
    #[cfg(test)]
    fn backup_disk(&self, disk: &[u8]) -> Result<WorkspacePath, WorkspaceError> {
        io::backup(&self.workspace, self.conflict_path(), disk)
    }

    fn save_failed(&mut self, msg: String, cx: &mut Context<Self>) {
        self.save_task = None;
        if self.save_state != SaveState::Failed(msg.clone()) {
            log::error!("{msg}");
            self.save_state = SaveState::Failed(msg.clone());
            cx.emit(EditorEvent::SaveFailed(msg));
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    // ---- 渲染 ----

    /// 文档顶部横幅（10.2）：一行说明 + 几个动作按钮。
    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let banner = self.banner.as_ref()?;
        let theme = cx.theme();
        let (color, text, actions): (Hsla, String, Vec<BannerAction>) = match banner {
            Banner::Reloaded => (
                theme.info,
                "此文件在外部被修改，已重新载入。".to_owned(),
                vec![("banner-ok", "好", Box::new(|this, _, cx| this.dismiss_banner(cx)))],
            ),
            Banner::Merged => (
                theme.info,
                "已自动合并外部修改，本地编辑与撤销历史已保留。".to_owned(),
                vec![("banner-ok", "好", Box::new(|this, _, cx| this.dismiss_banner(cx)))],
            ),
            Banner::Conflict { copy } => {
                let copy_open = copy.clone();
                (
                    theme.warning,
                    format!(
                        "此文件在外部被修改，且你有未保存的改动。磁盘版本已另存为 {}，当前内容已照常保存。",
                        copy.as_str()
                    ),
                    vec![
                        ("banner-keep", "保留我的", Box::new(|this, _, cx| this.dismiss_banner(cx))),
                        ("banner-disk", "使用磁盘版本", Box::new(|this, _, cx| this.take_disk_version(cx))),
                        (
                            "banner-open-copy",
                            "打开副本",
                            Box::new(move |_, _, cx| cx.emit(EditorEvent::OpenRequested(copy_open.clone()))),
                        ),
                    ],
                )
            }
            Banner::Deleted => (
                theme.danger,
                "此文件已在外部被删除。内容保留在这里，不会再自动保存。".to_owned(),
                vec![
                    ("banner-restore", "恢复", Box::new(|this, _, cx| this.restore_deleted(cx))),
                    ("banner-save-as", "另存为…", Box::new(|this, _, cx| this.prompt_save_as(cx))),
                    ("banner-close", "关闭", Box::new(|_, _, cx| cx.emit(EditorEvent::CloseRequested))),
                ],
            ),
            Banner::ProtectedConflict => (
                theme.warning,
                "发现外部修改。当前编辑内容保留在此，磁盘版本也已保留。".to_owned(),
                vec![
                    ("banner-save-as", "另存为…", Box::new(|this, _, cx| this.prompt_save_as(cx))),
                    ("banner-disk", "使用磁盘版本", Box::new(|this, _, cx| this.take_disk_version(cx))),
                ],
            ),
        };
        let buttons: Vec<AnyElement> = actions
            .into_iter()
            .map(|(id, label, action)| {
                Button::new(id)
                    .outline()
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| action(this, window, cx)))
                    .into_any_element()
            })
            .collect();
        Some(
            h_flex()
                .id("banner")
                .w_full()
                .mb_4()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .rounded(px(6.))
                .border_l(px(3.))
                .border_color(color)
                .bg(color.opacity(0.12))
                .text_size(px(13.))
                .line_height(relative(1.4))
                .child(div().flex_1().min_w_0().child(text))
                .child(h_flex().flex_none().gap_1().children(buttons))
                .into_any_element(),
        )
    }

    pub(crate) fn text_view_style(&self, cx: &App) -> TextViewStyle {
        let theme = cx.theme();
        let radius = theme.semantic_tokens().radius.md;
        let base = px(self.appearance.body_font_size);
        TextViewStyle::default()
            .with_foreground(theme.foreground)
            .with_muted_foreground(theme.muted_foreground)
            .with_link(theme.link)
            .with_selection(theme.selection)
            .with_code_background(theme.muted)
            .with_border(theme.border)
            .with_inline_code(HighlightStyle { background_color: Some(theme.accent), ..Default::default() })
            .with_code_block(StyleRefinement::default().rounded(radius))
            .with_paragraph_gap(rems(0.5))
            .with_heading(move |level| {
                let size = match level {
                    1 => base * 1.75,
                    2 => base * 1.4,
                    3 => base * 1.2,
                    _ => base,
                };
                StyleRefinement::default().text_size(size)
            })
            .with_dark(theme.mode.is_dark())
            .with_table(StyleRefinement {
                overflow: PointRefinement { x: Some(Overflow::Scroll), y: None },
                ..StyleRefinement::default().rounded(radius)
            })
            .with_table_head(
                StyleRefinement::default()
                    .bg(theme.table_head)
                    .text_color(theme.table_head_foreground)
                    .font_weight(FontWeight::SEMIBOLD),
            )
    }

    fn is_focused_block(&self, id: BlockId) -> bool {
        self.focused.as_ref().is_some_and(|f| f.id == Some(id))
    }

    /// 有块处于编辑态（源码文本框可见）。
    #[cfg(test)]
    pub fn is_editing(&self) -> bool {
        self.focused.is_some()
    }

    /// 块选区里"头"那一块（⇧↑↓ 动的那一端）。
    fn selection_head(&self) -> Option<BlockId> {
        if self.selected_node.is_some() {
            return self.selected_node;
        }
        let sel = self.selection?;
        self.units.get(sel.head).map(|u| u.id)
    }

    /// 这个块（作为编辑单位）在块选区里。
    pub(super) fn is_selected_block(&self, id: BlockId) -> bool {
        let Some(sel) = self.selection else { return false };
        self.unit_index(id).is_some_and(|ix| sel.contains(ix))
    }

    /// 块选中态的高亮：整块淡底色，与搜索定位的 `accent` 高亮区分。
    fn selected_style<E: Styled>(el: E, selection: Hsla) -> E {
        el.bg(selection).rounded(px(6.)).mx(px(-8.)).px(px(8.))
    }

    /// 块整体落在聚焦区间内但不是聚焦块（粘贴出多块时），渲染时跳过。
    fn is_covered(&self, range: &Range<usize>) -> bool {
        self.focused
            .as_ref()
            .is_some_and(|f| f.range.start <= range.start && range.end <= f.range.end && !f.range.is_empty())
    }

    fn render_textarea(&self, kind: Option<&BlockKind>, cx: &Context<Self>) -> AnyElement {
        let Some(f) = self.focused.as_ref() else { return div().into_any_element() };
        let theme = cx.theme();
        let mut el = div()
            .relative()
            .w_full()
            .child(highlight_ui::background(f.textarea.clone(), f.highlight.clone()))
            .child(Textarea::new(&f.textarea))
            .when(!self.conceal_focused(cx), |el| el.child(highlight_ui::faded_markers(f.textarea.clone())));
        match kind {
            Some(BlockKind::Heading { level }) => {
                // 和预览里的标题同一套字号、字重、下边距，点进去行高不变。
                el = el
                    .text_size(heading_size(*level, self.appearance.body_font_size))
                    .line_height(relative(BODY_LINE_HEIGHT))
                    .font_weight(if *level == 1 { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
                    .pb(rems(0.3));
            }
            Some(BlockKind::Paragraph) => {
                el = el.text_size(px(self.appearance.body_font_size)).line_height(relative(BODY_LINE_HEIGHT));
            }
            Some(BlockKind::CodeFence { .. } | BlockKind::CodeBlock) => {
                // 和预览代码块同一套：等宽字号、四周 p_3、行高跟正文。
                el = el
                    .font_family(theme.mono_font_family.clone())
                    .text_size(theme.mono_font_size)
                    .line_height(relative(BODY_LINE_HEIGHT))
                    .bg(theme.muted)
                    .rounded(theme.semantic_tokens().radius.md)
                    .p_3();
            }
            Some(k) if is_monospace(k) => {
                el = el
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(13.))
                    .line_height(relative(1.6))
                    .bg(theme.muted)
                    .rounded(px(6.))
                    .px_3()
                    .py_2();
            }
            _ => {}
        }
        if let Some(attrs) = &f.empty_attrs {
            el = Self::painted(el, crate::colors::of(attrs, cx));
            let width = f32::from(self.scroll.bounds().size.width).min(self.appearance.column_width);
            let indent = (f32::from(aero_core::properties::indent(attrs)) * 24.).min((width - 160.).max(0.));
            el = el.pl(px(indent));
        }
        if self.slash.is_some() {
            el = el.child(self.render_slash_menu(cx));
        }
        if self.wiki.is_some() {
            el = el.child(self.render_wiki_menu(cx));
        }
        if self.tag_menu.is_some() {
            el = el.child(self.render_tag_menu(cx));
        }
        el.into_any_element()
    }

    /// `/` 菜单浮层：锚在光标下一行，越出窗口时贴边。
    fn render_slash_menu(&self, cx: &Context<Self>) -> AnyElement {
        let (Some(menu), Some(f)) = (self.slash.as_ref(), self.focused.as_ref()) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let ta = f.textarea.read(cx);
        let position = match ta.cursor_layout() {
            Some((bounds, line_height)) => bounds.origin + point(px(0.), line_height + px(4.)),
            None => {
                let b = ta.input_bounds();
                b.origin + point(px(0.), b.size.height + px(4.))
            }
        };
        let dark = theme.mode.is_dark();
        let rows: Vec<AnyElement> = menu
            .matches
            .iter()
            .enumerate()
            .map(|(i, &hit)| {
                // 颜色候选（7.7）用真实颜色画的 `A` 代替快捷键提示
                let (label, hint, sample): (SharedString, SharedString, Option<AnyElement>) = match hit {
                    slash::Match::Item(ix) => {
                        (slash::ITEMS[ix].label.into(), slash::ITEMS[ix].hint.into(), None)
                    }
                    slash::Match::Color(ix) => (
                        color_menu::full_name(ix).into(),
                        "".into(),
                        Some(Self::color_swatch(ix, dark, cx).into_any_element()),
                    ),
                };
                let active = i == menu.selected;
                let reason = match hit {
                    slash::Match::Item(ix) => match slash::ITEMS[ix].action {
                        SlashAction::Convert(target) => {
                            unit_at(&self.units, menu.block_start).and_then(|ix| {
                                ops::conversion_reason(
                                    &self.doc,
                                    ops::conversion_target(&self.doc, &self.units[ix], target),
                                    target,
                                )
                            })
                        }
                        _ => None,
                    },
                    _ => None,
                };
                h_flex()
                    .id(("slash-item", i))
                    .w_full()
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .rounded(px(4.))
                    .items_center()
                    .opacity(if reason.is_some() { 0.4 } else { 1. })
                    .when_some(reason, |el, reason| {
                        el.tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(reason).build(window, cx)
                        })
                    })
                    .when(active, |el| el.bg(theme.list_active))
                    .hover(|el| el.bg(theme.list_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.slash_confirm(Some(i), window, cx);
                        }),
                    )
                    .children(sample)
                    .child(div().flex_1().min_w_0().text_size(px(13.)).child(label))
                    .child(
                        div().flex_none().text_size(px(11.)).text_color(theme.muted_foreground).child(hint),
                    )
                    .into_any_element()
            })
            .collect();
        deferred(
            anchored().position(position).snap_to_window_with_margin(px(8.)).child(
                v_flex()
                    .id("slash-menu")
                    .occlude()
                    .w(px(240.))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p_1()
                    .gap(px(1.))
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(8.))
                    .shadow_lg()
                    .children(rows),
            ),
        )
        .into_any_element()
    }

    fn render_blocks(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_viewport(cx)
    }

    /// 块颜色作用于整块及其子块（6.3.10）：背景在最外层那个块上铺一次，文字色往下传，
    /// `inherited` 就是祖先块的文字色，本块自己的属性优先。
    fn render_block(
        &self,
        b: &Block,
        depth: usize,
        inherited: Option<Hsla>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let attrs = self.preview_attrs(b.id, &b.attrs);
        let paint = crate::colors::of(&attrs, cx).inherit(inherited);
        let rendered = match &b.kind {
            BlockKind::Marker => None,
            BlockKind::List { ordered, start } => {
                let items: Vec<&Block> =
                    b.children.iter().filter(|c| matches!(c.kind, BlockKind::ListItem { .. })).collect();
                let els: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let number = ordered.then_some(*start + i as u32);
                        self.render_list_item(item, number, depth, None, cx)
                    })
                    .collect();
                let body =
                    Self::painted(v_flex().w_full().gap(px(4.)).children(els), paint).into_any_element();
                Some(self.with_gutter(b.id, depth, body, cx))
            }
            // 列表项自己的颜色由 `render_list_item` 画：它要把标记列也包进背景里
            BlockKind::ListItem { .. } => Some(self.render_list_item(b, None, depth, inherited, cx)),
            kind if aero_core::containers::is_editable(kind) => {
                let mut pending: Vec<_> = self
                    .empty_slots
                    .iter()
                    .filter(|slot| self.available_empty_slot(slot))
                    .map(|slot| slot.range.start)
                    .chain(self.focused.as_ref().filter(|f| f.id.is_none()).map(|f| f.range.start))
                    .filter(|&offset| empty_slots::in_container_gap(&self.doc, b, offset))
                    .collect();
                pending.sort_unstable();
                pending.dedup();
                let mut pending = pending.into_iter().peekable();
                let mut els = Vec::new();
                for child in &b.children {
                    let start = self.doc.range_of(child).start;
                    while let Some(offset) = pending.next_if(|offset| *offset <= start) {
                        els.push(self.render_empty_slot(offset, cx));
                    }
                    if let Some(body) = self.render_block(child, depth + 1, None, cx) {
                        els.push(body);
                    }
                }
                for offset in pending {
                    els.push(self.render_empty_slot(offset, cx));
                }
                if els.is_empty() {
                    let key = presenter::Key::unit(b.id);
                    if let Some(text) = self.render_presenter(key, cx) {
                        els.push(text);
                    }
                }
                let border = aero_core::colors::Slot::Border
                    .color_of(&attrs)
                    .and_then(|value| {
                        crate::colors::token(
                            aero_core::colors::Slot::Border,
                            value,
                            cx.theme().mode.is_dark(),
                        )
                    })
                    .unwrap_or(cx.theme().border);
                let background = paint.background.unwrap_or_else(|| {
                    if matches!(kind, BlockKind::Directive { .. }) {
                        cx.theme().muted
                    } else {
                        gpui_kit::transparent_black()
                    }
                });
                let body = v_flex()
                    .w_full()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(8.))
                    .border_1()
                    .border_color(border)
                    .rounded(px(6.))
                    .bg(background)
                    .when(self.selected_node == Some(b.id), |el| el.bg(cx.theme().selection))
                    .children(els)
                    .into_any_element();
                Some(self.with_gutter(b.id, depth, body, cx))
            }
            k if units::is_atomic(k) => self.render_unit(b, depth, paint, cx),
            _ => {
                let els: Vec<AnyElement> =
                    b.children.iter().filter_map(|c| self.render_block(c, depth, None, cx)).collect();
                Some(Self::painted(v_flex().w_full().gap(px(8.)).children(els), paint).into_any_element())
            }
        };
        let indent = f32::from(aero_core::properties::indent(&attrs)) * 24.;
        let width = f32::from(self.scroll.bounds().size.width).min(self.appearance.column_width);
        let indent = indent.min((width - 160.).max(0.));
        rendered.map(|body| {
            if indent > 0. { div().w_full().pl(px(indent)).child(body).into_any_element() } else { body }
        })
    }

    /// 块颜色的画法（7.7）：背景铺满块矩形、左右各多 8 px；子块继承同一段文字色。
    fn painted<E: Styled>(mut el: E, paint: Paint) -> E {
        if let Some(bg) = paint.background {
            el = el.bg(bg).rounded(px(6.)).mx(px(-8.)).px(px(8.));
        }
        if let Some(color) = paint.text {
            el = el.text_color(color);
        }
        el
    }

    fn render_list_item(
        &self,
        item: &Block,
        number: Option<u32>,
        depth: usize,
        inherited: Option<Hsla>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let paint = crate::colors::of(&self.preview_attrs(item.id, &item.attrs), cx).inherit(inherited);
        let (muted, selection) = (cx.theme().muted_foreground, cx.theme().selection);
        let content: Vec<&Block> = item.children.iter().filter(|c| c.kind != BlockKind::Marker).collect();
        let task = match item.kind {
            BlockKind::ListItem { task } => task,
            _ => None,
        };
        let marker: AnyElement = match (task, number) {
            (Some(checked), _) => self.render_task_checkbox(item.id, checked, cx),
            (None, Some(n)) => div().text_color(muted).child(format!("{n}.")).into_any_element(),
            (None, None) => div()
                .text_color(muted)
                .child(match depth % 3 {
                    0 => "•",
                    1 => "◦",
                    _ => "▪",
                })
                .into_any_element(),
        };

        let body: AnyElement = if content.is_empty() {
            let id = item.id;
            let key = presenter::Key::unit(id);

            if let Some(text) = self.render_presenter(key, cx) {
                self.unit_frame(id, false, Paint::default(), text, cx)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.focus_presenter_near(key, event.position, window, cx);
                        }),
                    )
                    .into_any_element()
            } else if self.is_focused_block(id) {
                self.render_textarea(None, cx)
            } else {
                let selected = self.is_selected_block(id);
                div()
                    .id(("empty-item", id.0))
                    .debug_selector(|| format!("unit-{}", id.0))
                    .w_full()
                    .h(px(self.appearance.body_font_size * BODY_LINE_HEIGHT))
                    .cursor_text()
                    .when(selected, |el| Self::selected_style(el, selection))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| this.focus_block(id, window, cx)),
                    )
                    .into_any_element()
            }
        } else {
            let els: Vec<AnyElement> = content
                .iter()
                .filter_map(|c| {
                    self.render_block(
                        c,
                        depth + 1,
                        matches!(c.kind, BlockKind::Paragraph | BlockKind::Heading { .. })
                            .then_some(paint.text)
                            .flatten(),
                        cx,
                    )
                })
                .collect();
            v_flex().w_full().gap(px(4.)).children(els).into_any_element()
        };

        let body = Self::painted(h_flex().w_full().items_start().gap(px(4.)), paint)
            .child(
                div()
                    .flex_none()
                    .w(px(24.))
                    .h(px(self.appearance.body_font_size * BODY_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(marker),
            )
            .child(div().flex_1().min_w_0().child(body))
            .into_any_element();
        self.with_gutter(item.id, depth, body, cx)
    }

    /// 任务的方框：点一下在 `[ ]` 和 `[x]` 之间切换，不进编辑态，也不挪动任何文字。
    fn render_task_checkbox(&self, item: BlockId, checked: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (primary, border, fg) =
            (theme.primary, theme.muted_foreground.opacity(0.7), theme.primary_foreground);
        div()
            .id(("task", item.0))
            .debug_selector(move || format!("task-{}", item.0))
            .size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .cursor_pointer()
            .map(|el| if checked { el.bg(primary).border_color(primary) } else { el.border_color(border) })
            .hover(move |el| if checked { el } else { el.border_color(primary) })
            .when(checked, |el| {
                el.child(
                    gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Check)
                        .size(px(12.))
                        .text_color(fg),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_task(item, cx)))
            .into_any_element()
    }

    /// 勾选 / 取消勾选一个任务：只改 `[ ]` 里那一个字符，长度不变，编辑中的光标也不用挪。
    pub(super) fn toggle_task(&mut self, item: BlockId, cx: &mut Context<Self>) {
        self.ensure_current_parse();
        let Some(block) = self.doc.blocks().find(item) else { return };
        let range = self.doc.range_of(block);
        let src = self.doc.slice(range.clone()).to_string();
        let Some(edit) = ops::toggle_task(&src, range.start) else { return };
        if let Err(err) = self.doc.edit(edit) {
            log::error!("edit rejected: {err}");
            return;
        }
        self.last_edit_at = None;
        self.after_doc_change(cx);
    }

    /// Stable operation space is shared by the type label and six-dot handle.
    /// 行向左伸出 gutter 的宽度（嵌套列表再加上标记列），按钮画在伸出去的那段里：
    /// 鼠标从块移到按钮上仍在同一个悬停组内；列表整体另外占用外侧一列。
    fn with_gutter(&self, id: BlockId, depth: usize, content: AnyElement, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let reach = self.gutter_reaches.get(&id).copied().unwrap_or(px(GUTTER + LIST_INDENT * depth as f32));
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        let active = self.block_menu.as_ref().map(|menu| menu.block).or(self.hovered_block) == Some(id);
        let button = |name: &'static str, glyph: &'static str, title: &'static str| {
            div()
                .id((name, id.0))
                .debug_selector(move || format!("{name}-{}", id.0))
                .flex_none()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .text_size(px(14.))
                .text_color(muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .when(!active, |el| el.invisible())
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(title).build(window, cx)
                })
                .child(glyph)
        };
        let editor = cx.entity();
        let outer = self.doc.blocks().find(id).is_some_and(|b| {
            matches!(b.kind, BlockKind::List { .. } | BlockKind::ListItem { .. })
                || aero_core::containers::is_editable(&b.kind)
        });
        let list = self.doc.blocks().find(id).is_some_and(|b| matches!(b.kind, BlockKind::List { .. }));
        let handle = button("gutter-handle", "⠿", "点击打开块菜单，拖动重排")
            .on_drag(
                block_menu::BlockDrag { id, revision: self.doc.version() },
                move |drag, _, window, cx| {
                    let cursor = window.mouse_position();
                    editor.update(cx, |this, _| this.preview_block_drag(cursor));
                    let text = editor.read(cx).block_preview_text(drag.id);
                    cx.new(|_| block_menu::BlockDragGhost::new(text))
                },
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if cx.has_active_drag() || this.dragging_block {
                    return;
                }
                cx.stop_propagation();
                if outer {
                    this.select_node(id, window, cx);
                }
                this.open_block_menu(id, window.mouse_position(), window, cx);
            }));
        let kind = self
            .doc
            .blocks()
            .find(id)
            .map(|b| match &b.kind {
                BlockKind::Heading { level } => format!("H{level}"),
                BlockKind::Paragraph => "T".into(),
                BlockKind::List { .. } | BlockKind::ListItem { .. } => "≡".into(),
                BlockKind::BlockQuote => "❯".into(),
                BlockKind::CodeFence { .. } => "{}".into(),
                BlockKind::Directive { .. } => "▣".into(),
                _ => "◇".into(),
            })
            .unwrap_or_else(|| "T".into());
        let plus = button("gutter-plus", "", "块类型；点击打开块菜单").child(kind).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if outer {
                    this.select_node(id, window, cx);
                }
                this.open_block_menu(id, window.mouse_position(), window, cx);
            }),
        );
        h_flex()
            .on_children_prepainted({
                let this = cx.weak_entity();
                move |bounds, _, cx| {
                    if let Some(bounds) = bounds.last().copied() {
                        let _ = this.update(cx, |editor, _| editor.remember_unit_bounds(id, bounds));
                    }
                }
            })
            .id(("block-row", id.0))
            .debug_selector(move || format!("row-{}", id.0))
            .w_full()
            .items_start()
            .relative()
            .when(active, |el| el.bg(hover.opacity(0.3)))
            .when(!outer, |el| el.ml(-reach).pl(reach))
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                // Nested rows extend into the same gutter. Crossing from an
                // ancestor's body to its handle must keep that ancestor active.
                if this
                    .hovered_block
                    .is_some_and(|active| active != id && this.in_block_handle(active, event.position))
                {
                    cx.stop_propagation();
                    return;
                }
                // Negative margins only bridge an active target to its handle.
                // They must not claim a parent's border or list marker column.
                if !this
                    .unit_bounds
                    .iter()
                    .any(|(block, bounds)| *block == id && bounds.contains(&event.position))
                {
                    return;
                }
                cx.stop_propagation();
                if this.hovered_block != Some(id) && this.block_menu.is_none() {
                    this.hovered_block = Some(id);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |this, hovered, window, cx| {
                if !hovered
                    && this.hovered_block == Some(id)
                    && !this.in_block_operation_area(id, window.mouse_position())
                {
                    this.hovered_block = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.select_block_by_id(id, window, cx);
                    this.open_block_menu(id, event.position, window, cx);
                }),
            )
            .child(
                h_flex()
                    .absolute()
                    .left(if outer { -reach } else { px(0.) })
                    .top(px(4.))
                    // The extra 24pt already reserved at the editor edge fits
                    // a vertical pair for the whole list, beside the item rail.
                    .w(px(if list { 20. } else { GUTTER }))
                    .when(list, |el| el.flex_col())
                    .gap(px(4.))
                    .opacity(if active { 1. } else { 0. })
                    // The transparent rail itself remains a hover target;
                    // hidden buttons cannot intercept clicks or start drags.
                    .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        cx.stop_propagation();
                        if this.hovered_block.is_some_and(|active| {
                            active != id && this.in_block_handle(active, event.position)
                        }) {
                            return;
                        }
                        if this.hovered_block != Some(id) && this.block_menu.is_none() {
                            this.hovered_block = Some(id);
                            cx.notify();
                        }
                    }))
                    .child(handle)
                    .child(plus),
            )
            .child(
                div()
                    .debug_selector(move || format!("block-body-{}", id.0))
                    .flex_1()
                    .min_w_0()
                    .child(content),
            )
            .into_any_element()
    }

    fn render_callout_child(&self, owner: BlockId, block: &Block, cx: &mut Context<Self>) -> AnyElement {
        let key = presenter::Key { id: owner, part: presenter::Part::Nested(block.id) };
        match &block.kind {
            BlockKind::List { ordered, start } => {
                let rows: Vec<_> = block
                    .children
                    .iter()
                    .filter(|item| matches!(item.kind, BlockKind::ListItem { .. }))
                    .enumerate()
                    .map(|(index, item)| {
                        let marker =
                            if *ordered { format!("{}.", start + index as u32) } else { "•".into() };
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .child(div().flex_none().child(marker))
                            .child(
                                v_flex().flex_1().min_w_0().gap_2().children(
                                    item.children
                                        .iter()
                                        .filter(|b| b.kind != BlockKind::Marker)
                                        .map(|b| self.render_callout_child(owner, b, cx)),
                                ),
                            )
                            .into_any_element()
                    })
                    .collect();
                v_flex().w_full().gap_2().children(rows).into_any_element()
            }
            BlockKind::CodeFence { .. } if self.presenters.contains_key(&key) => div()
                .w_full()
                .p_3()
                .bg(cx.theme().muted)
                .font_family(cx.theme().mono_font_family.clone())
                .children(self.render_presenter(key, cx))
                .into_any_element(),
            BlockKind::Table => {
                let source = self.doc.slice(self.doc.content_range(block)).to_string();
                let prefix = aero_core::containers::continuation(&self.doc, block.id);
                let rows = table::parse_prefixed(&source, &prefix)
                    .map(|grid| {
                        grid.data_rows()
                            .enumerate()
                            .map(|(row, cells)| {
                                let cols: Vec<_> = cells
                                    .iter()
                                    .enumerate()
                                    .map(|(column, _)| {
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .p_2()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .children(self.render_presenter(
                                                presenter::Key {
                                                    id: owner,
                                                    part: presenter::Part::NestedCell(block.id, row, column),
                                                },
                                                cx,
                                            ))
                                            .into_any_element()
                                    })
                                    .collect();
                                h_flex().w_full().items_stretch().children(cols).into_any_element()
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                v_flex().w_full().children(rows).into_any_element()
            }
            BlockKind::Paragraph | BlockKind::Heading { .. } if self.presenters.contains_key(&key) => {
                div().w_full().children(self.render_presenter(key, cx)).into_any_element()
            }
            BlockKind::Callout { kind, title: name, fold } => {
                let (label, _, color) = preview::appearance(kind, cx);
                let name = name.as_deref().unwrap_or(label).to_owned();
                let title = presenter::Key { id: owner, part: presenter::Part::NestedTitle(block.id) };
                let open = self.highlight == Some(owner) || self.callout_open(block.id, *fold);
                let id = block.id;
                let fold = *fold;
                let selector = name.clone();
                let body_name = name.clone();
                v_flex()
                    .w_full()
                    .p_2()
                    .gap_2()
                    .border_l_2()
                    .border_color(color)
                    .child(
                        h_flex()
                            .w_full()
                            .child(
                                div()
                                    .debug_selector(move || format!("callout-title-{selector}"))
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        self.render_presenter(title, cx)
                                            .unwrap_or_else(|| div().child(label).into_any_element()),
                                    ),
                            )
                            .when(fold != aero_core::Fold::None, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!("nested-fold:{}", id.0)))
                                        .ghost()
                                        .xsmall()
                                        .debug_selector(move || format!("callout-toggle-{name}"))
                                        .label(if open { "−" } else { "+" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_callout(id, fold, cx);
                                        })),
                                )
                            }),
                    )
                    .when(open, |el| {
                        el.child(
                            v_flex()
                                .w_full()
                                .gap_2()
                                .debug_selector(move || format!("callout-body-{body_name}"))
                                .children(
                                    block
                                        .children
                                        .iter()
                                        .filter(|b| b.kind != BlockKind::Marker)
                                        .map(|b| self.render_callout_child(owner, b, cx)),
                                ),
                        )
                    })
                    .into_any_element()
            }
            kind if kind.is_container() => v_flex()
                .w_full()
                .gap_2()
                .children(
                    block
                        .children
                        .iter()
                        .filter(|b| b.kind != BlockKind::Marker)
                        .map(|b| self.render_callout_child(owner, b, cx)),
                )
                .into_any_element(),
            _ => {
                let source = aero_core::containers::local_source(&self.doc, block.id).unwrap_or_default();
                preview::markdown(
                    SharedString::from(format!("callout-rich:{}:{}", owner.0, block.id.0)),
                    source.into(),
                    self.text_view_style(cx),
                    preview::PreviewContext {
                        state: self.preview.clone(),
                        editor: cx.entity(),
                        block: owner,
                        reveal: self.reveal_generation,
                        origin: None,
                    },
                )
                .into_any_element()
            }
        }
    }

    fn render_callout_block(&self, block: &Block, cx: &mut Context<Self>) -> AnyElement {
        let range = self.doc.content_range(block);
        let src = self.doc.slice(range.clone()).to_string();
        let Some(parts) = callout_edit_parts(&src) else {
            return self.render_textarea(Some(&block.kind), cx);
        };
        let (label, icon, color) = preview::appearance(&parts.kind, cx);
        let foreground = cx.theme().foreground;
        let id = block.id;
        let body_abs = range.start + parts.body.start..range.start + parts.body.end;
        let title_key = presenter::Key { id, part: presenter::Part::CalloutTitle };
        let body_key = presenter::Key { id, part: presenter::Part::CalloutBody };
        let editing_body = self.focused.as_ref().is_some_and(|f| f.id == Some(id) && f.range == body_abs);
        let foldable = parts.fold != aero_core::Fold::None;
        let revealing = self.highlight == Some(id);
        let open = !foldable || editing_body || revealing || self.callout_open(id, parts.fold);
        let line = px(self.appearance.body_font_size * BODY_LINE_HEIGHT);
        let title_text = src[parts.title.clone()].trim().to_owned();
        let name = SharedString::from(if title_text.is_empty() { label.to_owned() } else { title_text });
        let title_el =
            self.render_presenter(title_key, cx).unwrap_or_else(|| div().child(label).into_any_element());
        let body_el: Option<AnyElement> = if !open || (parts.body.is_empty() && !editing_body) {
            None
        } else if let Some(text) = self.render_presenter(body_key, cx) {
            Some(text)
        } else if editing_body {
            Some(self.render_textarea(None, cx))
        } else if self.presenters.keys().any(|key| {
            key.id == id
                && matches!(
                    key.part,
                    presenter::Part::Nested(..)
                        | presenter::Part::NestedCell(..)
                        | presenter::Part::NestedTitle(..)
                )
        }) {
            Some(
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(
                        block
                            .children
                            .iter()
                            .filter(|b| b.kind != BlockKind::Marker)
                            .map(|child| self.render_callout_child(id, child, cx)),
                    )
                    .into_any_element(),
            )
        } else {
            // 正文里有列表、代码这类结构：浏览时照常渲染，点进去编辑这一段源码
            let body_click = body_abs.clone();
            Some(
                div()
                    .id(SharedString::from(format!("callout-body-hit-{}", id.0)))
                    .w_full()
                    .cursor_text()
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.is_right_click() {
                            return;
                        }
                        cx.stop_propagation();
                        this.focus_range(body_click.clone(), Some(id), true, 0, window, cx);
                    }))
                    .child(preview::markdown(
                        SharedString::from(format!("callout-body-{}", id.0)),
                        self.navigation_markdown(&parts.body_text, None).into(),
                        self.text_view_style(cx),
                        preview::PreviewContext {
                            state: self.preview.clone(),
                            editor: cx.entity(),
                            block: id,
                            reveal: if revealing { self.reveal_generation } else { 0 },
                            origin: None,
                        },
                    ))
                    .into_any_element(),
            )
        };
        let toggle = foldable.then(|| {
            let (name, selector) = (name.clone(), name.clone());
            div()
                .debug_selector(move || format!("callout-toggle-{selector}"))
                .flex_none()
                .h(line)
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                })
                .child(
                    Button::new(SharedString::from(format!("callout-fold-{}", id.0)))
                        .ghost()
                        .xsmall()
                        .icon(
                            gpui_kit::component::Icon::new(if open {
                                gpui_kit::assets::IconName::ChevronDown
                            } else {
                                gpui_kit::assets::IconName::ChevronRight
                            })
                            .text_color(color),
                        )
                        .tooltip(if open { "折叠" } else { "展开" })
                        .accessibility_label(format!("{} {name}", if open { "折叠" } else { "展开" }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_callout(id, parts.fold, cx);
                        })),
                )
        });
        v_flex()
            .id(SharedString::from(format!("callout-{}", id.0)))
            .debug_selector(move || format!("callout-{}", id.0))
            .w_full()
            .gap_1()
            .px_3()
            .py_2()
            .rounded(px(6.))
            .border_l_3()
            .border_color(color)
            .bg(color.opacity(0.08))
            .text_color(foreground)
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_2()
                    .text_color(color)
                    .child(
                        div()
                            .flex_none()
                            .h(line)
                            .flex()
                            .items_center()
                            .child(gpui_kit::component::Icon::new(icon).size(px(18.))),
                    )
                    .child({
                        let name = name.clone();
                        div()
                            .debug_selector(move || format!("callout-title-{name}"))
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title_el)
                    })
                    .children(toggle),
            )
            .children(body_el.map(|body| {
                div().debug_selector(move || format!("callout-body-{name}")).w_full().min_w_0().child(body)
            }))
            .into_any_element()
    }

    /// 可折叠的 callout 现在是否展开。折叠状态不写回源码。
    fn callout_open(&self, id: BlockId, fold: aero_core::Fold) -> bool {
        self.callout_folds.get(&id).copied().unwrap_or(fold != aero_core::Fold::Collapsed)
    }

    fn toggle_callout(&mut self, id: BlockId, fold: aero_core::Fold, cx: &mut Context<Self>) {
        let open = self.callout_open(id, fold);
        self.callout_folds.insert(id, !open);
        cx.notify();
    }

    /// 一个编辑单位：聚焦则画控件，否则渲染。
    fn render_unit(
        &self,
        b: &Block,
        depth: usize,
        paint: Paint,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let range = self.doc.content_range(b);
        if let Some(el) = self.render_presented_unit(b, depth, paint, cx) {
            return Some(el);
        }
        if self.is_focused_block(b.id) && !self.focused.as_ref().is_some_and(|focused| focused.math_popup) {
            if matches!(b.kind, BlockKind::Callout { .. })
                && self.hides_markers(cx)
                && !self.block_shows_source(b.id)
            {
                return Some(self.with_gutter(b.id, depth, self.render_callout_block(b, cx), cx));
            }
            // 和未聚焦时同一套外框，点进去文字位置不变。
            let textarea = self.render_textarea(Some(&b.kind), cx);
            let textarea = if matches!(b.kind, BlockKind::BlockQuote)
                && self.hides_markers(cx)
                && !self.block_shows_source(b.id)
            {
                let theme = cx.theme();
                div()
                    .w_full()
                    .text_color(theme.muted_foreground)
                    .border_l_3()
                    .border_color(theme.border)
                    .px_4()
                    .child(textarea)
                    .into_any_element()
            } else {
                textarea
            };
            // 源码态也保持块颜色：属性列表本身是尾部标记，文本框里看不到它。
            // 标题上方的空隙和预览一样留着，否则点进去下面的块会往上跳。
            let textarea = Self::painted(
                div().w_full().when(matches!(b.kind, BlockKind::Heading { .. }), |el| el.pt_2()),
                paint,
            )
            .child(textarea);
            // 公式块在源码下面保留实时预览，改完立刻重排
            let body = if matches!(b.kind, BlockKind::MathBlock) {
                let source = self.doc.slice(range).to_string();
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(textarea)
                    .child(self.render_math_block(&source, cx))
                    .into_any_element()
            } else if aero_core::rich_content::mermaid_source(&self.doc.slice(range.clone()).to_string())
                .is_some()
            {
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(textarea)
                    .child(self.render_diagram_preview(b.id, cx))
                    .into_any_element()
            } else {
                textarea.into_any_element()
            };
            return Some(self.with_gutter(b.id, depth, body, cx));
        }
        if self.is_covered(&range) && !self.is_focused_block(b.id) {
            return None;
        }
        let theme = cx.theme().clone();
        let text: SharedString = aero_core::containers::local_source(&self.doc, b.id)
            .unwrap_or_else(|| self.doc.slice(range).to_string())
            .into();
        let id = b.id;
        // 用 click 而不是 mouse down 进编辑态：预览里的链接在 mouse up 时才触发并 stop_propagation，
        // 若 mouse down 就把块换成文本框，链接的 mouse up 落不到 TextView 上，点 wikilink 只会进编辑态。
        let focus = cx.listener(move |this: &mut Self, ev: &ClickEvent, window, cx| {
            if ev.is_right_click() {
                return;
            }
            // 图片和 PDF 点在画面外的空白上也不进源码：视图和尺寸与预览保持一致。
            if this.unit_is_pdf_embed(id) {
                cx.stop_propagation();
                this.select_block_by_id(id, window, cx);
                return;
            }
            if this.keeps_rendered_image(id, cx) {
                cx.stop_propagation();
                this.select_image(id, 0, window, cx);
                return;
            }
            this.focus_block_at(id, ev.position(), window, cx)
        });

        let body: AnyElement = match &b.kind {
            BlockKind::CodeFence { .. } if aero_core::rich_content::mermaid_source(&text).is_some() => {
                self.render_diagram(&text, id, aero_core::containers::ancestors(&self.doc, id).is_empty(), cx)
            }
            BlockKind::Paragraph if aero_core::rich_content::pdf_embed(&text).is_some() => {
                self.render_pdf(&text, id, Some(&self.path), true, cx)
            }
            BlockKind::ThematicBreak => div().w_full().h(px(1.)).my_3().bg(theme.border).into_any_element(),
            BlockKind::MathBlock => self.render_math_block(&text, cx),
            BlockKind::FrontMatter | BlockKind::HtmlBlock | BlockKind::Raw => div()
                .w_full()
                .font_family(theme.mono_font_family.clone())
                .text_size(px(13.))
                .line_height(relative(1.6))
                .text_color(theme.muted_foreground)
                .bg(theme.muted)
                .rounded(px(6.))
                .px_3()
                .py_2()
                .child(text)
                .into_any_element(),
            _ => {
                let text = if text.is_empty() { SharedString::from("\u{200b}") } else { text };
                // wikilink 在预览里渲染成标准 Markdown 链接（aero://note/…），点击经 on_link_click 回编辑器
                let rendered: SharedString = self.navigation_markdown(&text, None).into();
                // TextView 的解析状态按元素 id 缓存；带上编辑器实体 id，切换笔记后不会复用上一篇的状态
                let view_id = SharedString::from(format!("blk-{}-{}", cx.entity_id(), id.0));
                let reveal = if self.highlight == Some(id) { self.reveal_generation } else { 0 };
                // TextView 自带正文色，块颜色要写进它的样式，容器上的 text_color 进不去
                let style = self.text_view_style(cx);
                let style = match paint.text {
                    Some(color) => style.with_foreground(color),
                    None => style,
                };
                preview::markdown(
                    view_id,
                    rendered,
                    style,
                    preview::PreviewContext {
                        state: self.preview.clone(),
                        editor: cx.entity(),
                        block: id,
                        reveal,
                        origin: None,
                    },
                )
                .into_any_element()
            }
        };
        let is_heading = matches!(b.kind, BlockKind::Heading { .. });
        let unit = self.unit_frame(id, is_heading, paint, body, cx).on_click(focus).into_any_element();
        Some(self.with_gutter(id, depth, unit, cx))
    }

    /// 编辑单位的外框：块颜色、定位高亮、块选中底色，以及定位 / 颜色菜单要的矩形。
    fn unit_frame(
        &self,
        id: BlockId,
        is_heading: bool,
        paint: Paint,
        body: AnyElement,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let highlighted = self.highlight == Some(id);
        let selected = self.is_selected_block(id);
        let find_hit = self.find.as_ref().is_some_and(|find| find.hits(id));
        let background = if highlighted {
            Some(theme.accent)
        } else if selected {
            Some(theme.selection)
        } else if find_hit {
            Some(theme.list_hover)
        } else {
            paint.background
        };
        // 定位中的块：多套一层拿子元素布局（`on_children_prepainted` 只在无状态 div 上有）
        let body: AnyElement = if self.reveal == Some(id) {
            div().w_full().on_children_prepainted(self.reveal_listener(id, cx)).child(body).into_any_element()
        } else {
            body
        };
        // 选区头这一块每帧记下自己的矩形：块选中态里颜色菜单要贴在它下面
        let body: AnyElement = if self.selection_head() == Some(id) {
            let cell = self.head_bounds.clone();
            div()
                .w_full()
                .on_children_prepainted(move |bounds, _, _| cell.set(bounds.first().copied()))
                .child(body)
                .into_any_element()
        } else {
            body
        };
        div()
            .id(("unit", id.0))
            .debug_selector(|| format!("unit-{}", id.0))
            .relative()
            .w_full()
            .min_h(px(self.appearance.body_font_size * BODY_LINE_HEIGHT))
            .when(is_heading, |el| el.pt_2())
            .cursor_text()
            .when_some(paint.text, |el, color| el.text_color(color))
            // 背景向两侧延伸，但不能用 padding 挤窄自适应内容。
            .when_some(background, |el, color| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-8.))
                        .right(px(-8.))
                        .rounded(px(6.))
                        .bg(color),
                )
            })
            .child(body)
    }

    /// 段落、标题、引用：浏览与编辑是同一个控件，外框也是同一个。
    fn render_presented_unit(
        &self,
        b: &Block,
        depth: usize,
        paint: Paint,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.hides_markers(cx) || self.block_shows_source(b.id) {
            return None;
        }
        let has = |part| self.presenters.contains_key(&presenter::Key { id: b.id, part });
        let body = match &b.kind {
            BlockKind::Table if has(presenter::Part::Cell(0, 0)) => {
                let table = self.render_table_block(b, cx);
                self.unit_frame(b.id, false, paint, table, cx).into_any_element()
            }
            BlockKind::Callout { .. } if has(presenter::Part::CalloutTitle) => {
                let callout = self.render_callout_block(b, cx);
                self.unit_frame(b.id, false, paint, callout, cx).into_any_element()
            }
            BlockKind::CodeFence { .. } => {
                let key = presenter::Key::unit(b.id);
                let text = self.render_presenter(key, cx)?;
                let theme = cx.theme();
                let code = div()
                    .w_full()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(theme.mono_font_size)
                    .line_height(relative(BODY_LINE_HEIGHT))
                    .bg(theme.muted)
                    .rounded(theme.semantic_tokens().radius.md)
                    .p_3()
                    .child(text);
                self.unit_frame(b.id, false, paint, code.into_any_element(), cx)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.focus_presenter_near(key, event.position, window, cx);
                        }),
                    )
                    .into_any_element()
            }
            BlockKind::Paragraph | BlockKind::Heading { .. } | BlockKind::BlockQuote => {
                let key = presenter::Key::unit(b.id);
                let text = self.render_presenter(key, cx)?;
                let theme = cx.theme();
                let inner = match &b.kind {
                    BlockKind::Heading { level } => div()
                        .w_full()
                        .text_size(heading_size(*level, self.appearance.body_font_size))
                        .line_height(relative(BODY_LINE_HEIGHT))
                        .font_weight(if *level == 1 { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
                        .pb(rems(0.3))
                        .child(text),
                    BlockKind::BlockQuote => div()
                        .w_full()
                        .text_color(theme.muted_foreground)
                        .border_l_3()
                        .border_color(theme.border)
                        .px_4()
                        .child(text),
                    _ => div().w_full().child(text),
                };
                let is_heading = matches!(b.kind, BlockKind::Heading { .. });
                self.unit_frame(b.id, is_heading, paint, inner.into_any_element(), cx)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.focus_presenter_near(key, event.position, window, cx);
                        }),
                    )
                    .into_any_element()
            }
            _ => return None,
        };
        Some(self.with_gutter(b.id, depth, body, cx))
    }
}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window = Some(window.window_handle());
        crate::colors::apply_text_selection(cx);
        self.sync_navigation();
        self.unit_bounds.clear();
        if self.dragging_block && !cx.has_active_drag() {
            self.dragging_block = false;
            self.block_drop = None;
        }
        // 在编辑区外松手收不到 drop，按拖动结束处理
        if self.table_resize.is_some() && !cx.has_active_drag() {
            self.finish_table_resize(cx);
        }
        if self.image_resize.is_some() && !cx.has_active_drag() {
            self.finish_image_resize(window, cx);
        }
        self.validate_link_preview_scroll(cx);
        self.refresh_fragment_marks(cx);
        self.prepare_viewport(window);
        self.sync_presenters(window, cx);
        self.sync_diagram_preview(false, cx);
        self.rich.pdf_readers.borrow_mut().retain(|id, _| {
            self.doc.blocks().roots.iter().any(|block| {
                block.id == *id
                    && block.kind == BlockKind::Paragraph
                    && aero_core::rich_content::pdf_embed(
                        &self.doc.slice(self.doc.content_range(block)).to_string(),
                    )
                    .is_some()
            })
        });
        self.scale = window.scale_factor();
        let (foreground, muted) = (cx.theme().foreground, cx.theme().muted_foreground);
        let blocks = self.render_blocks(cx);
        let empty = self.units.is_empty() && self.focused.is_none();

        let body = div()
            .id("editor")
            .debug_selector(|| "editor".into())
            .key_context("Editor")
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(id) = this.hovered_block
                    && !this.in_block_operation_area(id, event.position)
                {
                    this.hovered_block = None;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered, _, cx| {
                if !hovered && this.hovered_block.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.io.suspended {
                    cx.stop_propagation();
                } else if event.keystroke.modifiers == Modifiers::default()
                    && let Some(selection) = this.text_selection
                    && matches!(event.keystroke.key.as_str(), "left" | "right" | "up" | "down")
                {
                    let range = selection.range();
                    let start = matches!(event.keystroke.key.as_str(), "left" | "up");
                    this.clear_text_selection(cx);
                    this.focus_at(if start { range.start } else { range.end }, None, window, cx);
                    cx.stop_propagation();
                }
            }))
            .track_focus(&self.focus_handle)
            // 菜单面板由 occlude 排除，菜单自身的 outside handler 负责关闭。
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.clear_navigation(cx);
                this.clear_text_selection(cx);
                this.stop_text_drag();
                this.text_drag_anchor = (event.button == MouseButton::Left && !event.modifiers.alt)
                    .then(|| this.unit_under_pointer(event.position))
                    .flatten();
                this.text_drag_start =
                    this.text_drag_anchor.and_then(|_| this.text_position_at(event.position, cx));
            }))
            .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.close_block_menu(cx);
            }))
            .on_action(cx.listener(Self::on_block_up))
            .on_action(cx.listener(Self::on_block_down))
            .on_action(cx.listener(Self::on_split_block))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_backspace))
            .capture_action(
                cx.listener(|this, _: &Backspace, window, cx| this.capture_deletion(false, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &Delete, window, cx| this.capture_deletion(true, window, cx)),
            )
            .capture_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_convert_block))
            .on_action(cx.listener(Self::on_menu_confirm))
            .on_action(cx.listener(Self::on_list_outdent))
            .on_action(cx.listener(Self::on_link_alias))
            .on_action(cx.listener(Self::on_edit_link))
            .on_action(cx.listener(Self::on_open_character_palette))
            .on_action(cx.listener(Self::on_open_find))
            .on_action(cx.listener(Self::on_open_heading_jump))
            .on_action(cx.listener(Self::on_open_find_replace))
            .on_action(cx.listener(Self::on_close_find))
            .on_action(cx.listener(Self::on_find_next))
            .on_action(cx.listener(Self::on_find_prev))
            .on_action(cx.listener(Self::on_format_inline))
            .on_action(cx.listener(Self::on_apply_last_color))
            .on_action(cx.listener(Self::on_open_color_menu))
            .on_action(cx.listener(Self::on_escape))
            .on_action(cx.listener(Self::on_blur_editor))
            .on_action(cx.listener(Self::on_select_up))
            .on_action(cx.listener(Self::on_select_down))
            .on_action(cx.listener(Self::on_extend_up))
            .on_action(cx.listener(Self::on_extend_down))
            .on_action(cx.listener(Self::on_edit_selected))
            .on_action(cx.listener(Self::on_pdf_previous))
            .on_action(cx.listener(Self::on_pdf_next))
            .on_action(cx.listener(Self::on_open_pdf))
            .on_action(cx.listener(Self::on_delete_selected))
            .on_action(cx.listener(Self::on_copy_selected))
            .on_action(cx.listener(Self::on_cut_selected))
            .on_action(cx.listener(Self::on_paste_attachment))
            .on_action(cx.listener(Self::on_paste_plain_text))
            .capture_action(cx.listener(|this, _: &gpui_kit::base::input::Paste, window, cx| {
                this.capture_html_paste(window, cx);
            }))
            .on_drop(cx.listener(|this, paths: &gpui_kit::ExternalPaths, window, cx| {
                this.drop_external_files(paths, window, cx);
            }))
            .on_drop(cx.listener(|this, drag: &crate::file_tree::TreeDrag, window, cx| {
                this.drop_tree_note(drag, window, cx);
            }))
            .can_drop(|value, _, _| {
                value.downcast_ref::<gpui_kit::ExternalPaths>().is_some()
                    || value.downcast_ref::<crate::file_tree::TreeDrag>().is_some_and(|drag| !drag.directory)
                    || value.downcast_ref::<block_menu::BlockDrag>().is_some()
                    || value.downcast_ref::<table::TableResize>().is_some()
                    || value.downcast_ref::<images_ui::ImageResizeDrag>().is_some()
            })
            .on_drop(cx.listener(|this, _: &table::TableResize, _, cx| this.finish_table_resize(cx)))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<table::TableResize>, _, cx| {
                this.track_table_resize(event.event.position.x, cx);
            }))
            .on_drop(cx.listener(|this, _: &images_ui::ImageResizeDrag, window, cx| {
                this.finish_image_resize(window, cx);
            }))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<images_ui::ImageResizeDrag>, _, cx| {
                this.track_image_resize(event.event.position.x, cx);
            }))
            .on_drop(cx.listener(|this, drag: &block_menu::BlockDrag, window, cx| {
                this.finish_block_drag(drag, window, cx);
            }))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<block_menu::BlockDrag>, _, cx| {
                this.track_block_drag(event.event.position, cx);
            }))
            .drag_over::<gpui_kit::ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().list_active))
            .drag_over::<crate::file_tree::TreeDrag>(|style, drag, _, cx| {
                if drag.directory { style } else { style.bg(cx.theme().list_active) }
            })
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .overflow_y_scroll()
            // 横向滑动留给宽表格自己滚，不折算成正文的上下滚动
            .restrict_scroll_to_axis()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|this, _, _, cx| {
                let facts = crate::diagnostics::Facts {
                    doc_id: crate::diagnostics::document_id(&this.workspace, &this.path),
                    version: this.doc.version(),
                    ..Default::default()
                };
                crate::diagnostics::measure("editor_scroll", facts, || {
                    this.cancel_link_preview(cx);
                    this.clear_navigation(cx);
                    this.toolbar_scrolled(cx);
                });
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.preview_modifiers(event.modifiers, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.stop_text_drag();
                    this.show_toolbar_now(cx);
                }),
            )
            .child(
                // 左内边距多留 gutter 的宽度：块行向左伸出去画 `⠿ +`，正文仍是设置的列宽
                v_flex()
                    .id("editor-body-column")
                    .debug_selector(|| "editor-body-column".into())
                    .w_full()
                    .max_w(px(self.appearance.column_width + GUTTER + 24. + GUTTER + 24.))
                    .mx_auto()
                    .pl(px(24. + GUTTER))
                    .pr_6()
                    .pt_10()
                    .text_size(px(self.appearance.body_font_size))
                    .line_height(relative(BODY_LINE_HEIGHT))
                    .when_some(self.appearance.body_font_family.clone(), |el, family| el.font_family(family))
                    .text_color(foreground)
                    .children(self.render_banner(cx))
                    .child(blocks)
                    .when(empty, |el| el.child(div().text_color(muted).child("点击这里开始写，或按 ⏎")))
                    .child(
                        div()
                            .id("editor-tail")
                            .debug_selector(|| "editor-tail".into())
                            .w_full()
                            .min_h(px(if self.backlinks.is_some() { 48. } else { 240. }))
                            .flex_1()
                            .cursor_text()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| this.on_click_tail(window, cx)),
                            ),
                    )
                    .children(self.render_references()),
            )
            // Track the viewport, not the absolute overlay's layout bounds:
            // children of this scroll container move with the document.
            .child(div().absolute().inset_0().child(Scrollbar::vertical(&self.scroll)))
            .children(self.render_link_preview(window, cx))
            .children(self.render_toolbar(cx))
            .children(self.render_block_menu(cx))
            .child({
                let editor = cx.weak_entity();
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let track = editor.clone();
                        let release = editor.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase.capture()
                                && event.button == MouseButton::Left
                                && let Some(editor) = release.upgrade()
                            {
                                editor.update(cx, |this, _| this.stop_text_drag());
                            }
                        });
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase.capture()
                                && let Some(editor) = track.upgrade()
                                && editor.read(cx).text_drag_anchor.is_some()
                            {
                                editor.update(cx, |editor, cx| editor.track_text_drag(event, window, cx));
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
            })
            .when(
                self.selection.is_some() || self.selected_node.is_some() || self.text_selection.is_some(),
                |el| el.child(self.selected_input(cx)),
            )
            .children(self.render_sync_picker(cx))
            .children(self.render_heading_jump(cx))
            .children(self.render_block_drop_line(cx))
            .children(self.render_math_editor(cx))
            // 颜色菜单画在编辑器根上：块选中态没有控件可挂，位置由 `color_menu_position` 给
            .children(self.color_menu.is_some().then(|| self.render_color_menu(cx)))
            .children(self.render_image_viewer(window, cx));
        let pinned = self.navigation_pinned();
        v_flex()
            .relative()
            .size_full()
            .children(self.render_find_bar(cx))
            .children(self.render_properties(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(body)
                    .when(pinned, |el| el.child(self.pinned_outline(cx)))
                    .when(!pinned, |el| el.children(self.render_navigation(window, cx)))
                    .children(self.render_navigation_preview(window, cx)),
            )
    }
}

/// 标题比对用的键：去行内标记与 wikilink 括号、压掉多余空白、小写。
fn heading_key(text: &str) -> String {
    let plain = aero_core::index::plain_text(text, &BlockKind::Paragraph);
    plain.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

struct CalloutEdit {
    kind: aero_core::CalloutKind,
    fold: aero_core::Fold,
    title: Range<usize>,
    body: Range<usize>,
    body_text: String,
    /// 正文只有段落，按文字画；有列表、代码、表格时仍用源码编辑
    simple_body: bool,
}

fn callout_edit_parts(src: &str) -> Option<CalloutEdit> {
    let header_end = src.find('\n').unwrap_or(src.len());
    let header = &src[..header_end];
    let (kind, fold, _, _) = aero_core::parse::callout_header(header)?;
    let close = header.find(']')?;
    let mut title_at = close + 1;
    let bytes = header.as_bytes();
    if matches!(bytes.get(title_at), Some(b'-' | b'+')) {
        title_at += 1;
    }
    while bytes.get(title_at) == Some(&b' ') {
        title_at += 1;
    }
    let body = if header_end < src.len() { header_end + 1..src.len() } else { src.len()..src.len() };
    let body_src = src.get(body.clone()).unwrap_or("");
    let body_text = body_src.lines().map(strip_quote_marker).collect::<Vec<_>>().join("\n");
    let simple_body = body_src.lines().all(|line| {
        line.trim_start().starts_with('>') && presenter::simple_body_line(strip_quote_marker(line))
    });
    Some(CalloutEdit { kind, fold, title: title_at..header_end, body, body_text, simple_body })
}

fn strip_quote_marker(line: &str) -> &str {
    line.trim_start()
        .strip_prefix('>')
        .map(|rest| rest.strip_prefix([' ', '\t']).unwrap_or(rest))
        .unwrap_or(line)
}

fn heading_size(level: u8, base: f32) -> Pixels {
    px(base
        * match level {
            1 => 1.75,
            2 => 1.4,
            3 => 1.2,
            _ => 1.0,
        })
}

fn is_monospace(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::CodeFence { .. }
            | BlockKind::CodeBlock
            | BlockKind::MathBlock
            | BlockKind::Table
            | BlockKind::HtmlBlock
            | BlockKind::Raw
            | BlockKind::FrontMatter
    )
}

fn clamp_to_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
