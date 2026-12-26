//! 主窗口：标题栏 + 三栏 + 状态栏（`ui_design.md` 第 2 节）、首次运行页（第 11 节）。右侧面板先空着。
//!
//! WorkspaceView 持有当前 workspace、文件树与各标签页的编辑器，并处理应用级动作（打开 / 新建 workspace、新建笔记、
//! 折叠面板、保存）。编辑器与文件树之间不直接通信，都经由这里转发。
//! 标签页见 `tabs`，标题栏、三栏布局与分割线、路径行见 `chrome`。

mod chrome;
mod export;
pub(crate) mod files;
pub(crate) mod history;
#[cfg(test)]
mod layout_tests;
mod mcp_review;
mod nav_history;
mod tabs;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use aero_core::{Workspace, WorkspacePath};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::QuickOpen as QuickOpen_;
use crate::actions::*;
use crate::backlinks::{BacklinksView, ReferenceOpened};
use crate::branding;
use crate::editor::{Editor, EditorEvent, SaveState};
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::paths::{LinkPreviewMode, PersistedState, display_path};
use crate::quick_open::{QuickOpen, QuickOpenEvent};
use crate::search::{Phase, SearchService};
use crate::search_view::{SearchView, SearchViewEvent};
use crate::tags_view::{TagsView, TagsViewEvent};
use crate::watch::{Batch, WatchEvent, WorkspaceWatcher};
use chrome::{PANEL_DEFAULT, SIDEBAR_DEFAULT, SplitDrag};
use nav_history::{Entry, NavHistory};
use tabs::{OpenIn, Tab};

/// 一个已打开的 workspace 及其视图。
struct WorkspaceSession {
    workspace: Arc<Workspace>,
    tree: Entity<FileTree>,
    /// 标签页，从左到右；至少有一页（可能是空白的「新标签页」）
    tabs: Vec<Tab>,
    active: usize,
    panes: Option<tabs::EditorPanes>,
    /// 最近关闭的笔记，最新的在后（⌘⇧T 依次重开）
    closed: Vec<WorkspacePath>,
    /// 全文索引（后台）；状态栏显示进度，搜索视图查询它
    search: Entity<SearchService>,
    semantic: Entity<crate::semantic::SemanticService>,
    search_view: Entity<SearchView>,
    tags_view: Entity<TagsView>,
    backlinks: Entity<BacklinksView>,
    shared_backlinks: Entity<BacklinksView>,
    /// 重内容渲染服务（9.9）：图片等按需渲染，缓存落在应用数据目录
    images: Entity<crate::render::RenderService>,
    /// workspace 目录的文件监听；起不来时编辑器退回轮询、索引只在启动时对齐
    _watcher: Entity<WorkspaceWatcher>,
    /// 本次会话里打开过的笔记，最近的在前（快速打开的"最近优先"）
    recent: Vec<WorkspacePath>,
    _subscriptions: Vec<Subscription>,
}

/// 左侧栏当前视图（`ui_design.md` 2.1：文件 / 搜索 / 标签）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarTab {
    Files,
    Search,
    Tags,
}

pub struct WorkspaceView {
    /// 应用数据目录：状态文件、索引缓存与默认示例 Workspace 都在这里
    data_dir: PathBuf,
    state: PersistedState,
    open: Option<WorkspaceSession>,
    /// ⌘P 弹层
    quick_open: Option<(Entity<QuickOpen>, Subscription)>,
    picker_focus: Option<FocusHandle>,
    recent_commands: Vec<&'static str>,
    sidebar_tab: SidebarTab,
    rename_pending: bool,
    rename_changes: Batch,
    pending_operation: Option<QueuedOperation>,
    operation_queue: std::collections::VecDeque<QueuedOperation>,
    session_closing: bool,
    io_task: Option<Task<()>>,
    file_guard: Option<files::Guard>,
    file_control: Option<Arc<files::Control>>,
    sidebar_visible: bool,
    panel_visible: bool,
    mcp_review: mcp_review::Inbox,
    /// 两侧拖出来的宽度；实际画多宽还看窗口宽度（`chrome::column_widths`）
    sidebar_width: Pixels,
    panel_width: Pixels,
    /// 侧栏底部 Workspace 切换器的弹出菜单；记着点开的位置
    workspace_menu: Option<Point<Pixels>>,
    /// 专注模式（`ui_design.md` 2.2）：只留正文与一条保存 / 冲突指示，不记进 `state.toml`
    focus_mode: bool,
    /// 正在按浏览历史后退 / 前进：这一趟不再入栈（3.3）
    restoring_history: bool,
    /// 正在拖的分割线
    split: Option<SplitDrag>,
    /// 后台算附件引用计数（`refresh_attachment_references`）；算的时候又来请求就置 `references_again`
    references_task: Option<Task<()>>,
    references_again: bool,
    next_tab_id: u64,
    tab_scroll: ScrollHandle,
    pane_views: std::collections::HashMap<u64, tabs::PaneView>,
    pane_owners: std::collections::HashMap<u64, u64>,
    /// 标签页上的重命名 / 修改标题输入框
    tab_name_edit: Option<tabs::TabNameEdit>,
    /// 上次交给系统的窗口标题（窗口菜单、调度中心里显示）
    window_title: String,
    focus_handle: FocusHandle,
    /// 首次运行页上的错误（打开失败等）
    error: Option<String>,
    _quit_subscription: Subscription,
    _activation_subscription: Subscription,
}

enum PendingOperation {
    File(files::Operation),
    OpenWorkspace(PathBuf),
    CloseWorkspace,
    CloseWindow,
    Quit,
    Rename { old: WorkspacePath, target: WorkspacePath, title: Option<String> },
}

struct QueuedOperation {
    operation: PendingOperation,
    diagnostic: crate::diagnostics::Operation,
}

/// A validated rename and the paths the open editors must follow when it finishes.
struct PreparedRename {
    plan: aero_core::rename::RenamePlan,
    old: WorkspacePath,
    target: WorkspacePath,
    directory: bool,
    description: String,
}

impl PendingOperation {
    fn name(&self) -> &'static str {
        match self {
            Self::File(operation) => operation.name(),
            Self::OpenWorkspace(_) => "workspace_switch",
            Self::CloseWorkspace => "workspace_close",
            Self::CloseWindow => "window_close",
            Self::Quit => "app_quit",
            Self::Rename { .. } => "rename",
        }
    }
}

/// 预览里点 wikilink 后的动作：打开已存在的笔记，或提示同名候选，或失败原因。不创建笔记。
enum LinkAction {
    Open { path: WorkspacePath, fragment: Option<String> },
    Ambiguous { target: String, candidates: Vec<WorkspacePath> },
    Failed(String),
}

impl WorkspaceView {
    pub fn new(
        initial_workspace: Option<PathBuf>,
        data_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        files::register_view(cx);
        let state = PersistedState::load(&data_dir);
        let workspace = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            workspace
                .update(cx, |this, cx| {
                    if this.open.is_none() && !this.session_busy() {
                        return true;
                    }
                    this.request_operation(PendingOperation::CloseWindow, window, cx);
                    false
                })
                .unwrap_or(true)
        });
        let quit = cx.on_app_quit(|this, cx| this.shutdown_on_quit(cx));
        // 从别的程序切回来时立刻看一眼磁盘（方案 12）；平时靠编辑器自己的轮询
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !this.session_busy()
                && window.is_window_active()
                && let Some(open) = this.open.as_ref()
            {
                for editor in open.editors().cloned().collect::<Vec<_>>() {
                    editor.update(cx, |e, cx| e.check_external(cx));
                }
            }
        });
        let preview = state.link_preview;
        crate::editor::set_preview_mode(preview, cx);
        crate::editor::set_focus_shows_source(state.focus_shows_source, cx);
        crate::appearance::set_appearance(Self::appearance_of(&state), cx);
        crate::appearance::apply_theme(state.theme, Some(window), cx);
        crate::actions::apply_keybindings(&state.keybindings, cx);
        crate::actions::sync_menus(
            crate::actions::MenuState {
                preview,
                focus_shows_source: state.focus_shows_source,
                note_source: false,
            },
            cx,
        );
        let mut this = WorkspaceView {
            data_dir,
            open: None,
            quick_open: None,
            picker_focus: None,
            recent_commands: Vec::new(),
            sidebar_tab: SidebarTab::Files,
            rename_pending: false,
            rename_changes: Batch::default(),
            pending_operation: None,
            operation_queue: Default::default(),
            session_closing: false,
            io_task: None,
            file_guard: None,
            file_control: None,
            sidebar_visible: state.sidebar_visible.unwrap_or(true),
            panel_visible: state.panel_visible.unwrap_or(true),
            mcp_review: Default::default(),
            sidebar_width: px(state.sidebar_width.unwrap_or(SIDEBAR_DEFAULT)),
            panel_width: px(state.panel_width.unwrap_or(PANEL_DEFAULT)),
            workspace_menu: None,
            focus_mode: false,
            restoring_history: false,
            split: None,
            references_task: None,
            references_again: false,
            next_tab_id: 0,
            tab_scroll: ScrollHandle::new(),
            pane_views: std::collections::HashMap::new(),
            pane_owners: std::collections::HashMap::new(),
            tab_name_edit: None,
            window_title: String::new(),
            state,
            focus_handle: cx.focus_handle(),
            error: None,
            _quit_subscription: quit,
            _activation_subscription: activation,
        };
        this.focus_handle.focus(window, cx);

        // 显式路径优先；否则恢复最近打开且还在的 Workspace（11 节）。都没有就停在 Workspace 选择页，示例 Workspace 由用户自己选。
        match initial_workspace {
            Some(root) => this.open_workspace(&root, window, cx),
            None => {
                if let Some(root) = this.state.recent_workspaces.iter().find(|p| p.is_dir()).cloned() {
                    this.open_recent(root, window, cx);
                }
            }
        }
        this.poll_mcp_status(cx);
        this
    }

    // ---- workspace ----

    fn open_workspace(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let operation = crate::diagnostics::Operation::new("workspace_open", Default::default());
        let _scope = operation.enter();
        if self.open.is_some() {
            // Validate first: an unusable destination must not destroy the current session.
            if let Err(error) = Workspace::open(root) {
                operation.finish(crate::diagnostics::Outcome::Failed);
                window.push_notification(
                    Notification::error(format!("无法打开 {}：{error}", display_path(root))),
                    cx,
                );
                return;
            }
            self.request_operation(PendingOperation::OpenWorkspace(root.to_owned()), window, cx);
            operation.finish(crate::diagnostics::Outcome::Noop);
            return;
        }
        match Workspace::open(root) {
            Ok(workspace) => {
                if files::busy(workspace.id(), cx) {
                    window.push_notification(
                        Notification::warning("此 Workspace 正在完成文件操作，请稍后打开。"),
                        cx,
                    );
                    operation.finish(crate::diagnostics::Outcome::Cancelled);
                    return;
                }
                let journal = self.data_dir.join("transactions").join(workspace.id());
                if let Err(error) = aero_core::transaction::recover(&workspace, &journal) {
                    window.push_notification(Notification::error(error).title("Workspace 事务需要恢复"), cx);
                    operation.finish(crate::diagnostics::Outcome::Failed);
                    return;
                }
                let workspace = Arc::new(workspace);
                // Any previous session has already completed asynchronous shutdown.
                let index_dir = self.data_dir.join("index");
                let search = cx.new(|cx| SearchService::new(workspace.clone(), index_dir, cx));
                let catalog = search.read(cx).catalog.clone();
                let tree = cx.new(|cx| FileTree::with_catalog(workspace.clone(), catalog, cx));
                let sub = self.subscribe_tree(&tree, window, cx);
                let search_sub = cx.observe(&search, |_, _, cx| cx.notify());
                let progress_sub = cx.subscribe(&search, |_, _, _: &crate::search::SearchEvent, cx| {
                    cx.notify();
                });
                let semantic = cx.new(|cx| {
                    crate::semantic::SemanticService::new(workspace.clone(), self.data_dir.clone(), cx)
                });
                let search_view = cx.new(|cx| {
                    let mut view = SearchView::new(search.clone(), window, cx);
                    view.connect_history(
                        self.data_dir.join("search-history").join(format!("{}.toml", workspace.id())),
                        cx,
                    );
                    view.connect_semantic(semantic.clone(), cx);
                    view
                });
                let tags_view = cx.new(|cx| TagsView::new(search.clone(), workspace.clone(), cx));
                let backlinks = cx.new(|cx| BacklinksView::new(search.clone(), cx));
                let backlinks_sub = self.subscribe_backlinks(&backlinks, window, cx);
                let view_sub =
                    cx.subscribe_in(&search_view, window, |this, _, event, window, cx| match event {
                        SearchViewEvent::Open { path, block_ord, preview } => {
                            this.open_hit(path.clone(), *block_ord, *preview, window, cx)
                        }
                        SearchViewEvent::Settings => this.on_search_settings(&OpenSearchSettings, window, cx),
                        SearchViewEvent::Dismiss => {
                            if let Some(editor) = this.open.as_ref().and_then(|o| o.editor().cloned()) {
                                editor.update(cx, |e, cx| e.focus_browse(window, cx));
                            } else {
                                this.focus_handle.focus(window, cx);
                            }
                        }
                    });
                let tags_sub =
                    cx.subscribe_in(&tags_view, window, |this, _, event, window, cx| match event {
                        TagsViewEvent::Search(tag) => this.search_tag(tag, window, cx),
                        TagsViewEvent::Rename { old, new } => this.rename_tag(old, new, window, cx),
                    });
                // 渲染缓存按 workspace 分目录，和索引一样可以随时删掉重建
                let cache_dir = self.data_dir.join("cache").join(workspace.id());
                let images = cx.new(|_| crate::render::RenderService::new(workspace.clone(), cache_dir));
                let images_sub = cx.observe(&images, |_, _, cx| cx.notify());
                let watcher = cx.new(|cx| WorkspaceWatcher::new(workspace.clone(), cx));
                if let Some(err) = watcher.read(cx).error.clone() {
                    // 监听起不来时编辑器退回 2 s 轮询、索引只在启动时对齐；告诉用户一声，别静默变慢
                    window.push_notification(
                        Notification::warning(format!("无法监听文件变化，改为定时检查：{err}")).title("Aero"),
                        cx,
                    );
                }
                let watch_sub = cx.subscribe_in(&watcher, window, |this, _, event, window, cx| match event {
                    WatchEvent::Changed(batch) => this.on_workspace_changed(batch, window, cx),
                });
                let tabs = self.first_tabs();
                self.open = Some(WorkspaceSession {
                    workspace: workspace.clone(),
                    tree,
                    tabs,
                    active: 0,
                    panes: None,
                    closed: Vec::new(),
                    search,
                    semantic,
                    search_view,
                    tags_view,
                    shared_backlinks: backlinks.clone(),
                    backlinks,
                    images,
                    _watcher: watcher,
                    recent: Vec::new(),
                    _subscriptions: vec![
                        sub,
                        search_sub,
                        progress_sub,
                        view_sub,
                        tags_sub,
                        watch_sub,
                        backlinks_sub,
                        images_sub,
                    ],
                });
                self.error = None;
                self.refresh_attachment_references(cx);
                self.state.touch_workspace(workspace.root());
                self.state.save(&self.data_dir);
                let favorites = self.favorites();
                if let Some(open) = self.open.as_ref() {
                    open.tree.update(cx, |t, cx| t.set_favorites(favorites, cx));
                }
                // 恢复上次的标签页；没有记录就打开最近修改的一篇，还没有笔记就停在空白页
                self.restore_tabs(window, cx);
                if self.open.as_ref().is_some_and(|open| open.editor().is_none()) {
                    self.focus_handle.focus(window, cx);
                }
            }
            Err(err) => {
                operation.finish(crate::diagnostics::Outcome::Failed);
                self.error = Some(format!("无法打开 {}：{err}", display_path(root)));
                self.state.forget_workspace(root);
                self.state.save(&self.data_dir);
            }
        }
        cx.notify();
        operation.finish(crate::diagnostics::Outcome::Ok);
    }

    /// 后台扫一遍附件引用（读每篇笔记的正文），算完把报告交给文件树标"未引用"。
    /// 打开 workspace 与附件 / 目录变化后各算一次；只在笔记里加减引用不会立刻刷新计数。
    /// 同时最多一个在算，算的时候又来的请求合并成算完后的一次补算。
    fn refresh_attachment_references(&mut self, cx: &mut Context<Self>) {
        if self.references_task.is_some() {
            self.references_again = true;
            return;
        }
        let Some(open) = self.open.as_ref() else { return };
        let indexer = open.search.read(cx).share_indexer();
        let (workspace, tree) = (open.workspace.clone(), open.tree.clone());
        self.references_task = Some(cx.spawn(async move |this, cx| {
            let report = cx
                .background_spawn(async move {
                    let targets = indexer
                        .lock()
                        .ok()
                        .and_then(|guard| guard.as_ref().and_then(|index| index.attachment_targets().ok()));
                    if let Some(targets) = targets {
                        return aero_core::attachments::Catalog::read(&workspace)
                            .map(|catalog| {
                                aero_core::attachments::References::from_targets(&catalog, targets)
                            })
                            .map_err(|error| log::warn!("attachment references: {error}"))
                            .ok();
                    }
                    aero_core::attachments::References::read(&workspace)
                        .map_err(|error| log::warn!("attachment references: {error}"))
                        .ok()
                })
                .await;
            if let Some(report) = report {
                tree.update(cx, |tree, cx| tree.set_references(report, cx));
            }
            let _ = this.update(cx, |this, cx| {
                this.references_task = None;
                if std::mem::take(&mut this.references_again) {
                    this.refresh_attachment_references(cx);
                }
            });
        }));
    }

    fn on_open_workspace(&mut self, _: &OpenWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("打开为 Workspace".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(root) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| this.open_workspace(&root, window, cx));
            }
        })
        .detach();
    }

    fn on_new_workspace(&mut self, _: &NewWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let start = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&start, Some("Workspace"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(root))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| match create_workspace_skeleton(&root) {
                    Ok(()) => this.open_workspace(&root, window, cx),
                    Err(err) => {
                        this.error = Some(format!("无法创建 {}：{err}", display_path(&root)));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn on_close_workspace(&mut self, _: &CloseWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.request_operation(PendingOperation::CloseWorkspace, window, cx);
    }

    fn open_recent(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_demo_workspace(&root) {
            self.open_demo_workspace(window, cx);
        } else {
            self.open_workspace(&root, window, cx);
        }
    }

    /// Workspace 选择页的示例 Workspace 入口：先把内嵌示例交付到应用数据目录（已存在则更新未被改动的那些），
    /// 再打开并停在欢迎页。用户每次从这里进来都会看到当前版本的示例。
    fn open_demo_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match crate::demo_workspace::prepare(&self.data_dir) {
            Ok(root) => {
                self.open_workspace(&root, window, cx);
                let welcome =
                    WorkspacePath::new(crate::demo_workspace::WELCOME).expect("bundled welcome path");
                if self.open.as_ref().is_some_and(|open| open.workspace.exists(&welcome)) {
                    self.open_note(welcome, window, cx);
                }
            }
            Err(error) => {
                self.error = Some(format!("无法准备示例 Workspace：{error}"));
                cx.notify();
            }
        }
    }

    /// 最近列表里的示例 Workspace 也走示例 Workspace 入口，否则更新过的示例会被旧副本挡住。
    /// 最近列表存的是规范化过的路径，所以两边都按实际目录比。
    fn is_demo_workspace(&self, root: &Path) -> bool {
        same_root(root, &crate::demo_workspace::root(&self.data_dir))
    }

    // ---- 笔记 ----

    /// 按标签页的默认规则打开（`tabs` 模块注释）：已打开就切过去，否则放进空白页 / 预览页或右边新开一页。
    /// 别的标签页里的编辑器不受影响，不必先落盘。
    fn open_note(&mut self, path: WorkspacePath, window: &mut Window, cx: &mut Context<Self>) {
        self.open_note_in(path, OpenIn::Auto, window, cx);
    }

    /// 反链点击 → 打开来源；切换被保存保护否决时不改动当前编辑器。
    fn subscribe_backlinks(
        &mut self,
        view: &Entity<BacklinksView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(view, window, |this, view, event: &ReferenceOpened, window, cx| {
            let source = this
                .open
                .as_ref()
                .and_then(|open| {
                    open.editors().find(|editor| editor.read(cx).reference_view().as_ref() == Some(view))
                })
                .cloned();
            if let Some(source) = source {
                this.activate_source_editor(&source, window, cx);
            }
            match event {
                ReferenceOpened::Backlink(hit) => {
                    this.open_note(hit.path.clone(), window, cx);
                    this.navigate_note(&hit.path, tabs::Navigation::Backlink(hit.clone()), window, cx);
                }
                ReferenceOpened::Mention(hit) => {
                    this.open_note(hit.path.clone(), window, cx);
                    this.navigate_note(&hit.path, tabs::Navigation::Mention(hit.clone()), window, cx);
                }
                ReferenceOpened::Graph(path) => this.open_note(path.clone(), window, cx),
                ReferenceOpened::Outgoing(url) => {
                    let path = url.split('#').next().unwrap_or(url);
                    let note_url = if !path.contains(':')
                        && (path.to_ascii_lowercase().ends_with(".md") || url.starts_with('#'))
                    {
                        format!(
                            "{}{}",
                            aero_core::links::NOTE_URL_PREFIX,
                            url.strip_prefix("./").unwrap_or(url)
                        )
                    } else {
                        url.clone()
                    };
                    if let Some((target, fragment)) = aero_core::links::decode_note_url(&note_url) {
                        this.on_link_clicked(target, fragment, window, cx);
                    } else if let Some(editor) = this.open.as_ref().and_then(|open| open.editor().cloned()) {
                        editor.update(cx, |editor, cx| editor.open_external_link(url, window, cx));
                    }
                }
            }
        })
    }

    /// 编辑器事件 → 工作区动作（索引、文件树、横幅上的请求）。
    fn subscribe_tree(
        &mut self,
        tree: &Entity<FileTree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(tree, window, |this, _, event, window, cx| match event {
            FileTreeEvent::Open(path) | FileTreeEvent::OpenInNewTab(path) => {
                let mode =
                    if matches!(event, FileTreeEvent::Open(_)) { OpenIn::Auto } else { OpenIn::NewTab };
                this.open_note_in(path.clone(), mode, window, cx);
                if let Some(open) = &this.open {
                    open.tree.update(cx, |t, cx| t.focus(window, cx));
                }
            }
            FileTreeEvent::Operation(operation) => {
                this.request_operation(PendingOperation::File(operation.clone()), window, cx)
            }
            FileTreeEvent::ToggleFavorite(path) => this.toggle_favorite(path.clone(), cx),
            FileTreeEvent::Move { from, to } => this.move_entry(from.clone(), to.clone(), window, cx),
            FileTreeEvent::Reparent { path, parent, before } => {
                if let Some(open) = &this.open {
                    this.request_operation(
                        PendingOperation::File(files::Operation::Reparent {
                            path: path.clone(),
                            parent: parent.clone(),
                            before: before.clone(),
                            journal: this.data_dir.join("transactions").join(open.workspace.id()),
                        }),
                        window,
                        cx,
                    );
                }
            }
        })
    }

    fn subscribe_editor(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(editor, window, |this, editor, event, window, cx| {
            if matches!(
                event,
                EditorEvent::OpenRequested(_)
                    | EditorEvent::OpenNoteFragment { .. }
                    | EditorEvent::LinkClicked { .. }
                    | EditorEvent::WorkspaceLink { .. }
                    | EditorEvent::TagClicked { .. }
            ) {
                this.activate_source_editor(editor, window, cx);
            }
            match event {
                EditorEvent::Changed => {
                    if let Some(open) = &this.open {
                        open.semantic.read(cx).touch_activity();
                    }
                    this.keep_preview_if_edited(editor, cx);
                    this.continue_tab_closes(window, cx);
                    this.continue_operation(window, cx);
                    cx.notify()
                }
                EditorEvent::Saved(operation) => {
                    operation.scope(|| this.index_editor(editor, cx));
                    cx.notify();
                }
                EditorEvent::Reloaded => {
                    this.index_editor(editor, cx);
                    cx.notify();
                }
                EditorEvent::SaveFailed(msg) => {
                    window
                        .push_notification(Notification::error(format!("保存失败：{msg}")).title("Aero"), cx);
                }
                EditorEvent::PathsTouched(paths) => this.on_editor_touched_paths(editor, paths.clone(), cx),
                EditorEvent::Deleted => this.on_editor_deleted(editor, cx),
                EditorEvent::OpenRequested(path) => this.open_note(path.clone(), window, cx),
                EditorEvent::OpenNoteFragment { path, fragment } => {
                    if !this.session_busy() {
                        this.open_note(path.clone(), window, cx);
                        if let Some(fragment) = fragment {
                            this.navigate_note(
                                path,
                                tabs::Navigation::Fragment(fragment.clone()),
                                window,
                                cx,
                            );
                        }
                    }
                }
                EditorEvent::LinkClicked { target, fragment } => {
                    this.on_link_clicked(target.clone(), fragment.clone(), window, cx)
                }
                EditorEvent::WorkspaceLink { path, fragment } => {
                    this.on_workspace_link(path.clone(), fragment.clone(), window, cx)
                }
                EditorEvent::TagClicked { tag } => this.search_tag(tag, window, cx),
                EditorEvent::CloseRequested => this.close_editor(editor, window, cx),
                EditorEvent::TransactionRemoved(parent) => {
                    let active = this.open.as_ref().is_some_and(|open| open.editor() == Some(editor));
                    this.close_editor(editor, window, cx);
                    if active && let Some(parent) = parent {
                        this.open_note(parent.clone(), window, cx);
                    }
                }
                EditorEvent::HistoryRequested { token, redo } => {
                    this.request_history(token, *redo, window, cx)
                }
                EditorEvent::TransactionRequested(operation) => {
                    let mut operation = operation.clone();
                    if let Some(open) = &this.open {
                        operation.set_journal(this.data_dir.join("transactions").join(open.workspace.id()));
                    }
                    this.request_operation(PendingOperation::File(operation), window, cx);
                }
                EditorEvent::LinkCompletionRequested(generation) => {
                    let Some(open) = this.open.as_ref() else { return };
                    let notes = open.search.read(cx).completion_notes(open.workspace.clone(), cx);
                    let recent = open.recent.clone();
                    editor.update(cx, |e, cx| e.load_wiki_notes(*generation, notes, recent, window, cx));
                }
                EditorEvent::TagCompletionRequested(generation) => {
                    let Some(open) = this.open.as_ref() else { return };
                    let e = editor.read(cx);
                    let task = open.search.read(cx).completion_tags(
                        open.workspace.clone(),
                        e.path().clone(),
                        e.tag_completion_source(),
                        cx,
                    );
                    editor.update(cx, |e, cx| e.load_tags(*generation, task, cx));
                }
            }
        })
    }

    /// `[[显示名]](相对路径)`：`.md` 打开笔记并定位，其他已存在的文件在访达中显示。缺失时不创建。
    fn on_workspace_link(
        &mut self,
        relative: String,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref() else { return };
        let Some(editor) = open.editor() else { return };
        let note_dir = editor.read(cx).path().parent().to_owned();
        let Some(full) = aero_core::links::resolve_relative(&note_dir, &relative) else {
            window
                .push_notification(Notification::error(format!("无效的路径：{relative}")).title("Aero"), cx);
            return;
        };
        let Ok(path) = WorkspacePath::new(&full) else {
            window
                .push_notification(Notification::error(format!("无效的路径：{relative}")).title("Aero"), cx);
            return;
        };
        let fs_path = open.workspace.fs_path(&path);
        if !fs_path.is_file() {
            window.push_notification(
                Notification::info(format!("找不到：{}", path.as_str())).title("Aero"),
                cx,
            );
            return;
        }
        if path.as_str().to_ascii_lowercase().ends_with(".md") {
            self.open_note(path.clone(), window, cx);
            if let Some(fragment) = fragment {
                self.navigate_note(&path, tabs::Navigation::Fragment(fragment), window, cx);
            }
        } else {
            cx.reveal_path(&fs_path);
        }
    }

    /// 预览里点 wikilink：后台解析（已索引笔记 + 磁盘文件，见 `SearchService::link_resolver`）→ 打开目标；
    /// 带标题片段则定位到对应标题。同名多篇是歧义：提示候选、不猜也不创建。
    /// 找不到的目标只提示，不新建笔记。
    fn on_link_clicked(
        &mut self,
        target: String,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref() else { return };
        let editor = open.editor().cloned();
        if target.trim().is_empty() {
            // `[[#标题]]` / `[[#^id]]`：同篇锚点
            if let (Some(fragment), Some(editor)) = (fragment, editor)
                && let Err(error) = editor.update(cx, |e, cx| e.reveal_fragment(&fragment, cx))
            {
                window.push_notification(Notification::info(error).title("Aero"), cx);
            }
            return;
        }
        // 相对路径按链接所在笔记的目录解析；撤销时回到来源笔记
        let source_dir = editor.as_ref().map(|e| e.read(cx).path().parent().to_owned()).unwrap_or_default();
        let workspace = open.workspace.clone();
        let resolver = open.search.read(cx).link_resolver(workspace.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let action = cx
                .background_spawn(async move {
                    match resolver.await.resolve(&target, fragment.as_deref(), &source_dir) {
                        aero_core::links::Resolution::Resolved { path, fragment } => {
                            LinkAction::Open { path, fragment }
                        }
                        aero_core::links::Resolution::Ambiguous { candidates } => {
                            LinkAction::Ambiguous { target, candidates }
                        }
                        aero_core::links::Resolution::Unresolved => {
                            if fragment.as_deref().is_some_and(|f| f.starts_with('^')) {
                                LinkAction::Failed(format!("找不到块引用的目标笔记：{target}"))
                            } else {
                                LinkAction::Failed(format!("找不到笔记：{target}"))
                            }
                        }
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.session_busy()
                    || !this.open.as_ref().is_some_and(|o| Arc::ptr_eq(&o.workspace, &workspace))
                {
                    return;
                }
                match action {
                    LinkAction::Open { path, fragment } => {
                        this.open_note(path.clone(), window, cx);
                        if let Some(fragment) = fragment {
                            this.navigate_note(&path, tabs::Navigation::Fragment(fragment), window, cx);
                        }
                    }
                    LinkAction::Ambiguous { target, candidates } => {
                        let list = candidates.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("、");
                        window.push_notification(
                            Notification::warning(format!(
                                "「{target}」有 {} 篇同名笔记：{list}。请在链接里写明路径。",
                                candidates.len()
                            ))
                            .title("Aero"),
                            cx,
                        );
                    }
                    LinkAction::Failed(msg) => {
                        window.push_notification(Notification::error(msg).title("Aero"), cx)
                    }
                }
            });
        })
        .detach();
    }

    /// 搜索命中：打开笔记（已打开则复用）并定位到块。不抢焦点——↑↓ 预览时焦点留在搜索框。
    /// ↑↓ 预览放进预览页，⏎ / 点击才占一个普通标签页。
    fn open_hit(
        &mut self,
        path: WorkspacePath,
        block_ord: u32,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already = self.open.as_ref().and_then(|o| o.editor()).is_some_and(|e| e.read(cx).path() == &path);
        if !already {
            let focused = window.focused(cx);
            self.open_note_in(path.clone(), if preview { OpenIn::Preview } else { OpenIn::Auto }, window, cx);
            if let Some(f) = focused {
                window.focus(&f, cx);
            }
        } else if !preview {
            self.keep_active_preview();
        }
        self.navigate_note(&path, tabs::Navigation::Block(block_ord), window, cx);
    }

    fn on_quick_open(&mut self, _: &QuickOpen_, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        if self.quick_open.is_some() {
            self.close_quick_open(window, cx);
            return;
        }
        self.open_picker(false, window, cx);
    }

    fn on_command_palette(&mut self, _: &CommandPalette, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((picker, _)) = &self.quick_open {
            picker.update(cx, |picker, cx| picker.show_commands(window, cx));
        } else {
            self.open_picker(true, window, cx);
        }
    }

    fn available_commands(&self, window: &Window, cx: &App) -> Vec<Command> {
        let editor = self.open.as_ref().and_then(|o| o.editor());
        let target =
            self.open.as_ref().is_some_and(|o| o.tree.read(cx).selected().is_some() || editor.is_some());
        let mut commands = commands();
        commands.retain(|command| match command.scope {
            CommandScope::Global => true,
            CommandScope::Workspace => self.open.is_some(),
            CommandScope::Note => editor.is_some(),
            CommandScope::NoteTarget => target,
            CommandScope::Editor => editor.is_some_and(|e| {
                e.read(cx).command_available(command.action.as_ref())
                    && window.is_action_available(command.action.as_ref(), cx)
            }),
        });
        if let Some(focus) = window.focused(cx) {
            for command in &mut commands {
                if let Some(binding) =
                    window.highest_precedence_binding_for_action_in(command.action.as_ref(), &focus)
                {
                    command.shortcut = binding
                        .keystrokes()
                        .iter()
                        .map(|key| gpui_kit::component::kbd::Kbd::format(key.as_keystroke()))
                        .collect::<Vec<_>>()
                        .join(" ");
                }
            }
        }
        commands
    }

    fn open_picker(&mut self, command_mode: bool, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.available_commands(window, cx);
        self.picker_focus = window.focused(cx);
        if let Some(editor) = self.open.as_ref().and_then(|o| o.editor().cloned()) {
            editor.update(cx, |e, cx| e.set_picker_open(true, window, cx));
        }
        let notes =
            self.open.as_ref().map(|open| (open.workspace.clone(), open.search.clone(), open.recent.clone()));
        let picker = cx.new(|cx| {
            let mut picker = QuickOpen::new(commands, self.recent_commands.clone(), window, cx);
            if let Some((workspace, service, recent)) = notes {
                picker.set_notes(workspace, service, recent, cx);
            }
            if command_mode {
                picker.show_commands(window, cx);
            }
            picker
        });
        let sub = cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
            QuickOpenEvent::Open(path) => {
                this.close_quick_open(window, cx);
                this.open_note(path.clone(), window, cx);
            }
            QuickOpenEvent::Create(name) => {
                this.close_quick_open(window, cx);
                this.create_note_named(name, window, cx);
            }
            QuickOpenEvent::Execute { id, action } => {
                this.close_quick_open(window, cx);
                if this.available_commands(window, cx).iter().any(|command| command.id == *id) {
                    this.recent_commands.retain(|recent| recent != id);
                    this.recent_commands.insert(0, id);
                    this.recent_commands.truncate(20);
                    window.dispatch_action(action.boxed_clone(), cx);
                }
            }
            QuickOpenEvent::Dismiss => this.close_quick_open(window, cx),
        });
        self.quick_open = Some((picker, sub));
        cx.notify();
    }

    fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.take().is_some() {
            if let Some(focus) =
                self.picker_focus.take().filter(|focus| self.focus_handle.contains(focus, window))
            {
                window.focus(&focus, cx);
            } else if let Some(editor) = self.open.as_ref().and_then(|o| o.editor().cloned()) {
                editor.update(cx, |e, cx| e.focus_browse(window, cx));
            } else {
                self.focus_handle.focus(window, cx);
            }
            if let Some(editor) = self.open.as_ref().and_then(|o| o.editor().cloned()) {
                editor.update(cx, |e, cx| e.set_picker_open(false, window, cx));
            }
            cx.notify();
        }
    }

    /// 快速打开里"新建 X"：在 workspace 根（3.5 的默认位置）新建并进入编辑。
    fn create_note_named(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() {
            return;
        }
        if self.open.is_none() {
            return;
        }
        let path = match note_path_in("", name) {
            Ok(p) => p,
            Err(msg) => {
                window.push_notification(Notification::error(msg).title("新建笔记"), cx);
                return;
            }
        };
        self.request_operation(
            PendingOperation::File(files::Operation::Create {
                directory: path.parent().to_owned(),
                base: path.stem().to_owned(),
                unique: false,
                text: format!("# {}\n\n", name.trim()),
            }),
            window,
            cx,
        );
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings::open(cx.entity(), window, cx);
    }

    fn on_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings::open_about(window, cx);
    }

    fn on_check_updates(&mut self, _: &CheckForUpdates, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings::open_updates(window, cx);
    }

    fn on_search_settings(&mut self, _: &OpenSearchSettings, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            crate::search_settings::open(open.semantic.clone(), window, cx);
        } else {
            window.push_notification(Notification::info("请先打开一个 Workspace，再设置搜索与隐私。"), cx);
        }
    }

    fn on_open_search(&mut self, _: &OpenSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        self.show_sidebar(SidebarTab::Search, cx);
        if let Some(open) = self.open.as_ref() {
            open.search_view.update(cx, |v, cx| v.focus(window, cx));
        }
    }

    /// ⌘⇧E：切到文件视图，并在树里定位当前笔记（展开到它、滚到它那一行）。
    fn on_open_files(&mut self, _: &OpenFiles, _window: &mut Window, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarTab::Files, cx);
        if let Some(open) = self.open.as_ref() {
            let current = open.editor().map(|e| e.read(cx).path().clone());
            if current.is_some() {
                open.tree.update(cx, |t, cx| t.select(current, cx));
            }
        }
    }

    pub(crate) fn focus_shows_source(&self) -> bool {
        self.state.focus_shows_source
    }

    pub(crate) fn link_preview(&self) -> LinkPreviewMode {
        self.state.link_preview
    }

    fn appearance_of(state: &PersistedState) -> crate::appearance::Appearance {
        crate::appearance::Appearance::from_state(
            state.theme,
            state.body_font_family.as_deref(),
            state.body_font_size,
            state.column_width,
        )
    }

    pub(crate) fn appearance(&self) -> crate::appearance::Appearance {
        Self::appearance_of(&self.state)
    }

    pub(crate) fn set_theme(
        &mut self,
        preference: crate::paths::ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.theme == preference {
            return;
        }
        self.state.theme = preference;
        self.state.save(&self.data_dir);
        crate::appearance::set_appearance(self.appearance(), cx);
        crate::appearance::apply_theme(preference, Some(window), cx);
        cx.notify();
    }

    pub(crate) fn set_body_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        use crate::appearance::{MAX_BODY_FONT_SIZE, MIN_BODY_FONT_SIZE};
        let size = size.clamp(MIN_BODY_FONT_SIZE, MAX_BODY_FONT_SIZE);
        if self.state.body_font_size == Some(size) {
            return;
        }
        self.state.body_font_size = Some(size);
        self.state.save(&self.data_dir);
        crate::appearance::set_appearance(self.appearance(), cx);
        cx.notify();
    }

    pub(crate) fn set_column_width(&mut self, width: f32, cx: &mut Context<Self>) {
        use crate::appearance::{MAX_COLUMN_WIDTH, MIN_COLUMN_WIDTH};
        let width = width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
        if self.state.column_width == Some(width) {
            return;
        }
        self.state.column_width = Some(width);
        self.state.save(&self.data_dir);
        crate::appearance::set_appearance(self.appearance(), cx);
        cx.notify();
    }

    pub(crate) fn set_body_font_family(&mut self, family: Option<String>, cx: &mut Context<Self>) {
        let family = family.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty());
        if self.state.body_font_family == family {
            return;
        }
        self.state.body_font_family = family;
        self.state.save(&self.data_dir);
        crate::appearance::set_appearance(self.appearance(), cx);
        cx.notify();
    }

    pub(crate) fn keybindings(&self) -> &std::collections::BTreeMap<String, String> {
        &self.state.keybindings
    }

    /// 改快捷键（14）。键位不能用时返回原因，状态与 keymap 都不动。
    pub(crate) fn set_keybinding(
        &mut self,
        id: &str,
        keystrokes: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut next = self.state.keybindings.clone();
        next.insert(id.to_string(), keystrokes.to_string());
        if let Some(message) = crate::actions::keybinding_rejection(id, keystrokes, &next) {
            return Err(message);
        }
        if !crate::actions::keybinding_parses(id, keystrokes, cx) {
            return Err("无法识别的键位。".into());
        }
        self.state.keybindings = next;
        self.state.save(&self.data_dir);
        crate::actions::apply_keybindings(&self.state.keybindings, cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn reset_keybinding(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.state.keybindings.remove(id).is_none() {
            return;
        }
        self.state.save(&self.data_dir);
        crate::actions::apply_keybindings(&self.state.keybindings, cx);
        cx.notify();
    }

    pub(crate) fn semantic_service(&self) -> Option<Entity<crate::semantic::SemanticService>> {
        self.open.as_ref().map(|open| open.semantic.clone())
    }

    pub(crate) fn set_focus_shows_source(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.state.focus_shows_source == on {
            return;
        }
        self.state.focus_shows_source = on;
        self.state.save(&self.data_dir);
        crate::editor::set_focus_shows_source(on, cx);
        for editor in self.open.iter().flat_map(|o| o.editors().cloned()).collect::<Vec<_>>() {
            editor.update(cx, |editor, cx| editor.sync_presentation(cx));
        }
        self.sync_editor_menus(cx);
    }

    pub(crate) fn set_link_preview(
        &mut self,
        mode: LinkPreviewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.link_preview == mode {
            return;
        }
        self.state.link_preview = mode;
        self.state.save(&self.data_dir);
        crate::editor::set_preview_mode(mode, cx);
        self.sync_editor_menus(cx);
        for editor in self.open.iter().flat_map(|o| o.editors().cloned()).collect::<Vec<_>>() {
            editor.update(cx, |editor, cx| editor.preview_mode_changed(window, cx));
        }
        cx.notify();
    }

    fn sync_editor_menus(&mut self, cx: &mut Context<Self>) {
        let note_source = self
            .open
            .as_ref()
            .and_then(|open| open.editor())
            .is_some_and(|editor| editor.read(cx).note_source());
        crate::actions::sync_menus(
            crate::actions::MenuState {
                preview: self.state.link_preview,
                focus_shows_source: self.state.focus_shows_source,
                note_source,
            },
            cx,
        );
    }

    fn on_toggle_note_source(
        &mut self,
        _: &crate::actions::ToggleNoteSource,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.open.as_ref().and_then(|open| open.editor().cloned()) {
            editor.update(cx, |editor, cx| editor.toggle_note_source(cx));
        }
        self.sync_editor_menus(cx);
    }

    fn on_toggle_focus_source(
        &mut self,
        _: &crate::actions::ToggleFocusSource,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_focus_shows_source(!self.state.focus_shows_source, cx);
    }

    fn on_link_preview_hover(&mut self, _: &LinkPreviewHover, window: &mut Window, cx: &mut Context<Self>) {
        self.set_link_preview(LinkPreviewMode::Hover, window, cx);
    }

    fn on_link_preview_command(
        &mut self,
        _: &LinkPreviewCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_link_preview(LinkPreviewMode::Command, window, cx);
    }

    fn on_link_preview_off(&mut self, _: &LinkPreviewOff, window: &mut Window, cx: &mut Context<Self>) {
        self.set_link_preview(LinkPreviewMode::Off, window, cx);
    }

    fn on_open_tags(&mut self, _: &OpenTags, window: &mut Window, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarTab::Tags, cx);
        // 焦点交给标签树：右键菜单与后续的重命名输入框都从这里接焦点
        if let Some(open) = self.open.as_ref() {
            open.tags_view.update(cx, |view, cx| view.focus(window, cx));
        }
    }

    /// 标签重命名（4.4）：全库改写走文件操作队列，先让各标签页落盘再一起提交。
    fn rename_tag(&mut self, old: &str, new: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        let journal = self.data_dir.join("transactions").join(open.workspace.id());
        self.request_operation(
            PendingOperation::File(files::Operation::TagRename {
                token: aero_core::identity::new_block_id(),
                old: old.to_owned(),
                new: new.to_owned(),
                journal,
            }),
            window,
            cx,
        );
    }

    fn search_tag(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        self.show_sidebar(SidebarTab::Search, cx);
        if let Some(open) = self.open.as_ref() {
            open.search_view.update(cx, |v, cx| v.search_tag(tag, window, cx));
        }
    }

    fn on_new_note(&mut self, _: &NewNote, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() && self.file_guard.is_none() {
            return;
        }
        let Some(open) = self.open.as_ref() else { return };
        let dir = open.tree.read(cx).selected_dir().unwrap_or_default();
        let directory = if dir == "daily" { String::new() } else { dir };
        self.request_operation(
            PendingOperation::File(files::Operation::Create {
                directory,
                base: "未命名".into(),
                unique: true,
                text: String::new(),
            }),
            window,
            cx,
        );
    }

    fn on_migrate_note_hierarchy(
        &mut self,
        _: &MigrateNoteHierarchy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        self.request_operation(
            PendingOperation::File(files::Operation::PreviewHierarchy {
                journal: self.data_dir.join("transactions").join(open.workspace.id()),
            }),
            window,
            cx,
        );
    }

    fn on_import_note_copy(&mut self, _: &ImportNoteCopy, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let workspace = open.workspace.clone();
        let directory = open.tree.read(cx).selected_dir().unwrap_or_default();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("作为副本导入 Markdown 笔记".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = selection.await
                && let Some(source) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.open.as_ref().is_some_and(|open| Arc::ptr_eq(&open.workspace, &workspace)) {
                        this.request_operation(
                            PendingOperation::File(files::Operation::ImportNoteCopy { source, directory }),
                            window,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    /// ⌘⇧D：今日日记 `daily/YYYY-MM-DD.md`，不存在则按模板创建（3.4）。
    fn on_open_daily(&mut self, _: &OpenDaily, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() && self.file_guard.is_none() {
            return;
        }
        if self.open.is_none() {
            return;
        }
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        self.request_operation(
            PendingOperation::File(files::Operation::Create {
                directory: "daily".into(),
                base: today.clone(),
                unique: false,
                text: format!("# {today}\n\n"),
            }),
            window,
            cx,
        );
    }

    fn on_save_now(&mut self, _: &SaveNow, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() {
            return;
        }
        if let Some(editor) = self.open.as_ref().and_then(|o| o.editor().cloned()) {
            editor.update(cx, |e, cx| e.save_now(cx));
        }
    }

    // ---- 删除 / 定位（4.1） ----

    /// ⌘⌫ / 文件菜单：树里选中的笔记，没有则是打开中的那篇。
    fn on_delete_note(&mut self, _: &DeleteNote, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        if open.tree.read(cx).selected_folder().is_some() {
            return;
        }
        let target = open
            .tree
            .read(cx)
            .selected()
            .cloned()
            .or_else(|| open.editor().map(|e| e.read(cx).path().clone()));
        if let Some(path) = target {
            self.trash_note(&path, window, cx);
        }
    }

    fn on_trash_note(&mut self, action: &TrashNote, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(path) = WorkspacePath::new(&action.0) {
            self.trash_note(&path, window, cx);
        }
    }

    /// 移到系统废纸篓。显示这篇的标签页先拿掉、不落盘——它排队中的自动保存会把文件写回来。
    fn trash_note(&mut self, path: &WorkspacePath, window: &mut Window, cx: &mut Context<Self>) {
        self.request_operation(
            PendingOperation::File(files::Operation::Trash { path: path.clone(), note: true }),
            window,
            cx,
        );
    }

    fn on_reveal_in_finder(&mut self, action: &RevealInFinder, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        if let Ok(path) = WorkspacePath::new(&action.0) {
            cx.reveal_path(&open.workspace.fs_path(&path));
        }
    }

    fn on_copy_note_path(&mut self, action: &CopyNotePath, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        if let Ok(path) = WorkspacePath::new(&action.0) {
            let fs = open.workspace.fs_path(&path).display().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(fs));
        }
    }

    fn move_entry(
        &mut self,
        from: WorkspacePath,
        to: WorkspacePath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from != to {
            self.change_name(from, to, None, window, cx);
        }
    }

    fn retitle_current(&mut self, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open.as_ref().and_then(|o| o.editor()) else { return };
        let path = editor.read(cx).path().clone();
        self.change_name(path.clone(), path, Some(title), window, cx);
    }

    fn rename_current(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open.as_ref().and_then(|o| o.editor()) else { return };
        let old = editor.read(cx).path().clone();
        match note_path_in(old.parent(), &name) {
            Ok(target) => self.move_entry(old, target, window, cx),
            Err(msg) => window.push_notification(Notification::error(msg).title("重命名"), cx),
        }
    }

    fn change_name(
        &mut self,
        old: WorkspacePath,
        target: WorkspacePath,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_operation(PendingOperation::Rename { old, target, title }, window, cx);
    }

    fn prepare_change_name(
        &mut self,
        diagnostic: crate::diagnostics::Operation,
        old: WorkspacePath,
        target: WorkspacePath,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref() else { return };
        // 各标签页都已落盘；提交前核对它们在准备期间没被改过
        let snapshots: Vec<_> = open
            .editors()
            .map(|e| {
                let (path, _, stamp) = e.read(cx).index_snapshot();
                (e.clone(), path, stamp)
            })
            .collect();
        let workspace = open.workspace.clone();
        let workspace_id = workspace.id().to_owned();
        let directory = workspace.fs_path(&old).is_dir();
        let description =
            title.as_ref().map_or_else(|| format!("{old} → {target}"), |title| format!("标题 → {title}"));
        self.rename_pending = true;
        let (from, to) = (old.clone(), target.clone());
        let prepare_diagnostic = diagnostic.clone();
        let prepare = cx.background_spawn(async move {
            prepare_diagnostic.stage("prepare", Default::default());
            prepare_diagnostic.scope(|| match title {
                Some(title) => aero_core::rename::RenamePlan::prepare_title(&workspace, from, title),
                None => aero_core::rename::RenamePlan::prepare(&workspace, from, to),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let plan = match prepare.await {
                Ok(plan) => plan,
                Err(error) => {
                    diagnostic.finish(crate::diagnostics::Outcome::Failed);
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.rename_pending = false;
                        window.push_notification(
                            Notification::error(format!("无法重命名：{error}")).title("重命名"),
                            cx,
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            // 产品交互约定：超过 20 个其他文件的批量修改先确认实际影响数量。
            if plan.other_files_changed() > 20 {
                let Ok(answer) = this.update_in(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        "重命名并更新链接？",
                        Some(&format!(
                            "将 {} 重命名为 {}，并更新 {} 个其他文件中的链接。",
                            old,
                            target,
                            plan.other_files_changed()
                        )),
                        &["取消", "重命名并更新"],
                        cx,
                    )
                }) else {
                    return;
                };
                if answer.await.ok() != Some(1) {
                    diagnostic.finish(crate::diagnostics::Outcome::Cancelled);
                    let _ = this.update(cx, |this, cx| {
                        this.rename_pending = false;
                        cx.notify();
                    });
                    return;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.rename_pending = false;
                let Some(open) = this.open.as_mut() else { return };
                if open.workspace.id() != workspace_id
                    || snapshots.iter().any(|(editor, path, stamp)| {
                        // 准备期间关掉的标签页不算
                        open.tab_of_editor(editor).is_some() && {
                            let editor = editor.read(cx);
                            editor.path() != path
                                || editor.index_snapshot().2.hash != stamp.hash
                                || editor.has_pending_export()
                                || !matches!(editor.save_state(), SaveState::Clean | SaveState::Saved(_))
                        }
                    })
                {
                    diagnostic.finish(crate::diagnostics::Outcome::Stale);
                    window.push_notification(
                        Notification::warning("笔记在准备期间已变化，重命名已取消，请保存后重试。"),
                        cx,
                    );
                    return;
                }
                let prepared = PreparedRename { plan, old, target, directory, description };
                this.execute_change_name(diagnostic, prepared, window, cx);
            });
        })
        .detach();
    }

    fn execute_change_name(
        &mut self,
        diagnostic: crate::diagnostics::Operation,
        prepared: PreparedRename,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PreparedRename { plan, old, target, directory, description } = prepared;
        let Some(open) = self.open.as_ref() else {
            self.rename_pending = false;
            return;
        };
        if old != target {
            let journal = self.data_dir.join("transactions").join(open.workspace.id());
            self.rename_pending = false;
            self.execute_file_operation(
                files::Operation::MovePath { from: old, to: target, journal },
                diagnostic,
                window,
                cx,
            );
            return;
        }
        let editors: Vec<_> = open.editors().cloned().collect();
        // Include tabs opened after preparation. Either all editors are frozen, or none are.
        for editor in &editors {
            if !editor.update(cx, |e, cx| e.suspend_io(cx)) {
                for editor in &editors {
                    editor.update(cx, |e, cx| e.resume_io(cx));
                }
                self.rename_pending = false;
                window.push_notification(
                    Notification::warning("笔记在准备期间已变化，重命名已取消，请保存后重试。"),
                    cx,
                );
                cx.notify();
                return;
            }
        }
        let paths = editors.iter().map(|e| e.read(cx).path().clone()).collect::<Vec<_>>();
        let workspace = open.workspace.clone();
        self.rename_pending = true;
        self.session_closing = true;
        self.quick_open = None;
        self.picker_focus = None;
        self.focus_handle.focus(window, cx);
        self.io_task = Some(cx.spawn_in(window, async move |this, cx| {
            let (from, to) = (old.clone(), target.clone());
            let worker_diagnostic = diagnostic.clone();
            let (result, loaded) = cx
                .background_spawn(async move {
                    worker_diagnostic.stage("running", Default::default());
                    let result = worker_diagnostic.scope(|| plan.execute());
                    worker_diagnostic.stage("written", Default::default());
                    // Read and parse the resulting documents before re-enabling input.
                    // On a failed rollback, follow whichever path actually survived.
                    let loaded = paths
                        .into_iter()
                        .map(|path| {
                            let mapped = moved_path(&path, &from, &to, directory);
                            let path = if result.is_ok()
                                || (!workspace.exists(&path) && workspace.exists(&mapped))
                            {
                                mapped
                            } else {
                                path
                            };
                            let document = workspace.read(&path);
                            (path, document)
                        })
                        .collect::<Vec<_>>();
                    (result, loaded)
                })
                .await;
            let succeeded = result.is_ok();
            let _ = this.update_in(cx, |this, window, cx| {
                diagnostic.stage("ui_apply", Default::default());
                this.rename_pending = false;
                this.session_closing = false;
                this.io_task = None;
                let Some(open) = this.open.as_mut() else { return };
                let mut renamed = false;
                match result {
                    Ok(report) => {
                        renamed = true;
                        let message = format!("已完成 {description}，更新 {} 处链接。", report.links_changed);
                        open.search.update(cx, |s, cx| s.notes_renamed(report, cx));
                        open.semantic.update(cx, |s, cx| s.rescan(cx));
                        let map = |p: &WorkspacePath| moved_path(p, &old, &target, directory);
                        for tab in &mut open.tabs {
                            tab.retarget(&map);
                        }
                        for path in open.recent.iter_mut().chain(open.closed.iter_mut()) {
                            *path = map(path);
                        }
                        window.push_notification(Notification::info(message).title("重命名"), cx);
                    }
                    Err(error) => {
                        open.search.update(cx, |s, cx| s.resync(cx));
                        window.push_notification(Notification::error(error.to_string()).title("重命名"), cx);
                    }
                }
                for (editor, (path, document)) in editors.iter().zip(loaded) {
                    editor.update(cx, |e, cx| e.finish_file_operation(path, document, cx));
                }
                let current = open.editor().map(|e| e.read(cx).path().clone());
                open.backlinks.update(cx, |v, cx| v.set_note(current.clone(), cx));
                if let Some(editor) = open.editor().cloned() {
                    editor.update(cx, |e, cx| e.connect_backlinks(open.backlinks.clone(), cx));
                }
                open.tree.update(cx, |t, cx| {
                    t.rescan_in_background(cx);
                    t.select(current, cx);
                });
                if renamed {
                    let favorites =
                        this.favorites().iter().map(|p| moved_path(p, &old, &target, directory)).collect();
                    this.set_favorites(favorites, cx);
                }
                this.tabs_changed(cx);
                if let Some(active) = this.open.as_ref().map(|o| o.active) {
                    this.load_editor(active, window, cx);
                }
                this.refresh_active_tab(true, window, cx);
                let changes = std::mem::take(&mut this.rename_changes);
                if !changes.is_empty() {
                    this.on_workspace_changed(&changes, window, cx);
                }
                cx.notify();
            });
            diagnostic.finish(if succeeded {
                crate::diagnostics::Outcome::Ok
            } else {
                crate::diagnostics::Outcome::Failed
            });
        }));
        cx.notify();
    }

    /// GPUI's irrevocable native quit hook has a timeout and removes all windows before
    /// polling its futures. User actions use `request_operation` BEFORE reaching here.
    /// Keep raw shutdown guards: if GPUI times out, their Drop still joins/destroys C++.
    fn shutdown_on_quit(&mut self, cx: &mut Context<Self>) -> impl std::future::Future<Output = ()> + use<> {
        let diagnostic = crate::diagnostics::Operation::new("native_quit", Default::default());
        self.session_closing = true;
        // OS-initiated termination cannot be vetoed in GPUI 0.3.5. This is the final
        // safety fallback; asynchronous user saves must finish before calling quit.
        let mut file_guard = self.file_guard.take();
        let queued = std::mem::take(&mut self.operation_queue)
            .into_iter()
            .filter_map(|op| {
                if let PendingOperation::File(operation) = op.operation {
                    Some((operation, op.diagnostic))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if let Some(open) = &self.open {
            file_guard = files::finish_on_shutdown(file_guard, queued, open.workspace.clone());
        }
        let saves = self
            .open
            .iter()
            .flat_map(|o| o.editors().cloned())
            .collect::<Vec<_>>()
            .into_iter()
            .map(|editor| editor.update(cx, |e, cx| e.native_save_barrier(cx)))
            .collect::<Vec<_>>();
        let open = self.open.take();
        let shutdown = open.as_ref().map(|open| {
            (
                open.search.read(cx).shutdown_guard(),
                open.semantic.read(cx).shutdown_guard(),
                open.search.read(cx).close_async(cx),
                open.semantic.read(cx).close_async(cx),
            )
        });
        async move {
            diagnostic.scope(|| drop(file_guard));
            diagnostic.stage("files_drained", Default::default());
            for (guard, wait) in saves {
                wait.await;
                drop(guard);
            }
            diagnostic.stage("saves_drained", Default::default());
            if let Some((search_guard, semantic_guard, search, semantic)) = shutdown {
                search.await;
                semantic.await;
                drop((search_guard, semantic_guard));
            }
            drop(open);
            diagnostic.finish(crate::diagnostics::Outcome::Ok);
        }
    }

    /// Synchronous test/Drop fallback, never used for ordinary user actions.
    #[cfg(test)]
    fn flush_all(&mut self, cx: &mut Context<Self>) {
        for editor in self.open.iter().flat_map(|o| o.editors().cloned()).collect::<Vec<_>>() {
            match editor.update(cx, |e, _| e.flush_sync()) {
                Ok(Some(copy)) => log::warn!("conflict copy written on quit: {}", copy.as_str()),
                Ok(None) => {}
                Err(err) => log::error!("flush: {err}"),
            }
        }
        if let Some(open) = self.open.as_ref() {
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        }
    }

    fn session_busy(&self) -> bool {
        self.session_closing
    }

    fn request_operation(
        &mut self,
        operation: PendingOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let diagnostic = crate::diagnostics::Operation::new(operation.name(), Default::default());
        let file_pending = self.file_guard.is_some()
            || self
                .pending_operation
                .as_ref()
                .is_some_and(|op| matches!(op.operation, PendingOperation::File(_)));
        if file_pending
            && !matches!(operation, PendingOperation::Rename { .. })
            && self.operation_queue.iter().all(|op| matches!(op.operation, PendingOperation::File(_)))
        {
            diagnostic.stage(
                "queued",
                crate::diagnostics::Facts { count: self.operation_queue.len() as u64, ..Default::default() },
            );
            self.operation_queue.push_back(QueuedOperation { operation, diagnostic });
            return;
        }
        if self.rename_pending || self.pending_operation.is_some() || self.session_busy() {
            if let PendingOperation::File(operation) = &operation {
                operation.cancel(cx);
            }
            diagnostic.finish(crate::diagnostics::Outcome::Cancelled);
            window
                .push_notification(Notification::warning("正在完成文件操作，请稍后再试。").title("Aero"), cx);
            return;
        }
        self.pending_operation = Some(QueuedOperation { operation, diagnostic });
        self.continue_operation(window, cx);
    }

    /// Save completion drives this continuation; newer edits cause another save, never a discard.
    fn continue_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_guard.is_some() {
            return;
        }
        if self.pending_operation.is_none() {
            self.pending_operation = self.operation_queue.pop_front();
        }
        if self.pending_operation.is_none() || self.session_busy() {
            return;
        }
        if self.open.as_ref().is_some_and(|o| files::busy(o.workspace.id(), cx)) {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let _ = this.update_in(cx, |this, window, cx| this.continue_operation(window, cx));
            })
            .detach();
            return;
        }
        let editors: Vec<_> =
            self.open.iter().flat_map(|o| Editor::live_editors(o.workspace.id(), cx)).collect();
        let protected = self.pending_operation.as_ref().is_some_and(|q| {
            matches!(&q.operation, PendingOperation::File(operation) if operation.uses_editor_snapshots())
        });
        let is_history = self.pending_operation.as_ref().is_some_and(|q| {
            matches!(
                &q.operation,
                PendingOperation::File(
                    files::Operation::Transaction { direction: Some(_), .. }
                        | files::Operation::PathTransaction { direction: Some(_), .. }
                )
            )
        });
        if editors.iter().any(|e| {
            let e = e.read(cx);
            e.has_pending_export()
                || (!is_history && e.is_deleted())
                || (!protected && matches!(e.save_state(), SaveState::Failed(_)))
        }) {
            crate::updates::cancel_pending(cx);
            if let Some(op) = self.pending_operation.take()
                && let PendingOperation::File(op) = op.operation
            {
                op.cancel(cx);
            }
            for op in self.operation_queue.drain(..) {
                if let PendingOperation::File(op) = op.operation {
                    op.cancel(cx);
                }
            }
            if protected {
                for editor in editors {
                    editor.update(cx, |editor, cx| editor.resume_io(cx));
                }
            }
            window.push_notification(
                Notification::warning("笔记尚未安全保存，请处理保存错误或导出后重试。").title("Aero"),
                cx,
            );
            return;
        }
        let mut waiting = false;
        let diagnostic = self.pending_operation.as_ref().unwrap().diagnostic.clone();
        for editor in editors {
            if protected {
                editor.update(cx, |e, _| e.pause_transaction_saves());
                waiting |= editor.read(cx).save_state() == &SaveState::Saving;
                continue;
            }
            match editor.read(cx).save_state() {
                SaveState::Dirty => {
                    waiting = true;
                    diagnostic.scope(|| editor.update(cx, |e, cx| e.save_now(cx)));
                }
                SaveState::Saving => waiting = true,
                _ => {}
            }
        }
        if waiting {
            diagnostic.stage("waiting_for_save", Default::default());
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let _ = this.update_in(cx, |this, window, cx| this.continue_operation(window, cx));
            })
            .detach();
            return;
        }
        let QueuedOperation { operation, diagnostic } = self.pending_operation.take().unwrap();
        let _scope = diagnostic.enter();
        diagnostic.stage("running", Default::default());
        if let PendingOperation::File(operation) = operation {
            self.execute_file_operation(operation, diagnostic, window, cx);
            return;
        }
        if let PendingOperation::Rename { old, target, title } = operation {
            self.prepare_change_name(diagnostic, old, target, title, window, cx);
            return;
        }
        for editor in self.open.iter().flat_map(|open| open.editors()) {
            editor.update(cx, |e, cx| {
                e.suspend_io(cx);
            });
        }
        self.session_closing = true;
        self.quick_open = None;
        self.picker_focus = None;
        self.focus_handle.focus(window, cx);
        let tasks = self
            .open
            .as_ref()
            .map(|open| (open.search.read(cx).close_async(cx), open.semantic.read(cx).close_async(cx)));
        // The session stays owned by WorkspaceView, including its editors and service Drop guards.
        // Native close is vetoed until this continuation removes the window.
        self.io_task = Some(cx.spawn_in(window, async move |this, cx| {
            let started = Instant::now();
            if let Some((search, semantic)) = tasks {
                search.await;
                semantic.await;
            }
            diagnostic.stage("services_stopped", Default::default());
            log::debug!("workspace close: services stopped after {:?}", started.elapsed());
            let _ = this.update_in(cx, |this, window, cx| {
                this.open = None;
                this.pane_views.clear();
                this.pane_owners.clear();
                log::debug!("workspace close: session released after {:?}", started.elapsed());
                this.session_closing = false;
                this.io_task = None;
                this.references_task = None;
                this.references_again = false;
                this.sync_editor_menus(cx);
                diagnostic.finish(crate::diagnostics::Outcome::Ok);
                match operation {
                    PendingOperation::OpenWorkspace(root) => {
                        this.open_workspace(&root, window, cx);
                        if this.is_demo_workspace(&root) {
                            this.open_note(
                                WorkspacePath::new(crate::demo_workspace::WELCOME).unwrap(),
                                window,
                                cx,
                            );
                        }
                    }
                    PendingOperation::CloseWorkspace => {}
                    PendingOperation::CloseWindow => window.remove_window(),
                    PendingOperation::Quit => {
                        if let Err(error) = crate::updates::confirm_saved_quit(cx) {
                            window.push_notification(Notification::error(error).title("更新取消"), cx);
                        }
                        cx.quit();
                    }
                    PendingOperation::Rename { .. } | PendingOperation::File(_) => unreachable!(),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        self.request_operation(PendingOperation::Quit, window, cx);
    }

    /// 编辑器刚落盘（或重载）：把它的内容送进索引。
    fn index_editor(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        let (path, text, stamp) = editor.read(cx).index_snapshot();
        let operation = crate::diagnostics::Operation::new(
            "index_submit",
            crate::diagnostics::Facts {
                doc_id: crate::diagnostics::document_id(&open.workspace, &path),
                bytes: text.len() as u64,
                ..Default::default()
            },
        );
        operation.scope(|| {
            open.semantic.update(cx, |s, cx| s.note_changed(vec![path.clone()], cx));
            open.search.update(cx, |s, cx| s.note_saved(path, text, stamp, cx));
        });
        operation.finish(crate::diagnostics::Outcome::Ok);
    }

    /// 编辑器改动了其他路径：笔记副本 / 另存为对齐索引与标签页；附件导出只刷新树、引用与渲染缓存。
    fn on_editor_touched_paths(
        &mut self,
        editor: &Entity<Editor>,
        paths: Vec<WorkspacePath>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_mut() else { return };
        // 与 Workspace::notes 一致：附件目录里的 .md 也不是笔记，不能送进文本索引。
        let (notes, attachments): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|p| p.is_note() && !p.parent().split('/').any(|part| part.ends_with(".assets")));
        let notes_touched = !notes.is_empty();
        let current = editor.read(cx).path().clone();
        let active = open.editor() == Some(editor);
        open.tree.update(cx, |t, cx| {
            t.rescan_in_background(cx);
            if notes_touched && active && t.selected() != Some(&current) {
                t.select(Some(current.clone()), cx);
            }
            cx.notify();
        });
        if notes_touched {
            open.recent.retain(|p| p != &current);
            open.recent.insert(0, current);
            open.semantic.update(cx, |s, cx| s.note_changed(notes.clone(), cx));
            open.search.update(cx, |s, cx| s.notes_touched(notes, cx));
        }
        if !attachments.is_empty() {
            open.images.update(cx, |s, cx| s.invalidate(&attachments, cx));
            self.refresh_attachment_references(cx);
        }
        if notes_touched {
            self.tabs_changed(cx);
        }
        cx.notify();
    }

    /// 打开中的笔记在外部被删：编辑器已显示横幅并停止保存；这里让文件树与索引跟上。
    fn on_editor_deleted(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref() else { return };
        let path = editor.read(cx).path().clone();
        open.tree.update(cx, |t, cx| {
            t.rescan_in_background(cx);
            if t.selected() == Some(&path) {
                t.select(None, cx);
            }
            cx.notify();
        });
        open.semantic.update(cx, |s, cx| s.note_changed(vec![path.clone()], cx));
        open.search.update(cx, |s, cx| s.note_removed(path, cx));
        cx.notify();
    }

    /// workspace 目录有动静（文件监听）：文件树重扫；标签页里打开着的笔记立刻检查外部修改；其余按指纹对齐索引。
    fn on_workspace_changed(&mut self, batch: &Batch, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() {
            if self.rename_pending || self.file_guard.is_some() {
                // Do not lose events delivered while the transaction owns the files.
                self.rename_changes.changed.extend(batch.changed.iter().cloned());
                self.rename_changes.removed.extend(batch.removed.iter().cloned());
                self.rename_changes.attachments.extend(batch.attachments.iter().cloned());
                for paths in [
                    &mut self.rename_changes.changed,
                    &mut self.rename_changes.removed,
                    &mut self.rename_changes.attachments,
                ] {
                    paths.sort();
                    paths.dedup();
                }
                self.rename_changes.rescan |= batch.rescan;
            }
            return;
        }
        let Some(open) = self.open.as_ref() else { return };
        open.search
            .read(cx)
            .catalog
            .touch(batch.changed.iter().chain(&batch.removed).chain(&batch.attachments).cloned());
        if batch.rescan {
            open.search.read(cx).catalog.invalidate();
        }
        let editors: Vec<Entity<Editor>> = open.editors().cloned().collect();
        let shown: Vec<WorkspacePath> = editors.iter().map(|e| e.read(cx).path().clone()).collect();
        // 只改了已有笔记的内容（包括我们自己的自动保存）不动文件树；增删、目录与附件变化才重扫，而且在后台扫
        let tree_changed = batch.rescan
            || !batch.removed.is_empty()
            || !batch.attachments.is_empty()
            || batch.changed.iter().any(|p| !open.tree.read(cx).contains(p));
        if tree_changed {
            open.tree.update(cx, |t, cx| t.rescan_in_background(cx));
        }
        let mine = |p: &WorkspacePath| shown.contains(p);
        let changed: Vec<WorkspacePath> = batch.changed.iter().chain(&batch.removed).cloned().collect();
        open.semantic.update(cx, |s, cx| {
            s.note_changed(changed.clone(), cx);
            if batch.rescan {
                s.rescan(cx);
            }
        });
        for (editor, path) in editors.iter().zip(&shown) {
            if changed.contains(path) {
                // 编辑器自己处理：重载 / 冲突副本 / 已删除，并通过事件把索引带上
                editor.update(cx, |e, cx| e.check_external(cx));
            }
            // 被嵌入的笔记变了：丢掉嵌入缓存重读，嵌入块跟着更新
            editor.update(cx, |e, cx| e.invalidate_embeds(&changed, cx));
        }
        // 附件变化只影响渲染缓存：外部换了图，打开中的笔记下一帧就重新渲染
        open.images.update(cx, |s, cx| s.invalidate(&batch.attachments, cx));
        if !batch.attachments.is_empty() || batch.rescan {
            self.refresh_attachment_references(cx);
        }
        let touched: Vec<WorkspacePath> = changed.iter().filter(|p| !mine(p)).cloned().collect();
        let Some(open) = self.open.as_ref() else { return };
        open.search.update(cx, |s, cx| {
            s.notes_touched(touched, cx);
            if batch.rescan {
                s.resync(cx);
            }
        });
        cx.notify();
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_mode {
            return;
        }
        self.sidebar_visible = !self.sidebar_visible;
        self.save_layout();
        cx.notify();
    }

    fn on_toggle_panel(&mut self, _: &TogglePanel, _window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_mode {
            return;
        }
        self.panel_visible = !self.panel_visible;
        self.save_layout();
        cx.notify();
    }

    /// 专注模式（2.2）：进专注时把焦点交给编辑器，退出时不动焦点。
    fn on_toggle_focus_mode(&mut self, _: &ToggleFocusMode, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_mode = !self.focus_mode;
        if self.focus_mode {
            self.workspace_menu = None;
            if let Some(editor) = self.open.as_ref().and_then(|open| open.editor().cloned()) {
                editor.update(cx, |editor, cx| editor.focus_browse(window, cx));
            }
        }
        cx.notify();
    }

    /// 编辑器按 `Esc` 冒泡到窗口：专注模式下先退专注，否则继续往上交给别的处理者。
    fn on_blur_editor(&mut self, _: &BlurEditor, _: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_mode {
            cx.propagate();
            return;
        }
        self.focus_mode = false;
        cx.notify();
    }

    // ---- 浏览历史（3.3）----

    /// 当前标签页里正开着的那一篇与所在的块。
    fn current_entry(&self, cx: &App) -> Option<Entry> {
        let open = self.open.as_ref()?;
        let tab = open.tabs.get(open.active)?;
        Some(Entry {
            path: tab.path(cx)?.clone(),
            ordinal: tab.editor.as_ref().and_then(|editor| editor.read(cx).position_ordinal()),
        })
    }

    fn on_history_back(&mut self, _: &HistoryBack, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(false, window, cx);
    }

    fn on_history_forward(&mut self, _: &HistoryForward, window: &mut Window, cx: &mut Context<Self>) {
        self.step_history(true, window, cx);
    }

    /// 后退 / 前进：落在哪个标签页，那一页就接手这份历史，之后的 ⌘[ / ⌘] 在同一条链上继续。
    fn step_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() {
            return;
        }
        let Some(open) = self.open.as_mut() else { return };
        let ix = open.active;
        let entry = {
            let tab = &mut open.tabs[ix];
            if forward { tab.history.forward() } else { tab.history.back() }.cloned()
        };
        let Some(entry) = entry else { return };
        // 步进之后的这一份交给落地的标签页，后退 / 前进才在同一条链上继续
        let history = self.open.as_ref().map(|open| open.tabs[open.active].history.clone());
        self.restoring_history = true;
        self.open_note_in(entry.path.clone(), OpenIn::Auto, window, cx);
        if let (Some(history), Some(open)) = (history, self.open.as_mut()) {
            let landed = open.active;
            open.tabs[landed].history = history;
        }
        if let Some(ordinal) = entry.ordinal {
            self.navigate_note(&entry.path, tabs::Navigation::Block(ordinal), window, cx);
        }
        self.restoring_history = false;
        cx.notify();
    }

    // ---- 渲染 ----

    fn render_first_run(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let recents: Vec<AnyElement> = self
            .state
            .recent_workspaces
            .iter()
            .enumerate()
            .map(|(ix, root)| {
                let root = root.clone();
                let name = root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let hover = theme.list_hover;
                h_flex()
                    .id(("recent", ix))
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(IconName::Folder).size(px(16.)).text_color(muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(name))
                            .child(div().text_xs().text_color(muted).truncate().child(display_path(&root))),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_recent(root.clone(), window, cx)),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex().size_full().items_center().justify_center().bg(theme.background).child(
            v_flex()
                .w(px(540.))
                .gap_4()
                .child(img(branding::ICON_PATH).size(px(88.)).object_fit(ObjectFit::Contain))
                .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child("Aero"))
                .child(div().text_sm().text_color(muted).child("Workspace 是存放 Markdown 笔记的文件夹。"))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("open-workspace")
                                .primary()
                                .icon(IconName::FolderOpen)
                                .label("打开 Workspace…")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenWorkspace), cx)
                                }),
                        )
                        .child(
                            Button::new("new-workspace")
                                .outline()
                                .icon(IconName::FolderPlus)
                                .label("新建 Workspace…")
                                .on_click(|_, window, cx| window.dispatch_action(Box::new(NewWorkspace), cx)),
                        )
                        .child(
                            div().debug_selector(|| "first-run-demo-workspace".into()).child(
                                Button::new("demo-workspace")
                                    .outline()
                                    .icon(IconName::Lightbulb)
                                    .label("查看示例 Workspace")
                                    .tooltip("内置示例笔记，随程序更新")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_demo_workspace(window, cx)
                                    })),
                            ),
                        ),
                )
                .when_some(self.error.clone(), |el, err| {
                    el.child(div().text_sm().text_color(theme.danger).child(err))
                })
                .when(!recents.is_empty(), |el| {
                    el.child(div().mt_2().text_xs().text_color(muted).child("最近打开的 Workspace"))
                        .child(v_flex().children(recents))
                }),
        )
    }

    fn render_sidebar(&self, open: &WorkspaceSession, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, buttons, body): (&'static str, Vec<AnyElement>, AnyElement) = match self.sidebar_tab {
            SidebarTab::Files => ("文件", self.explorer_buttons(cx), open.tree.clone().into_any_element()),
            SidebarTab::Search => ("搜索", Vec::new(), open.search_view.clone().into_any_element()),
            SidebarTab::Tags => ("标签", Vec::new(), open.tags_view.clone().into_any_element()),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(self.render_pane_header(title, buttons, cx))
            .child(div().flex_1().min_h(px(0.)).child(body))
            .child(self.render_workspace_switcher(open, cx))
    }

    fn render_context(&self, _open: &WorkspaceSession, cx: &mut Context<Self>) -> impl IntoElement {
        let (background, border) = (cx.theme().sidebar, cx.theme().sidebar_border);
        // 大纲先拿掉，这块先空着。
        div()
            .id("context-blank")
            .debug_selector(|| "context-blank".into())
            .size_full()
            .bg(background)
            .border_l_1()
            .border_color(border)
            .when(self.mcp_review.visible, |panel| panel.child(self.render_mcp_review(cx)))
    }

    fn render_editor_layout(
        &self,
        layout: &tabs::EditorLayout,
        panes: &tabs::EditorPanes,
        open: &WorkspaceSession,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match layout {
            tabs::EditorLayout::Leaf { pane, tab: id } => {
                let side = *pane;
                let tab = open.tabs.iter().find(|tab| tab.id == *id);
                let owner = self.pane_owners.get(id).copied().unwrap_or(side);
                let body = match tab.and_then(|tab| tab.editor.as_ref()) {
                    Some(editor) if owner != side => {
                        let rows: Vec<_> = editor
                            .read(cx)
                            .mirror_fragments()
                            .into_iter()
                            .map(|(block, source)| {
                                let editor = editor.clone();
                                div()
                                    .id(("mirror-block", block.0))
                                    .debug_selector(move || format!("mirror-block:{}", block.0))
                                    .w_full()
                                    .child(editor.update(cx, |e, cx| {
                                        e.mirror_block(editor.clone(), side, block, source, cx)
                                    }))
                                    .capture_any_mouse_down(cx.listener(
                                        move |_, event: &MouseDownEvent, window, cx| {
                                            if event.button != MouseButton::Left {
                                                return;
                                            }
                                            cx.stop_propagation();
                                            let editor = editor.clone();
                                            cx.on_next_frame(window, move |_, window, cx| {
                                                cx.on_next_frame(window, move |_, window, cx| {
                                                    editor
                                                        .update(cx, |e, cx| e.focus_block(block, window, cx))
                                                })
                                            });
                                        },
                                    ))
                                    .into_any_element()
                            })
                            .collect();
                        let scroll =
                            self.pane_views.get(&side).map(|view| view.scroll.clone()).unwrap_or_default();
                        div()
                            .id(("editor-mirror", side))
                            .debug_selector(|| "editor-mirror".into())
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(v_flex().w_full().p_6().gap_3().children(rows))
                            .into_any_element()
                    }
                    Some(editor) => editor.clone().into_any_element(),
                    None if tab.and_then(|tab| tab.path(cx)).is_some() => {
                        div().p_6().child("正在读取笔记…").into_any_element()
                    }
                    None => self.render_empty_tab(open, cx).into_any_element(),
                };
                let label = if side == 0 {
                    "editor-pane-left"
                } else if side == 1 {
                    "editor-pane-right"
                } else {
                    "editor-pane-extra"
                };
                v_flex()
                    .id(("editor-pane", side))
                    .debug_selector(move || format!("editor-pane:{side}"))
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .border_t_2()
                    .border_color(if panes.active == side { cx.theme().ring } else { cx.theme().border })
                    .can_drop(|value, _, _| value.is::<tabs::TabDrag>())
                    .on_drop(cx.listener(move |this, drag: &tabs::TabDrag, window, cx| {
                        cx.stop_propagation();
                        this.assign_editor_pane(side, drag.id, window, cx);
                    }))
                    .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        if event.button == MouseButton::Left
                            && this
                                .open
                                .as_ref()
                                .and_then(|open| open.panes.as_ref())
                                .is_some_and(|panes| panes.active != side)
                        {
                            this.activate_editor_pane(side, window, cx);
                        }
                    }))
                    .child(
                        v_flex()
                            .debug_selector(move || label.into())
                            .size_full()
                            .min_w_0()
                            .min_h_0()
                            .children(self.render_note_breadcrumb(
                                open,
                                tab.and_then(|tab| tab.path(cx)).cloned(),
                                cx,
                            ))
                            .child(div().flex_1().min_h_0().child(body)),
                    )
                    .into_any_element()
            }
            tabs::EditorLayout::Split { node, vertical, fraction, first, second } => {
                let node = *node;
                let vertical = *vertical;
                let fraction = *fraction;
                let extent = std::rc::Rc::new(std::cell::Cell::new(px(0.)));
                let measured = extent.clone();
                div()
                    .flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .when(vertical, |el| el.flex_col())
                    .when(!vertical, |el| el.flex_row())
                    .on_children_prepainted(move |bounds, _, _| {
                        if let (Some(first), Some(last)) = (bounds.first(), bounds.last()) {
                            measured.set(if vertical {
                                last.bottom() - first.top()
                            } else {
                                last.right() - first.left()
                            });
                        }
                    })
                    .child(
                        div()
                            .flex_basis(relative(fraction))
                            .flex_grow(0.)
                            .flex_shrink(1.)
                            .min_w_0()
                            .min_h_0()
                            .when(vertical, |el| el.w_full())
                            .when(!vertical, |el| el.h_full())
                            .child(self.render_editor_layout(first, panes, open, cx)),
                    )
                    .child(
                        div()
                            .id(("editor-divider", node))
                            .debug_selector(move || {
                                if node == 2 {
                                    "editor-divider".into()
                                } else {
                                    format!("editor-divider:{node}")
                                }
                            })
                            .flex_none()
                            .bg(cx.theme().border)
                            .when(vertical, |el| el.h(px(tabs::PANE_DIVIDER_WIDTH)).w_full().cursor_row_resize())
                            .when(!vertical, |el| el.w(px(tabs::PANE_DIVIDER_WIDTH)).h_full().cursor_col_resize())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    this.start_pane_resize(node, vertical, fraction, extent.get(), event, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex_basis(relative(1. - fraction))
                            .flex_grow(0.)
                            .flex_shrink(1.)
                            .min_w_0()
                            .min_h_0()
                            .when(vertical, |el| el.w_full())
                            .when(!vertical, |el| el.h_full())
                            .child(self.render_editor_layout(second, panes, open, cx)),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_editor_area(&self, open: &WorkspaceSession, cx: &mut Context<Self>) -> impl IntoElement {
        let background = cx.theme().background;
        if let Some(panes) = open.panes.as_ref() {
            return self.render_editor_layout(&panes.layout, panes, open, cx);
        }
        let body = match open.editor() {
            Some(editor) => editor.clone().into_any_element(),
            None if open.tabs[open.active].path(cx).is_some() => div()
                .debug_selector(|| "note-loading".into())
                .p_6()
                .text_color(cx.theme().muted_foreground)
                .child("正在读取笔记…")
                .into_any_element(),
            None => self.render_empty_tab(open, cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(background)
            .when(!self.focus_mode, |el| el.children(self.render_breadcrumb(open, cx)))
            .child(div().flex_1().min_h(px(0.)).child(body))
            .into_any_element()
    }

    /// 专注模式下顶上的那条 2 px 指示（2.2）：保存失败、磁盘冲突或笔记被删用警示色，有未保存改动用淡色。
    fn render_focus_indicator(
        &self,
        open: &WorkspaceSession,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let editor = open.editor()?.read(cx);
        let theme = cx.theme();
        let color = if editor.needs_attention() {
            theme.danger
        } else if matches!(editor.save_state(), SaveState::Dirty | SaveState::Saving) {
            theme.muted_foreground.opacity(0.4)
        } else {
            gpui_kit::transparent_black()
        };
        Some(div().debug_selector(|| "focus-indicator".into()).flex_none().w_full().h(px(2.)).bg(color))
    }

    /// 状态栏（2.1）：workspace 名；右边索引进度、保存状态、字数。面板开关在标题栏上。
    fn render_status_bar(&self, open: &WorkspaceSession, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let root = open.workspace.root().to_path_buf();
        let path_hint = format!("{}\n点击复制路径；⌘点击在文件管理器中打开", root.display());
        let right: Vec<AnyElement> = match open.editor() {
            Some(editor) => {
                let e = editor.read(cx);
                let (label, color) = match e.save_state() {
                    SaveState::Clean => ("已保存".to_owned(), muted),
                    SaveState::Dirty => ("未保存".to_owned(), muted),
                    SaveState::Saving => ("保存中…".to_owned(), muted),
                    SaveState::Saved(at) => (format!("已保存 · {}", ago(*at)), muted),
                    SaveState::Failed(_) => ("保存失败".to_owned(), theme.danger),
                };
                let words = format!("{} 字", e.word_count());
                vec![
                    div().text_color(color).child(label).into_any_element(),
                    div().child(words).into_any_element(),
                ]
            }
            None => vec![],
        };
        let index_item: Option<AnyElement> = match open.search.read(cx).phase() {
            Phase::Opening => Some(div().child("索引：打开中…").into_any_element()),
            Phase::Syncing { done, total } => {
                Some(div().child(format!("索引中 {done}/{total}")).into_any_element())
            }
            Phase::Failed(msg) => Some(
                div()
                    .id("index-failed")
                    .text_color(theme.danger)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(msg.clone()).build(window, cx)
                    })
                    .child("索引不可用")
                    .into_any_element(),
            ),
            Phase::Idle => None,
        };
        h_flex()
            .debug_selector(|| "status-bar".into())
            .flex_none()
            .h(px(24.))
            .w_full()
            .px_3()
            .gap_3()
            .items_center()
            .justify_between()
            .text_xs()
            .text_color(muted)
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("status-workspace-path")
                    .debug_selector(|| "status-workspace-path".into())
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme.foreground))
                    .child(display_path(&root))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(path_hint.clone()).build(window, cx)
                    })
                    .on_click(move |event: &ClickEvent, _, cx| {
                        if event.modifiers().platform {
                            cx.open_with_system(&root);
                        } else {
                            cx.write_to_clipboard(ClipboardItem::new_string(root.display().to_string()));
                        }
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .items_center()
                    .children(index_item)
                    .children(right)
                    .child(self.render_mcp_status(open, cx)),
            )
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (background, foreground) = (cx.theme().background, cx.theme().foreground);
        // 标签页上已经有标题；系统的窗口菜单与调度中心仍用窗口标题
        let title = match &self.open {
            Some(open) => match open.editor() {
                Some(e) => format!("{} — Aero", e.read(cx).title()),
                None => format!("{} — Aero", display_path(open.workspace.root())),
            },
            None => "Aero".to_owned(),
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }

        let body: AnyElement = match &self.open {
            None => self.render_first_run(cx).into_any_element(),
            Some(open) => v_flex()
                .flex_1()
                .min_h(px(0.))
                .children(self.render_focus_indicator(open, cx))
                .child(self.render_columns(open, window, cx))
                .when(!self.focus_mode, |el| el.child(self.render_status_bar(open, cx)))
                .into_any_element(),
        };

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_toggle_focus_mode))
            .on_action(cx.listener(Self::on_blur_editor))
            .on_action(cx.listener(Self::on_history_back))
            .on_action(cx.listener(Self::on_history_forward))
            .when(!self.session_busy(), |el| {
                el.on_action(cx.listener(Self::on_open_workspace))
                    .on_action(cx.listener(Self::on_new_workspace))
                    .on_action(cx.listener(Self::on_close_workspace))
                    .on_action(cx.listener(Self::on_new_note))
                    .on_action(cx.listener(Self::on_import_note_copy))
                    .on_action(cx.listener(Self::on_migrate_note_hierarchy))
                    .on_action(cx.listener(Self::on_open_daily))
                    .on_action(cx.listener(Self::on_delete_note))
                    .on_action(cx.listener(Self::on_trash_note))
                    .on_action(cx.listener(Self::on_reveal_in_finder))
                    .on_action(cx.listener(Self::on_copy_note_path))
                    .on_action(cx.listener(Self::on_save_now))
                    .on_action(cx.listener(Self::on_print_note))
                    .on_action(cx.listener(|this, _: &ExportMarkdown, window, cx| {
                        this.export_note(export::Format::Markdown, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ExportHtml, window, cx| {
                        this.export_note(export::Format::Html, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ExportJson, window, cx| {
                        this.export_note(export::Format::Json, window, cx)
                    }))
                    .on_action(cx.listener(Self::on_open_search))
                    .on_action(cx.listener(Self::on_open_settings))
                    .on_action(cx.listener(Self::on_about))
                    .on_action(cx.listener(Self::on_check_updates))
                    .on_action(cx.listener(Self::on_search_settings))
                    .on_action(cx.listener(Self::on_open_files))
                    .on_action(cx.listener(Self::on_open_tags))
                    .on_action(cx.listener(Self::on_show_backlinks))
                    .on_action(cx.listener(Self::on_show_outline))
                    .on_action(cx.listener(Self::on_toggle_note_source))
                    .on_action(cx.listener(Self::on_toggle_focus_source))
                    .on_action(cx.listener(Self::on_link_preview_hover))
                    .on_action(cx.listener(Self::on_link_preview_command))
                    .on_action(cx.listener(Self::on_link_preview_off))
                    .on_action(cx.listener(Self::on_quick_open))
                    .on_action(cx.listener(Self::on_command_palette))
                    .on_action(cx.listener(Self::on_toggle_sidebar))
                    .on_action(cx.listener(Self::on_toggle_panel))
                    .on_action(cx.listener(Self::on_split_editor))
                    .on_action(cx.listener(Self::on_split_same_editor))
                    .on_action(cx.listener(Self::on_split_editor_vertical))
                    .on_action(cx.listener(Self::on_split_active_horizontal))
                    .on_action(cx.listener(Self::on_split_active_vertical))
                    .on_action(cx.listener(Self::on_close_editor_pane))
                    .on_action(cx.listener(Self::on_close_editor_split))
                    .on_action(cx.listener(Self::on_focus_other_editor))
                    .on_action(cx.listener(Self::on_new_tab))
                    .on_action(cx.listener(Self::on_close_tab))
                    .on_action(cx.listener(Self::on_close_other_tabs))
                    .on_action(cx.listener(Self::on_rename_active_tab))
                    .on_action(cx.listener(Self::on_retitle_active_tab))
                    .on_action(cx.listener(Self::on_reopen_closed_tab))
                    .on_action(cx.listener(Self::on_next_tab))
                    .on_action(cx.listener(Self::on_prev_tab))
                    .on_action(cx.listener(Self::on_activate_tab))
                    .on_action(cx.listener(Self::on_toggle_favorite))
                    .on_action(cx.listener(Self::on_toggle_favorite_note))
                    .on_action(cx.listener(Self::on_open_in_new_tab))
            })
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(self.render_title_bar(window, cx))
            .child(body)
            .when(self.workspace_menu.is_some(), |el| {
                el.capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.workspace_menu = None;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
            })
            .children(self.render_workspace_menu(cx))
            .when_some(self.quick_open.as_ref().map(|(p, _)| p.clone()), |el, picker| {
                // 遮罩 + 居中弹层（3.2）；点遮罩关闭
                el.child(deferred(
                    div()
                        .id("quick-open-overlay")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .items_start()
                        .pt(px(120.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.close_quick_open(window, cx)),
                        )
                        .child(
                            div()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(picker),
                        ),
                ))
            })
            .when(self.session_busy(), |el| {
                // Keep the note and window chrome in place while cleanup runs.
                // Editors are suspended and focus is on WorkspaceView; block pointer
                // and keyboard input so visible controls cannot start more work.
                el.capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape"
                        && let Some(control) = &this.file_control
                    {
                        control.cancel();
                    }
                    cx.stop_propagation();
                }))
                .child(deferred(
                    div()
                        .id("workspace-busy")
                        .debug_selector(|| "workspace-busy".into())
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            h_flex()
                                .gap_2()
                                .px_4()
                                .py_2()
                                .rounded_md()
                                .bg(background)
                                .border_1()
                                .border_color(cx.theme().border)
                                .shadow_md()
                                .text_sm()
                                .child(if self.rename_pending || self.file_guard.is_some() {
                                    "正在完成文件操作…"
                                } else {
                                    "正在关闭 Workspace…"
                                })
                                .when(self.file_control.is_some(), |el| {
                                    el.child(
                                        Button::new("cancel-file-operation").ghost().label("取消").on_click(
                                            cx.listener(|this, _, _, _| {
                                                if let Some(control) = &this.file_control {
                                                    control.cancel();
                                                }
                                            }),
                                        ),
                                    )
                                }),
                        ),
                ))
            })
    }
}

/// 两个路径是不是同一个目录：最近列表里存的是规范化过的路径，界面上的当前 Workspace 按实际目录比。
pub(super) fn same_root(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

/// 最近修改的笔记，作为打开 workspace 时的默认文档。
/// `dir/<name>.md`；名字不能为空、不能含路径分隔符或以 `.` 开头。
fn moved_path(
    path: &WorkspacePath,
    from: &WorkspacePath,
    to: &WorkspacePath,
    directory: bool,
) -> WorkspacePath {
    if path == from {
        return to.clone();
    }
    let roots = if directory {
        vec![(from.clone(), to.clone())]
    } else {
        [from.children_dir().zip(to.children_dir()), from.assets_dir().zip(to.assets_dir())]
            .into_iter()
            .flatten()
            .collect()
    };
    for (old, new) in roots {
        if let Some(rest) = path.as_str().strip_prefix(&format!("{old}/")) {
            return WorkspacePath::new(&format!("{new}/{rest}")).expect("mapped workspace path");
        }
    }
    path.clone()
}

fn note_path_in(dir: &str, name: &str) -> Result<WorkspacePath, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("名字不能为空".into());
    }
    if name.contains(['/', '\\']) {
        return Err("名字里不能有 / 或 \\".into());
    }
    if name.chars().any(char::is_control) {
        return Err("名字里不能有换行或控制字符".into());
    }
    if name.starts_with('.') {
        return Err("名字不能以 . 开头".into());
    }
    let file = format!("{name}.md");
    let s = if dir.is_empty() { file } else { format!("{dir}/{file}") };
    WorkspacePath::new(&s).map_err(|e| e.to_string())
}

fn most_recent_note(workspace: &Workspace) -> Option<WorkspacePath> {
    let notes = workspace.notes().ok()?;
    notes
        .into_iter()
        .filter_map(|p| workspace.stat(&p).ok().map(|(mtime, _)| (mtime, p)))
        .max_by_key(|(mtime, _)| *mtime)
        .map(|(_, p)| p)
}

/// 新 workspace 的骨架：目录、`daily/`、一篇欢迎笔记。`.aero/workspace.toml` 由 `Workspace::open` 生成。
fn create_workspace_skeleton(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root.join("daily"))?;
    let welcome = root.join("欢迎.md");
    if !welcome.exists() {
        std::fs::write(
            welcome,
            "# 欢迎使用 Aero\n\n\
             这是一个普通文件夹里的一篇普通 Markdown 文件。你可以用任何编辑器打开它。\n\n\
             - 点击任意段落开始编辑，按 Esc 回到浏览\n\
             - 按 ⏎ 新建段落，⇧⏎ 换行\n\
             - ⌘N 新建笔记，⌘S 手动保存（其实会自动保存）\n\n\
             祝写作愉快。\n",
        )?;
    }
    Ok(())
}

fn ago(at: Instant) -> String {
    let secs = at.elapsed().as_secs();
    if secs < 5 {
        "刚刚".to_owned()
    } else if secs < 60 {
        format!("{secs} 秒前")
    } else {
        format!("{} 分钟前", secs / 60)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aero_core::{Workspace, WorkspacePath};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};

    use super::{PreparedRename, SidebarTab, Tab, WorkspaceSession, WorkspaceView};
    use crate::actions::NewTab;
    use crate::backlinks::BacklinksView;
    use crate::editor::{Editor, SaveState};
    use crate::file_tree::FileTree;
    use crate::paths::PersistedState;
    use crate::search::SearchService;
    use crate::search_view::SearchView;
    use crate::tags_view::TagsView;
    use crate::watch::{Batch, WorkspaceWatcher};
    use gpui_kit::px;

    #[gpui_kit::test]
    fn settings_dialog_opens_editor_search_and_about(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;
        let (_dir, _data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_open_settings(&crate::actions::OpenSettings, window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-panel").is_some());
        assert!(cx.debug_bounds("settings-editor").is_some());
        let about = cx.debug_bounds("settings-nav-about").unwrap();
        cx.simulate_click(about.center(), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-about").is_some());
        let search = cx.debug_bounds("settings-nav-search").unwrap();
        cx.simulate_click(search.center(), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-search").is_some());
        assert!(cx.debug_bounds("search-settings-panel").is_some(), "search preferences sit inside settings");
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn theme_setting_switches_the_app_theme_and_persists(cx: &mut TestAppContext) {
        use crate::paths::ThemePreference;
        use gpui_kit::Modifiers;
        use gpui_kit::component::ActiveTheme as _;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_open_settings(&crate::actions::OpenSettings, window, cx));
        cx.run_until_parked();
        let appearance = cx.debug_bounds("settings-nav-appearance").expect("外观分组");
        cx.simulate_click(appearance.center(), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-appearance").is_some());
        let pick = |cx: &mut VisualTestContext, id: &'static str| {
            let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        };
        pick(cx, "settings-theme-dark");
        assert!(cx.update(|_, cx| cx.theme().is_dark()), "深色按钮切到深色主题");
        assert_eq!(PersistedState::load(data.path()).theme, ThemePreference::Dark);
        pick(cx, "settings-theme-light");
        assert!(!cx.update(|_, cx| cx.theme().is_dark()), "浅色按钮切回浅色主题");
        assert_eq!(PersistedState::load(data.path()).theme, ThemePreference::Light);
        pick(cx, "settings-theme-system");
        assert_eq!(PersistedState::load(data.path()).theme, ThemePreference::System);
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn appearance_steppers_and_font_input_persist_body_size_width_and_family(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_open_settings(&crate::actions::OpenSettings, window, cx));
        cx.run_until_parked();
        let appearance = cx.debug_bounds("settings-nav-appearance").expect("外观分组");
        cx.simulate_click(appearance.center(), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let click = |cx: &mut VisualTestContext, id: &'static str| {
            let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
        };
        click(cx, "settings-font-size-inc");
        assert_eq!(PersistedState::load(data.path()).body_font_size, Some(17.));
        click(cx, "settings-font-size-dec");
        click(cx, "settings-font-size-dec");
        assert_eq!(PersistedState::load(data.path()).body_font_size, Some(15.));
        click(cx, "settings-column-width-inc");
        assert_eq!(PersistedState::load(data.path()).column_width, Some(760.));
        let input = cx.debug_bounds("settings-font-family-input").expect("字体输入框");
        cx.simulate_click(input.center(), Modifiers::default());
        cx.simulate_input("Menlo");
        cx.run_until_parked();
        click(cx, "settings-font-apply");
        assert_eq!(PersistedState::load(data.path()).body_font_family.as_deref(), Some("Menlo"));
        click(cx, "settings-font-reset");
        assert_eq!(PersistedState::load(data.path()).body_font_family, None);
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    /// 打开设置 →「快捷键」→ 点「录制」→ 按下新键位。返回设置面板里的快捷键分组是否出现。
    fn open_shortcut_settings(cx: &mut VisualTestContext, workspace: &Entity<WorkspaceView>) {
        use gpui_kit::Modifiers;
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_open_settings(&crate::actions::OpenSettings, window, cx));
        cx.run_until_parked();
        let nav = cx.debug_bounds("settings-nav-shortcuts").expect("快捷键分组");
        cx.simulate_click(nav.center(), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-shortcuts").is_some());
    }

    #[gpui_kit::test]
    fn recording_a_shortcut_rebinds_it_and_persists(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        open_shortcut_settings(cx, &workspace);
        let record = cx.debug_bounds("settings-shortcut-record-quick-open").expect("快速打开的录制按钮");
        cx.simulate_click(record.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-alt-p");
        cx.run_until_parked();
        assert_eq!(
            PersistedState::load(data.path()).keybindings.get("quick-open").map(String::as_str),
            Some("alt-cmd-p"),
            "键位按录到的修饰键顺序落盘"
        );
        assert!(cx.debug_bounds("settings-shortcut-error").is_none(), "改键成功时不显示错误");
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_none(), "⌘P 已经解绑"));
        cx.simulate_keystrokes("cmd-alt-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some(), "⌘⌥P 打开快速打开"));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn resetting_a_shortcut_restores_its_default_keystroke(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        open_shortcut_settings(cx, &workspace);
        let record = cx.debug_bounds("settings-shortcut-record-quick-open").expect("快速打开的录制按钮");
        cx.simulate_click(record.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-alt-p");
        cx.run_until_parked();
        let reset = cx.debug_bounds("settings-shortcut-reset-quick-open").expect("快速打开的恢复按钮");
        cx.simulate_click(reset.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(PersistedState::load(data.path()).keybindings.is_empty());
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-alt-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_none(), "⌘⌥P 已经解绑"));
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some(), "⌘P 重新打开快速打开"));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn recording_a_conflicting_shortcut_is_rejected(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        open_shortcut_settings(cx, &workspace);
        let record = cx.debug_bounds("settings-shortcut-record-command-palette").expect("命令面板的录制按钮");
        cx.simulate_click(record.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        assert!(PersistedState::load(data.path()).keybindings.is_empty(), "冲突的键位不落盘");
        assert!(cx.debug_bounds("settings-shortcut-error").is_some(), "冲突时显示原因");
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some(), "⌘P 仍然打开快速打开"));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn startup_applies_persisted_keybindings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("mine.md"), "我的笔记\n").unwrap();
        let mut state = PersistedState::default();
        state.keybindings.insert("quick-open".into(), "alt-cmd-p".into());
        state.save(data.path());
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            WorkspaceView::new(Some(root.path().to_path_buf()), data.path().to_path_buf(), window, cx)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_none(), "⌘P 已经解绑"));
        cx.simulate_keystrokes("alt-cmd-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some(), "⌘⌥P 打开快速打开"));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn rebindable_shortcut_defaults_match_the_registered_bindings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            for shortcut in crate::actions::shortcuts() {
                for (keystrokes, _) in shortcut.defaults {
                    let action = (shortcut.action)();
                    let expected = gpui_kit::KeyBinding::load(keystrokes, action, None, false, None, cx)
                        .expect("默认键位必须能解析");
                    let name = expected.action().name();
                    assert!(
                        keymap.bindings().any(|binding| binding.action().name() == name
                            && binding.keystrokes() == expected.keystrokes()),
                        "{} 的默认键位 {keystrokes} 必须在 init 里注册",
                        shortcut.id
                    );
                }
            }
        });
    }

    #[gpui_kit::test]
    fn search_settings_dialog_is_visible_from_workspace(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace.update_in(cx, |w, window, cx| {
            w.on_search_settings(&crate::actions::OpenSearchSettings, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let visible = cx.debug_bounds("search-settings-panel");
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.semantic.read(cx).close_blocking();
            open.search.read(cx).close_blocking();
        });
        assert!(
            visible.is_some_and(|b| b.size.width > px(300.) && b.size.height > px(100.)),
            "settings must render in the real workspace"
        );
    }

    pub(super) fn open(
        cx: &mut TestAppContext,
        source: Option<&str>,
    ) -> (tempfile::TempDir, tempfile::TempDir, Entity<WorkspaceView>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let workspace = source.map(|source| {
            std::fs::write(dir.path().join("a.md"), source).unwrap();
            Arc::new(Workspace::open(dir.path()).unwrap())
        });
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let open = workspace.map(|workspace| {
                let path = WorkspacePath::new("a.md").unwrap();
                let (doc, stamp) = Editor::load(workspace.clone(), path.clone()).unwrap();
                let editor = cx.new(|cx| Editor::new(workspace.clone(), path, doc, stamp, cx));
                let tree = cx.new(|cx| FileTree::new(workspace.clone(), cx));
                let search = cx.new(|cx| SearchService::new(workspace.clone(), data.path().into(), cx));
                let semantic = cx.new(|cx| {
                    crate::semantic::SemanticService::new(workspace.clone(), data.path().into(), cx)
                });
                let search_view = cx.new(|cx| SearchView::new(search.clone(), window, cx));
                let tags_view = cx.new(|cx| TagsView::new(search.clone(), workspace.clone(), cx));
                let backlinks = cx.new(|cx| BacklinksView::new(search.clone(), cx));
                backlinks.update(cx, |v, cx| v.set_note(Some(WorkspacePath::new("a.md").unwrap()), cx));
                let images = cx
                    .new(|_| crate::render::RenderService::new(workspace.clone(), data.path().join("cache")));
                editor.update(cx, |e, cx| {
                    e.connect_link_preview(search.clone(), cx);
                    e.connect_backlinks(backlinks.clone(), cx);
                    e.connect_images(images.clone(), cx);
                });
                let watcher = cx.new(|cx| WorkspaceWatcher::new(workspace.clone(), cx));
                WorkspaceSession {
                    workspace,
                    tree,
                    tabs: vec![Tab::loaded(1, editor)],
                    active: 0,
                    panes: None,
                    closed: vec![],
                    search,
                    semantic,
                    search_view,
                    tags_view,
                    shared_backlinks: backlinks.clone(),
                    backlinks,
                    images,
                    _watcher: watcher,
                    recent: vec![],
                    _subscriptions: vec![],
                }
            });
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            WorkspaceView {
                data_dir: data.path().to_path_buf(),
                state: PersistedState::default(),
                open,
                quick_open: None,
                picker_focus: None,
                recent_commands: vec![],
                sidebar_tab: SidebarTab::Files,
                rename_pending: false,
                rename_changes: Batch::default(),
                pending_operation: None,
                operation_queue: Default::default(),
                session_closing: false,
                io_task: None,
                file_guard: None,
                file_control: None,
                sidebar_visible: true,
                panel_visible: true,
                mcp_review: Default::default(),
                sidebar_width: px(super::SIDEBAR_DEFAULT),
                panel_width: px(super::PANEL_DEFAULT),
                workspace_menu: None,
                focus_mode: false,
                restoring_history: false,
                split: None,
                references_task: None,
                references_again: false,
                next_tab_id: 1,
                tab_scroll: gpui_kit::ScrollHandle::new(),
                pane_views: std::collections::HashMap::new(),
                pane_owners: std::collections::HashMap::new(),
                tab_name_edit: None,
                window_title: String::new(),
                focus_handle,
                error: None,
                _quit_subscription: cx.on_app_quit(|_, _| async {}),
                _activation_subscription: cx.observe_window_activation(window, |_, _, _| {}),
            }
        });
        // 编辑器事件订阅与 `open_note` 一致
        workspace.update_in(cx, |w, window, cx| {
            let editor = w.open.as_ref().and_then(|o| o.editor().cloned());
            if let Some(editor) = editor {
                let sub = w.subscribe_editor(&editor, window, cx);
                w.open.as_mut().unwrap().tabs[0].subscribe(sub);
            }
            if let Some(tree) = w.open.as_ref().map(|o| o.tree.clone()) {
                let sub = w.subscribe_tree(&tree, window, cx);
                w.open.as_mut().unwrap()._subscriptions.push(sub);
            }
            if let Some(view) = w.open.as_ref().map(|o| o.backlinks.clone()) {
                let sub = w.subscribe_backlinks(&view, window, cx);
                w.open.as_mut().unwrap()._subscriptions.push(sub);
            }
            if let Some(view) = w.open.as_ref().map(|o| o.tags_view.clone()) {
                let sub = cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                    crate::tags_view::TagsViewEvent::Search(tag) => this.search_tag(tag, window, cx),
                    crate::tags_view::TagsViewEvent::Rename { old, new } => {
                        this.rename_tag(old, new, window, cx)
                    }
                });
                w.open.as_mut().unwrap()._subscriptions.push(sub);
            }
        });
        (dir, data, workspace)
    }

    #[gpui_kit::test]
    fn undo_sync_insertion_retains_the_source_identity_and_redo_reuses_it(cx: &mut TestAppContext) {
        use super::files::{Operation, SyncEdit, SyncReference};

        let target = "before after\n";
        let source = "source ^old\n";
        let (dir, _data, workspace) = open(cx, Some(target));
        std::fs::write(dir.path().join("source.md"), source).unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let destination =
            cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        workspace.update_in(cx, |w, window, cx| {
            w.request_operation(
                super::PendingOperation::File(Operation::SyncReference {
                    request: Box::new(SyncReference {
                        source: WorkspacePath::new("source.md").unwrap(),
                        source_before: source.as_bytes().to_vec(),
                        block: 0,
                        destination: WorkspacePath::new("a.md").unwrap(),
                        destination_before: target.as_bytes().to_vec(),
                        edit: SyncEdit::Insert(7..7),
                    }),
                    journal: w.data_dir.join("transactions").join(w.open.as_ref().unwrap().workspace.id()),
                }),
                window,
                cx,
            );
        });
        let ready = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none()
            })
        };
        wait_until(cx, ready);
        let source_with_id = std::fs::read(dir.path().join("source.md")).unwrap();
        let inserted = std::fs::read_to_string(dir.path().join("a.md")).unwrap();
        let doc = aero_core::Document::from_bytes(&source_with_id).unwrap();
        let document = aero_core::identity::read(&doc).unwrap().id.unwrap();
        let block = doc.blocks().roots[1].persisted_id.as_deref().unwrap();
        let reference = format!("![[id:{document}#^{block}|source]]");
        assert!(inserted.contains(&reference), "{inserted}");
        let focus = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| destination.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
            cx.run_until_parked();
        };
        focus(cx);
        cx.simulate_keystrokes("cmd-z");
        wait_until(cx, ready);
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), target);
        assert_eq!(std::fs::read(dir.path().join("source.md")).unwrap(), source_with_id);
        assert!(aero_core::block_refs::resolve(&doc, "old").is_ok());
        focus(cx);
        cx.simulate_keystrokes("cmd-shift-z");
        wait_until(cx, ready);
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), inserted);
        assert_eq!(std::fs::read(dir.path().join("source.md")).unwrap(), source_with_id);
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn import_as_copy_prompts_and_opens_a_distinct_note(cx: &mut TestAppContext) {
        let doc_id = aero_core::identity::new_document_id();
        let body = format!("---\naero: {{id: {doc_id}}}\n---\n\nbody ^old\n\n[[#^old]]\n");
        let (dir, _data, workspace) = open(cx, Some(&body));
        let external = tempfile::tempdir().unwrap();
        let source = external.path().join("a.md");
        std::fs::write(&source, &body).unwrap();
        let window = cx.windows()[0];
        {
            let cx = &mut VisualTestContext::from_window(window, cx);
            cx.update(|window, cx| {
                window.replace_root(cx, |window, cx| {
                    gpui_kit::component::Root::new(workspace.clone(), window, cx)
                });
                window.dispatch_action(Box::new(crate::actions::ImportNoteCopy), cx);
            });
        }
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![source.clone()])
        });
        let cx = &mut VisualTestContext::from_window(window, cx);
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                w.open.as_ref().unwrap().editor().is_some_and(|e| e.read(cx).path().as_str() == "a 1.md")
            })
        });
        assert_eq!(std::fs::read_to_string(&source).unwrap(), body);
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), body);
        let copy =
            aero_core::Document::from_bytes(&std::fs::read(dir.path().join("a 1.md")).unwrap()).unwrap();
        let copied_id = aero_core::identity::read(&copy).unwrap().id.unwrap();
        assert_ne!(copied_id, doc_id);
        let span = &aero_core::links::scan(&copy.to_string())[0];
        assert_eq!(span.target, format!("id:{copied_id}"));
        let fragment = span.fragment.as_deref().unwrap().strip_prefix('^').unwrap();
        assert!(aero_core::identity::is_block_id(fragment));
        assert!(aero_core::block_refs::resolve(&copy, fragment).is_ok());
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn hierarchy_move_retargets_unloaded_tabs_and_favorites_in_other_windows(cx: &mut TestAppContext) {
        let (dir, data, first) = open(cx, Some("parent\n"));
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/child.md"), "child\n").unwrap();
        std::fs::write(dir.path().join("b.md"), "other\n").unwrap();
        let first_window = cx.windows()[0];
        {
            let visual = &mut VisualTestContext::from_window(first_window, cx);
            first.update_in(visual, |w, window, cx| {
                w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx);
                w.toggle_favorite(WorkspacePath::new("a.md").unwrap(), cx);
            });
        }
        cx.run_until_parked();
        let root = dir.path().to_path_buf();
        let data_dir = data.path().to_path_buf();
        let (second, cx) =
            cx.add_window_view(move |window, cx| WorkspaceView::new(Some(root), data_dir, window, cx));
        cx.run_until_parked();
        let cx = &mut VisualTestContext::from_window(first_window, cx);
        first.update_in(cx, |w, window, cx| {
            w.move_entry(
                WorkspacePath::new("a.md").unwrap(),
                WorkspacePath::new("new.md").unwrap(),
                window,
                cx,
            );
        });
        wait_until(cx, |cx| cx.update(|_, cx| !first.read(cx).rename_pending));
        cx.update(|_, cx| {
            let other = second.read(cx);
            assert!(
                other
                    .open
                    .as_ref()
                    .unwrap()
                    .tabs
                    .iter()
                    .any(|tab| tab.path(cx).is_some_and(|path| path.as_str() == "new.md"))
            );
            assert_eq!(other.favorites(), vec![WorkspacePath::new("new.md").unwrap()]);
            other.open.as_ref().unwrap().search.read(cx).close_blocking();
            first.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking();
        });
        assert!(dir.path().join("new/child.md").is_file());
    }

    #[gpui_kit::test]
    fn hierarchy_migration_requires_confirmation_and_retargets_editor_through_undo_redo(
        cx: &mut TestAppContext,
    ) {
        let id = aero_core::identity::new_document_id();
        let parent_bytes = format!("---\naero: {{id: {id}}}\n---\n[child](child.md)\n");
        let (dir, _data, workspace) = open(cx, Some(&parent_bytes));
        let child_bytes = format!("---\naero: {{parent: {id}, order: 1024}}\n---\n[parent](a.md)\n");
        std::fs::write(dir.path().join("child.md"), &child_bytes).unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx))
        });
        workspace
            .update_in(cx, |w, window, cx| w.open_note(WorkspacePath::new("child.md").unwrap(), window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace
                    .read(cx)
                    .open
                    .as_ref()
                    .unwrap()
                    .editor()
                    .is_some_and(|editor| editor.read(cx).path().as_str() == "child.md")
            })
        });
        let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        let preview = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.dispatch_action(Box::new(crate::actions::MigrateNoteHierarchy), cx)
            });
            wait_until(cx, |cx| {
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.debug_bounds("hierarchy-confirm").is_some()
            });
        };
        preview(cx);
        assert_eq!(std::fs::read_to_string(dir.path().join("child.md")).unwrap(), child_bytes);
        assert!(!dir.path().join("a").exists());
        let cancel = cx.debug_bounds("hierarchy-cancel").unwrap().center();
        cx.simulate_click(cancel, gpui_kit::Modifiers::default());
        cx.run_until_parked();
        assert!(!dir.path().join("a").exists());
        preview(cx);
        let confirm = cx.debug_bounds("hierarchy-confirm").unwrap().center();
        cx.simulate_click(confirm, gpui_kit::Modifiers::default());
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && editor.read(cx).path().as_str() == "a/child.md"
            })
        });
        assert!(!editor.read_with(cx, |editor, _| editor.is_deleted()));
        let token = editor.read_with(cx, |editor, _| editor.history_transaction(false).unwrap().to_owned());
        workspace.update_in(cx, |w, window, cx| w.request_history(&token, false, window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && editor.read(cx).path().as_str() == "child.md"
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("child.md")).unwrap(), child_bytes);
        assert!(!dir.path().join("a").exists());
        workspace.update_in(cx, |w, window, cx| w.request_history(&token, true, window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && editor.read(cx).path().as_str() == "a/child.md"
            })
        });
        assert_eq!(workspace.read_with(cx, |w, _| w.open.as_ref().unwrap().tabs.len()), 2);
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn undo_child_creation_closes_removed_tab_and_parent_can_redo(cx: &mut TestAppContext) {
        let parent_id = aero_core::identity::new_document_id();
        let original = format!("---\naero: {{id: {parent_id}}}\n---\n\nbefore\n\n/子文档\n\nafter\n");
        let (dir, _data, workspace) = open(cx, Some(&original));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let parent = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        let sibling = |title: &str, order: &str| {
            format!("---\ntitle: {title}\naero: {{parent: {parent_id}{order}}}\n---\n\n正文\n")
        };
        let ordered = sibling("Z", ", order: 2048");
        let legacy2 = sibling("Note 2", "");
        let legacy10 = sibling("Note 10", "");
        std::fs::create_dir(dir.path().join("a")).unwrap();
        for (name, body) in [("ordered.md", &ordered), ("legacy2.md", &legacy2), ("legacy10.md", &legacy10)] {
            std::fs::write(dir.path().join("a").join(name), body).unwrap();
        }
        std::fs::write(dir.path().join("b.md"), "unrelated\n").unwrap();
        workspace.update_in(cx, |w, window, cx| {
            w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx);
            w.open_note(WorkspacePath::new("a.md").unwrap(), window, cx);
        });
        cx.run_until_parked();
        let command = original.find("/子文档").unwrap();
        workspace.update_in(cx, |w, window, cx| {
            w.request_operation(
                super::PendingOperation::File(super::files::Operation::CreateChild {
                    parent: WorkspacePath::new("a.md").unwrap(),
                    before: original.as_bytes().to_vec(),
                    range: command..command + "/子文档".len(),
                    journal: w.data_dir.join("transactions").join(w.open.as_ref().unwrap().workspace.id()),
                }),
                window,
                cx,
            );
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy()
                    && w.open.as_ref().unwrap().editor().is_some_and(|e| e.read(cx).path().as_str() != "a.md")
            })
        });
        let child = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        let child_path = child.read_with(cx, |e, _| e.path().clone());
        let created_parent = std::fs::read(dir.path().join("a.md")).unwrap();
        let created_child = std::fs::read(dir.path().join(child_path.as_str())).unwrap();
        let created_legacy2 = std::fs::read(dir.path().join("a/legacy2.md")).unwrap();
        let created_legacy10 = std::fs::read(dir.path().join("a/legacy10.md")).unwrap();
        let relation_order = |bytes: &[u8]| {
            let doc = aero_core::Document::from_bytes(bytes).unwrap();
            aero_core::identity::read(&doc).unwrap().order.unwrap()
        };
        assert_eq!(std::fs::read(dir.path().join("a/ordered.md")).unwrap(), ordered.as_bytes());
        assert_eq!(relation_order(&created_legacy2), 3072);
        assert_eq!(relation_order(&created_legacy10), 4096);
        assert_eq!(relation_order(&created_child), 5120);
        assert_eq!(child_path.as_str(), "a/未命名.md");
        let selector = "file-tree-note:a/未命名.md";
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds(selector).is_some()
        });
        let mut row = |name| cx.debug_bounds(name).unwrap();
        assert!(row("file-tree-note:a/legacy10.md").bottom() <= row(selector).top());
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(workspace.read(cx).sidebar_tab, SidebarTab::Files);
            assert_eq!(open.tree.read(cx).selected(), Some(&child_path));
        });
        cx.update(|window, cx| {
            child.update(cx, |e, cx| window.focus(&gpui_kit::Focusable::focus_handle(e, cx), cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-z");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).session_busy()));
        assert!(!dir.path().join(child_path.as_str()).exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), original);
        assert_eq!(std::fs::read(dir.path().join("a/legacy2.md")).unwrap(), legacy2.as_bytes());
        assert_eq!(std::fs::read(dir.path().join("a/legacy10.md")).unwrap(), legacy10.as_bytes());
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.tabs.len(), 2, "undo removes only the internally deleted child tab");
            assert_eq!(open.editor(), Some(&parent));
            assert!(!parent.read(cx).is_deleted());
        });
        // Deferred observers may still own the closed child entity. It must
        // already be retired from active transaction participants.
        cx.update(|window, cx| parent.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-shift-z");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).session_busy()));
        assert_eq!(std::fs::read(dir.path().join("a.md")).unwrap(), created_parent);
        assert_eq!(std::fs::read(dir.path().join(child_path.as_str())).unwrap(), created_child);
        assert_eq!(std::fs::read(dir.path().join("a/legacy2.md")).unwrap(), created_legacy2);
        assert_eq!(std::fs::read(dir.path().join("a/legacy10.md")).unwrap(), created_legacy10);
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "unrelated\n");
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.tree.read(cx).operation_error(), None);
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn queued_file_operation_survives_undo_removing_an_open_document(cx: &mut TestAppContext) {
        use super::{PendingOperation, files::Operation};
        use aero_core::transaction::FileChange;
        let (dir, _data, workspace) = open(cx, Some("parent\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let token = aero_core::identity::new_block_id();
        let parent_id = aero_core::identity::new_document_id();
        let child_id = aero_core::identity::new_document_id();
        workspace.update_in(cx, |w, window, cx| {
            w.request_operation(PendingOperation::File(Operation::Transaction {
                token: token.clone(),
                changes: vec![
                    FileChange { path: WorkspacePath::new("a.md").unwrap(), before: Some(b"parent\n".to_vec()), after: Some(format!("---\naero:\n  id: {parent_id}\n---\n\nparent with child\n").into_bytes()) },
                    FileChange { path: WorkspacePath::new("child.md").unwrap(), before: None, after: Some(format!("---\naero:\n  id: {child_id}\n  parent: {parent_id}\n  order: 1024\n---\n\n").into_bytes()) },
                ],
                history_changes: None, direction: None, open: Some(WorkspacePath::new("child.md").unwrap()),
                journal: w.data_dir.join("transactions").join(w.open.as_ref().unwrap().workspace.id()),
            }), window, cx);
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy()
                    && w.open
                        .as_ref()
                        .unwrap()
                        .editor()
                        .is_some_and(|e| e.read(cx).path().as_str() == "child.md")
            })
        });
        workspace.update_in(cx, |w, window, cx| {
            assert_eq!(
                w.open.as_ref().unwrap().editor().unwrap().read(cx).history_transaction(false),
                Some(token.as_str())
            );
            w.request_history(&token, false, window, cx);
            w.request_operation(
                PendingOperation::File(Operation::Create {
                    directory: String::new(),
                    base: "queued".into(),
                    unique: true,
                    text: "queued body\n".into(),
                }),
                window,
                cx,
            );
            assert_eq!(w.operation_queue.len(), 1);
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none() && w.operation_queue.is_empty()
            })
        });
        assert!(!dir.path().join("child.md").exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "parent\n");
        assert!(
            dir.path().join("queued.md").exists(),
            "accepted operation must not be cancelled by an internally deleted editor awaiting tab closure"
        );
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    /// Moving and repeated pasting share workspace history from either participant.
    #[gpui_kit::test]
    fn block_cut_paste_shares_history_and_second_paste_is_a_copy(cx: &mut TestAppContext) {
        let document = aero_core::identity::new_document_id();
        let block = aero_core::identity::new_block_id();
        let original = format!("---\naero:\n  id: {document}\n---\n\nmove me ^{block}\n\nremaining\n");
        let (dir, _data, workspace) = open(cx, Some(&original));
        std::fs::write(dir.path().join("b.md"), "destination\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let source = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape cmd-x");
        assert!(
            !source.read_with(cx, |e, _| e.reference_snapshot().1.text().to_string()).contains("move me")
        );
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-right");
        cx.simulate_input(" modified");
        let restored_source = original.replace("remaining", "remaining modified");
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx))
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace
                    .read(cx)
                    .open
                    .as_ref()
                    .unwrap()
                    .editor()
                    .is_some_and(|e| e.read(cx).path().as_str() == "b.md")
            })
        });
        let destination =
            cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        wait_until(cx, |_| std::fs::read_to_string(dir.path().join("a.md")).unwrap() == restored_source);
        let paste_count = std::rc::Rc::new(std::cell::Cell::new(0));
        let _pastes = cx.update(|_, cx| {
            let count = paste_count.clone();
            cx.subscribe(&destination, move |_, event, _| {
                if matches!(event, crate::editor::EditorEvent::TransactionRequested(_)) {
                    count.set(count.get() + 1);
                }
            })
        });
        cx.update(|window, cx| destination.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-v");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        let pasted = std::fs::read_to_string(dir.path().join("b.md")).unwrap();
        assert!(pasted.contains(&format!("move me ^{block}")), "{pasted}");
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_note(WorkspacePath::new("a.md").unwrap(), window, cx))
        });
        cx.run_until_parked();
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-z");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), restored_source);
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "destination\n");
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-shift-z");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), pasted);
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx))
        });
        cx.run_until_parked();
        cx.update(|window, cx| destination.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-v");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        let copied = std::fs::read_to_string(dir.path().join("b.md")).unwrap();
        assert_eq!(paste_count.get(), 2, "both keyboard pastes reach the editor");
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.tree.read(cx).operation_error(), None);
        });
        assert_eq!(copied.matches("move me").count(), 2, "{copied}");
        assert_eq!(copied.matches(&block).count(), 1, "second paste gets a fresh ID");
        for _ in 0..2 {
            cx.update(|window, cx| destination.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
            cx.run_until_parked();
            cx.simulate_keystrokes("cmd-z");
            wait_until(cx, |cx| {
                cx.update(|_, cx| {
                    !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
                })
            });
        }
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), restored_source);
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "destination\n");
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_note(WorkspacePath::new("a.md").unwrap(), window, cx))
        });
        cx.run_until_parked();
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(source.read_with(cx, |e, _| e.reference_snapshot().1.text().to_string()), original);
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn failed_move_restores_cut_and_next_paste_gets_new_identity(cx: &mut TestAppContext) {
        let block = aero_core::identity::new_block_id();
        let original = format!(
            "---\naero:\n  id: {}\n---\n\nmove me ^{block}\n\nremaining\n",
            aero_core::identity::new_document_id()
        );
        let (dir, _data, workspace) = open(cx, Some(&original));
        let target_path = dir.path().join("b.md");
        std::fs::write(&target_path, "destination\n").unwrap();
        let writable = std::fs::metadata(&target_path).unwrap().permissions();
        let mut readonly = writable.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&target_path, readonly).unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let source = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape cmd-x");
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx))
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace
                    .read(cx)
                    .open
                    .as_ref()
                    .unwrap()
                    .editor()
                    .is_some_and(|e| e.read(cx).path().as_str() == "b.md")
            })
        });
        let target = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        cx.update(|window, cx| target.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-right");
        cx.simulate_input(" draft");
        cx.simulate_keystrokes("cmd-v");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        assert_eq!(source.read_with(cx, |e, _| e.reference_snapshot().1.text().to_string()), original);
        cx.executor().advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        wait_until(cx, |_| std::fs::read_to_string(dir.path().join("a.md")).unwrap() == original);
        assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "destination\n");
        assert_eq!(target.read_with(cx, |e, _| e.index_snapshot().1), "destination draft\n");
        std::fs::set_permissions(&target_path, writable).unwrap();
        cx.update(|window, cx| target.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-v");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                !workspace.read(cx).session_busy() && workspace.read(cx).pending_operation.is_none()
            })
        });
        let copied = std::fs::read_to_string(&target_path).unwrap();
        assert!(copied.contains("move me"), "{copied}");
        assert!(!copied.contains(&block), "invalidated token must paste as a copy");
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), original);
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn move_conflict_keeps_external_file_and_frozen_local_draft(cx: &mut TestAppContext) {
        let original = "move me\n\nremaining\n";
        let (dir, _data, workspace) = open(cx, Some(original));
        let path = WorkspacePath::new("b.md").unwrap();
        let target_file = dir.path().join(path.as_str());
        std::fs::write(&target_file, "destination\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let source = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        cx.update(|window, cx| source.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape cmd-x");
        workspace.update_in(cx, |w, window, cx| w.open_note(path.clone(), window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().editor().is_some_and(|e| e.read(cx).path() == &path)
            })
        });
        let target = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        cx.update(|window, cx| target.update(cx, |e, cx| e.test_focus_unit(0, window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-right");
        cx.simulate_input(" draft");
        std::fs::write(&target_file, "external replacement\n").unwrap();
        cx.simulate_keystrokes("cmd-v");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none()
            })
        });
        cx.executor().advance_clock(std::time::Duration::from_millis(750));
        wait_until(cx, |cx| {
            target
                .read_with(cx, |editor, _| matches!(editor.save_state(), crate::editor::SaveState::Failed(_)))
        });
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "external replacement\n");
        assert_eq!(target.read_with(cx, |editor, _| editor.index_snapshot().1), "destination draft\n");
        assert_eq!(
            source.read_with(cx, |editor, _| editor.reference_snapshot().1.text().to_string()),
            original
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), original);
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn tag_sidebar_nests_and_clicks_through_to_search(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("hello #rust\n"));
        std::fs::write(dir.path().join("b.md"), "tools #rust/cli\n").unwrap();
        std::fs::write(dir.path().join("c.md"), "笔记 #中文\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (search, tags) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.search.clone(), open.tags_view.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        cx.update(|_, cx| {
            search.update(cx, |s, cx| {
                s.note_changed(WorkspacePath::new("b.md").unwrap(), cx);
                s.note_changed(WorkspacePath::new("c.md").unwrap(), cx);
            });
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let labels = tags.read(cx).labels();
                labels.iter().any(|(p, c, _)| p == "rust" && *c >= 2)
                    && labels.iter().any(|(p, _, d)| p == "rust/cli" && *d == 1)
                    && labels.iter().any(|(p, _, _)| p == "中文")
            })
        });
        workspace.update_in(cx, |w, window, cx| w.on_open_tags(&crate::actions::OpenTags, window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("tags-tree").is_some());
        assert!(cx.debug_bounds("tag-row:rust/cli").is_some());
        let row = cx.debug_bounds("tag-row:rust/cli").unwrap();
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(workspace.read(cx).sidebar_tab, SidebarTab::Search);
            let view = open.search_view.read(cx);
            assert_eq!(view.query(), "tag:#rust/cli");
            assert_eq!(view.hits().len(), 1);
            assert_eq!(view.hits()[0].path.as_str(), "b.md");
        });
        workspace.update_in(cx, |w, window, cx| w.on_open_tags(&crate::actions::OpenTags, window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let parent = cx.debug_bounds("tag-row:rust").unwrap();
        cx.simulate_click(parent.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = workspace.read(cx).open.as_ref().unwrap().search_view.read(cx);
            assert_eq!(view.query(), "tag:#rust");
            let mut paths: Vec<_> = view.hits().iter().map(|h| h.path.as_str()).collect();
            paths.sort();
            assert_eq!(paths, ["a.md", "b.md"]);
        });
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    /// 标签重命名（4.4）：front matter 与行内标签一起改，读不懂的属性原样留着并给出提示，撤销能整体回退。
    #[gpui_kit::test]
    fn tag_rename_rewrites_front_matter_and_inline_tags_and_undoes(cx: &mut TestAppContext) {
        use super::{PendingOperation, files::Operation};
        let (dir, _data, workspace) = open(cx, Some("---\ntags:\n  - rust\n---\n\n正文 #rust\n"));
        std::fs::write(dir.path().join("b.md"), "tools #rust/cli\n").unwrap();
        std::fs::write(dir.path().join("c.md"), "---\ntags:\n  nested: rust\n---\n\n正文 #rust\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let token = aero_core::identity::new_block_id();
        workspace.update_in(cx, |w, window, cx| {
            w.request_operation(
                PendingOperation::File(Operation::TagRename {
                    token: token.clone(),
                    old: "rust".into(),
                    new: "systems".into(),
                    journal: w.data_dir.join("transactions").join(w.open.as_ref().unwrap().workspace.id()),
                }),
                window,
                cx,
            );
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none()
            })
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "---\ntags:\n  - systems\n---\n\n正文 #systems\n"
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "tools #rust/cli\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("c.md")).unwrap(),
            "---\ntags:\n  nested: rust\n---\n\n正文 #systems\n",
            "读不懂的 tags 原样留着，行内标签照改"
        );
        workspace.update_in(cx, |w, window, cx| w.request_history(&token, false, window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none()
            })
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "---\ntags:\n  - rust\n---\n\n正文 #rust\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("c.md")).unwrap(),
            "---\ntags:\n  nested: rust\n---\n\n正文 #rust\n"
        );
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    /// 标签树里对一行发起重命名：输入框接焦点，⏎ 之后全库改写落盘。
    #[gpui_kit::test]
    fn tag_row_rename_rewrites_the_workspace(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("hello #rust\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let tags = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().tags_view.clone());
        wait_until(cx, |cx| {
            cx.update(|_, cx| tags.read(cx).labels().iter().any(|(path, _, _)| path == "rust"))
        });
        workspace.update_in(cx, |w, window, cx| w.on_open_tags(&crate::actions::OpenTags, window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::actions::RenameTag("rust".into())), cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("tag-rename-input").is_some(), "重命名输入框没画出来");
        cx.simulate_input("systems");
        cx.simulate_keystrokes("enter");
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let w = workspace.read(cx);
                !w.session_busy() && w.pending_operation.is_none()
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "hello #systems\n");
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn print_markup_uses_rendered_content_and_only_workspace_images(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Title\n\n**bold**\n"));
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(dir.path().join("a.assets/image.png"))
            .unwrap();
        let source = "# Title\n\n**bold**\n\n| A | B |\n| --- | --- |\n| one | two |\n\n![local](a.assets/image.png)\n\n![remote](https://example.com/a.png)\n";
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            let html = super::export::print_markup(
                &open.workspace,
                &WorkspacePath::new("a.md").unwrap(),
                source,
                cx.text_system().clone(),
            )
            .unwrap();
            assert!(html.contains("<h1>Title</h1>") && html.contains("<strong>bold</strong>"));
            assert!(html.contains("<table>") && html.contains("<td>two</td>"));
            assert!(html.contains("data:image/png;base64,"));
            assert!(!html.contains("https://example.com"));
            assert!(html.contains("remote"));
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn print_markup_resolves_unicode_encoded_attachment_paths(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("body\n"));
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(dir.path().join("a.assets/图片.png"))
            .unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            let html = super::export::print_markup(
                &open.workspace,
                &WorkspacePath::new("a.md").unwrap(),
                "![本地](a.assets/图片.png)\n",
                cx.text_system().clone(),
            )
            .unwrap();
            assert!(html.contains("data:image/png;base64,"), "{html}");
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn print_markup_renders_math_mermaid_and_local_pdf_pages_without_changing_notes(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("body\n"));
        std::fs::write(dir.path().join("page.pdf"), crate::render::two_page_pdf()).unwrap();
        let source = "# Title\n\ninline $x^2$ formula\n\n$$\\frac{a}{b}$$\n\n```mermaid\nflowchart LR\nA --> B\n```\n\n![[page.pdf#page=2]]\n";
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            let html = super::export::print_markup(
                &open.workspace,
                &WorkspacePath::new("a.md").unwrap(),
                source,
                cx.text_system().clone(),
            )
            .unwrap();
            assert_eq!(html.matches("data:image/png;base64,").count(), 4, "公式、图表和 PDF 页面应离线渲染");
            use base64::Engine as _;
            for encoded in html.split("data:image/png;base64,").skip(1) {
                let encoded = encoded.split('"').next().unwrap();
                let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
                let image = image::load_from_memory(&bytes).unwrap();
                assert!(image.width() <= 480, "实际 PNG 也必须限定纸张宽度：{}", image.width());
            }
            assert!(html.contains("inline") && html.contains("formula"));
            assert!(!html.contains("flowchart LR") && !html.contains("![[page.pdf"));
            assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "body\n");
            open.search.read(cx).close_blocking();
        });
    }

    #[test]
    fn print_parts_preserve_table_rows_and_cell_markup_for_native_layout() {
        let html = "<h1>T</h1><table><thead><tr><th>A</th><th><strong>B</strong></th></tr></thead><tbody><tr><td>one</td><td>two</td></tr></tbody></table><p>end</p>";
        let parts = super::export::print_parts(html);
        assert_eq!(parts.len(), 3);
        let super::export::PrintPart::Table(rows) = &parts[1] else {
            panic!("表格必须交给原生行列排版");
        };
        assert_eq!(rows, &[vec!["A", "<strong>B</strong>"], vec!["one", "two"]]);
    }

    #[gpui_kit::test]
    fn print_command_is_available_for_an_open_note(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, Some("print source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            let commands = workspace.read(cx).available_commands(window, cx);
            assert!(commands.iter().any(|command| command.id == "print-note"), "打开笔记后应提供打印入口");
            workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn gui_export_uses_the_unsaved_snapshot_and_cancellation_writes_nothing(cx: &mut TestAppContext) {
        let original = "# 标题\n\nbody\n";
        let (dir, _data, workspace) = open(cx, Some(original));
        let output = tempfile::tempdir().unwrap();
        let window = cx.windows()[0];
        {
            let cx = &mut VisualTestContext::from_window(window, cx);
            cx.update(|window, cx| {
                window.replace_root(cx, |window, cx| {
                    gpui_kit::component::Root::new(workspace.clone(), window, cx)
                });
                workspace
                    .read(cx)
                    .open
                    .as_ref()
                    .unwrap()
                    .editor()
                    .cloned()
                    .unwrap()
                    .update(cx, |editor, cx| editor.test_focus_unit(1, window, cx));
            });
            cx.simulate_input(" dirty");
        }
        for (format, filename) in [
            (super::export::Format::Html, "a.html"),
            (super::export::Format::Markdown, "a.md"),
            (super::export::Format::Json, "a.json"),
        ] {
            let target = output.path().join(filename);
            {
                let visual = &mut VisualTestContext::from_window(window, cx);
                workspace.update_in(visual, |w, window, cx| w.export_note(format, window, cx));
            }
            assert!(cx.did_prompt_for_new_path(), "导出应让用户选择路径");
            cx.simulate_new_path_selection(|_| Some(target.clone()));
            let visual = &mut VisualTestContext::from_window(window, cx);
            wait_until(visual, |_| target.exists());
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(text.contains("body dirty"), "导出当前缓冲而不是旧磁盘内容：{text}");
            if filename == "a.html" {
                assert!(text.contains("<!doctype html>") && text.contains("<h1>标题</h1>"));
            } else if filename == "a.json" {
                let json: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(json["path"], "a.md");
                assert!(json["blocks"].is_array());
            }
        }
        {
            let visual = &mut VisualTestContext::from_window(window, cx);
            workspace.update_in(visual, |w, window, cx| {
                w.export_note(super::export::Format::Markdown, window, cx)
            });
        }
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            original,
            "导出不保存或改写原笔记"
        );
        {
            let visual = &mut VisualTestContext::from_window(window, cx);
            workspace.update_in(visual, |w, window, cx| {
                w.export_note(super::export::Format::Markdown, window, cx)
            });
        }
        cx.simulate_new_path_selection(|_| Some(dir.path().join("a.md")));
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), original, "不能导出覆盖原笔记");
        cx.update(|cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn clicking_an_unlinked_mention_opens_and_highlights_its_source(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("---\ntitle: Rust 笔记\n---\n\n正文\n"));
        std::fs::write(dir.path().join("b.md"), "第一段\n\n我喜欢 Rust 笔记。\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let tab = cx.debug_bounds("references-tab-mentions").expect("文末的未链接提及入口");
        cx.simulate_click(tab.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("mention-0").expect("来源笔记的提及行");
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().editor().is_some_and(|editor| {
                    editor.read(cx).path().as_str() == "b.md" && editor.read(cx).highlighted_block().is_some()
                })
            })
        });
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            let editor = open.editor().unwrap().read(cx);
            assert_eq!(editor.path().as_str(), "b.md");
            open.search.read(cx).close_blocking();
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.md")).unwrap(),
            "第一段\n\n我喜欢 Rust 笔记。\n",
            "点击不改正文"
        );
    }

    #[gpui_kit::test]
    fn local_graph_tab_opens_a_neighbor_and_recenters_on_it(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("[[b]]\n"));
        std::fs::write(dir.path().join("b.md"), "[[a]]\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace
            .update_in(cx, |w, window, cx| w.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let tab = cx.debug_bounds("references-tab-graph").expect("局部图谱入口");
        cx.simulate_click(tab.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let neighbor = cx.debug_bounds("graph-node:b.md").expect("一跳邻居节点");
        assert!(cx.debug_bounds("graph-center:a.md").is_some());
        cx.simulate_click(neighbor.center(), gpui_kit::Modifiers::default());
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace
                    .read(cx)
                    .open
                    .as_ref()
                    .unwrap()
                    .editor()
                    .is_some_and(|editor| editor.read(cx).path().as_str() == "b.md")
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("graph-center:b.md").is_some(), "点邻居后仍显示图谱并以新笔记为中心");
        assert!(cx.debug_bounds("graph-node:a.md").is_some());
        assert!(cx.debug_bounds("graph-center:a.md").is_none());
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    fn show_test_local_graph(workspace: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let tab = cx.debug_bounds("references-tab-graph").unwrap().center();
        cx.simulate_click(tab, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui_kit::test]
    fn local_graph_node_drag_changes_position_without_opening_a_note(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point};
        let (dir, _data, workspace) = open(cx, Some("[[b]]\n"));
        std::fs::write(dir.path().join("b.md"), "[[a]]\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        show_test_local_graph(&workspace, cx);
        let before = cx.debug_bounds("graph-node:b.md").unwrap();
        let from = before.center();
        let to = from + point(px(-50.), px(30.));
        cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Default::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after = cx.debug_bounds("graph-node:b.md").unwrap();
        assert!((after.left() - before.left() + px(50.)).abs() <= px(2.), "节点应该跟随拖动");
        assert!((after.top() - before.top() - px(30.)).abs() <= px(2.));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "a.md", "拖动不是点击跳转");
            open.search.read(cx).close_blocking();
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "[[b]]\n");
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "[[a]]\n");
    }

    #[gpui_kit::test]
    fn local_graph_depth_and_zoom_controls_update_the_visible_graph(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("[[b]]\n"));
        std::fs::write(dir.path().join("b.md"), "[[c]]\n").unwrap();
        std::fs::write(dir.path().join("c.md"), "[[d]]\n").unwrap();
        std::fs::write(dir.path().join("d.md"), "正文\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        show_test_local_graph(&workspace, cx);
        assert!(cx.debug_bounds("graph-node:c.md").is_some(), "默认两跳");
        let depth = cx.debug_bounds("graph-depth-1").expect("可选择一跳").center();
        cx.simulate_click(depth, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("graph-node:c.md").is_none());
        let before = cx.debug_bounds("graph-node:b.md").unwrap();
        let center = cx.debug_bounds("graph-center:a.md").unwrap().center();
        let zoom = cx.debug_bounds("graph-zoom-in").expect("放大入口").center();
        cx.simulate_click(zoom, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after = cx.debug_bounds("graph-node:b.md").unwrap();
        assert!(
            (after.center().x - center.x).abs() > (before.center().x - center.x).abs(),
            "放大应改变节点间距"
        );
        let reset = cx.debug_bounds("graph-reset").unwrap().center();
        cx.simulate_click(reset, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let restored = cx.debug_bounds("graph-node:b.md").unwrap();
        assert!((restored.left() - before.left()).abs() <= px(1.));
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn local_graph_command_wheel_zooms_and_plain_wheel_scrolls_the_document(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point};
        let source =
            format!("{}[[b]]\n", (0..20).map(|index| format!("Paragraph {index}.\n\n")).collect::<String>());
        let (dir, _data, workspace) = open(cx, Some(&source));
        std::fs::write(dir.path().join("b.md"), "正文\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        show_test_local_graph(&workspace, cx);
        let before = cx.debug_bounds("graph-node:b.md").unwrap();
        let frame = cx.debug_bounds("local-graph").unwrap();
        let viewport = cx.update(|window, _| window.viewport_size());
        assert!(
            frame.center().y >= px(0.) && frame.center().y < viewport.height,
            "滚轮必须落在可见图谱内：{frame:?}, viewport {viewport:?}"
        );
        cx.simulate_event(ScrollEvent {
            position: frame.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(50.))),
            modifiers: Modifiers { platform: true, ..Default::default() },
            touch_phase: TouchPhase::Started,
            source: gpui_kit::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let zoomed = cx.debug_bounds("graph-node:b.md").unwrap();
        assert!(zoomed.left() > before.left(), "⌘ + 滚轮应缩放节点间距");
        let frame = cx.debug_bounds("local-graph").unwrap();
        cx.simulate_event(ScrollEvent {
            position: frame.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(40.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Started,
            source: gpui_kit::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            (cx.debug_bounds("graph-node:b.md").unwrap().left() - zoomed.left()).abs() <= px(1.),
            "普通滚轮不缩放"
        );
        assert!(cx.debug_bounds("local-graph").unwrap().top() > frame.top(), "普通滚轮应交给文档滚动");
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), source);
    }

    #[gpui_kit::test]
    fn local_graph_opening_a_node_resets_the_previous_viewport(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("[b](b.md)\n"));
        std::fs::write(dir.path().join("b.md"), "[a](a.md)\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        show_test_local_graph(&workspace, cx);
        let initial = cx.debug_bounds("graph-node:b.md").unwrap();
        let zoom = cx.debug_bounds("graph-zoom-in").unwrap().center();
        cx.simulate_click(zoom, Default::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let target = cx.debug_bounds("graph-node:b.md").unwrap().center();
        cx.simulate_click(target, Default::default());
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx).path().as_str() == "b.md"
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("graph-center:b.md").is_some());
        assert!(
            (cx.debug_bounds("graph-node:a.md").unwrap().left() - initial.left()).abs() <= px(1.),
            "新中心重置缩放与布局"
        );
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    /// 编辑器里点正文标签：侧栏切到搜索，查询就是那个标签。
    #[gpui_kit::test]
    fn body_tag_click_in_the_editor_searches_that_tag(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("hello #rust\n"));
        std::fs::write(dir.path().join("b.md"), "tools #rust/cli\n").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (search, editor) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.search.clone(), open.editor().cloned().unwrap())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        cx.update(|_, cx| {
            search.update(cx, |s, cx| s.note_changed(WorkspacePath::new("b.md").unwrap(), cx));
            editor.update(cx, |_, cx| cx.emit(crate::editor::EditorEvent::TagClicked { tag: "rust".into() }));
        });
        cx.run_until_parked();
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(workspace.read(cx).sidebar_tab, SidebarTab::Search);
            let open = workspace.read(cx).open.as_ref().unwrap();
            let view = open.search_view.read(cx);
            assert_eq!(view.query(), "tag:#rust");
            let mut paths: Vec<_> = view.hits().iter().map(|h| h.path.as_str()).collect();
            paths.sort();
            assert_eq!(paths, ["a.md", "b.md"]);
        });
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    /// 索引线程是真线程：真实等待直到条件成立（最多 20 s）。
    pub(super) fn wait_until(cx: &mut VisualTestContext, mut ok: impl FnMut(&mut VisualTestContext) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if ok(cx) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "condition not met within 20 s");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    /// 没有可恢复的库时停在 Workspace 选择页，示例 Workspace 要用户自己点；点了才准备并停在欢迎页。
    #[gpui_kit::test]
    fn startup_stays_on_the_library_chooser_until_the_demo_workspace_is_picked(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let (workspace, cx) =
            cx.add_window_view(|window, cx| WorkspaceView::new(None, data.path().to_path_buf(), window, cx));
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(workspace.read(cx).open.is_none(), "启动不打开任何库");
            window.draw(cx).clear(cx);
        });
        assert!(!data.path().join("demo-workspace").exists(), "没点就不写示例 Workspace");

        let button =
            cx.debug_bounds("first-run-demo-workspace").expect("Workspace 选择页有示例 Workspace 入口");
        cx.simulate_click(button.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        let demo = data.path().join("demo-workspace").canonicalize().unwrap();
        cx.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.error, None);
            let open = this.open.as_ref().unwrap();
            assert_eq!(open.workspace.root(), demo);
            assert_eq!(open.workspace.notes().unwrap().len(), crate::demo_workspace::note_count());
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), crate::demo_workspace::WELCOME);
            open.search.read(cx).close_blocking();
        });
        // 示例 Workspace 进了最近列表：「关闭 Workspace」后从那里回来也走示例 Workspace 入口，能拿到更新过的示例。
        assert_eq!(PersistedState::load(data.path()).recent_workspaces, vec![demo.clone()]);
        cx.update(|_, cx| assert!(workspace.read(cx).is_demo_workspace(&demo)));
    }

    /// 无参数启动恢复最近打开且还在的 Workspace；路径已经不在的条目跳过，不弹错误。
    #[gpui_kit::test]
    fn startup_restores_the_most_recent_workspace_and_skips_stale_entries(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let mine = tempfile::tempdir().unwrap();
        std::fs::write(mine.path().join("mine.md"), "我的笔记\n").unwrap();
        let recents = vec![data.path().join("已经删掉的库"), mine.path().to_path_buf()];
        PersistedState { recent_workspaces: recents, ..Default::default() }.save(data.path());
        let (workspace, cx) =
            cx.add_window_view(|window, cx| WorkspaceView::new(None, data.path().to_path_buf(), window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.error, None);
            let open = this.open.as_ref().unwrap();
            assert_eq!(open.workspace.root(), mine.path().canonicalize().unwrap());
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "mine.md");
            open.search.read(cx).close_blocking();
        });
        assert!(!data.path().join("demo-workspace").exists());
    }

    /// 最近打开的是示例 Workspace 时同样走示例 Workspace 入口：会交付这一版的示例，并停在欢迎页而不是最近改过的那篇。
    #[gpui_kit::test]
    fn startup_restoring_the_demo_workspace_goes_through_the_demo_entry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let root = crate::demo_workspace::prepare(data.path()).unwrap();
        std::fs::write(root.join("项目/项目清单.md"), "我改过的清单\n").unwrap();
        PersistedState { recent_workspaces: vec![root.clone()], ..Default::default() }.save(data.path());
        let (workspace, cx) =
            cx.add_window_view(|window, cx| WorkspaceView::new(None, data.path().to_path_buf(), window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.workspace.root(), root.canonicalize().unwrap());
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), crate::demo_workspace::WELCOME);
            open.search.read(cx).close_blocking();
        });
        assert_eq!(std::fs::read_to_string(root.join("项目/项目清单.md")).unwrap(), "我改过的清单\n");
    }

    /// 命令行给了路径就不碰示例 Workspace，也不去恢复最近打开的库。
    #[gpui_kit::test]
    fn startup_finds_recent_note_in_background_without_replacing_user_choice(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "recent\n").unwrap();
        std::fs::write(dir.path().join("b.md"), "chosen\n").unwrap();
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let mut w = WorkspaceView::new(Some(dir.path().to_path_buf()), data.path().into(), window, cx);
            let open = w.open.as_ref().unwrap();
            assert!(open.editor().is_none());
            assert!(open.tabs[0].path(cx).is_none(), "constructing the window must not walk the workspace");
            w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx);
            w
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.tabs.len(), 1);
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "b.md");
            open.search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn startup_with_an_explicit_path_skips_the_demo_workspace(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let recent = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mine.md"), "我的笔记\n").unwrap();
        let recents = vec![recent.path().to_path_buf()];
        PersistedState { recent_workspaces: recents, ..Default::default() }.save(data.path());
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            WorkspaceView::new(Some(dir.path().to_path_buf()), data.path().to_path_buf(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.workspace.root(), dir.path().canonicalize().unwrap());
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "mine.md");
            open.search.read(cx).close_blocking();
        });
        assert!(!data.path().join("demo-workspace").exists());
    }

    /// 示例 Workspace 准备失败不是静默降级：Workspace 选择页给出原因，占位的文件保持原样。
    #[gpui_kit::test]
    fn picking_an_unusable_demo_workspace_reports_it_on_the_chooser(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("demo-workspace"), "not a directory").unwrap();
        let (workspace, cx) =
            cx.add_window_view(|window, cx| WorkspaceView::new(None, data.path().to_path_buf(), window, cx));
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            window.draw(cx).clear(cx);
        });
        let button = cx.debug_bounds("first-run-demo-workspace").unwrap();
        cx.simulate_click(button.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let this = workspace.read(cx);
            assert!(this.open.is_none());
            assert!(this.error.as_deref().unwrap().starts_with("无法准备示例 Workspace"), "{:?}", this.error);
        });
        assert_eq!(std::fs::read_to_string(data.path().join("demo-workspace")).unwrap(), "not a directory");
    }

    /// 保存失败的那页不会被丢掉：打开别的笔记另开一页，它原样留着；
    /// 重命名、关闭 / 切换 workspace、退出都要求每页落盘成功，所以被否决。
    #[gpui_kit::test]
    fn failed_save_keeps_its_tab_and_blocks_rename_and_workspace_switching(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("base\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let (editor, notes) = cx.update(|_, cx| {
            let session = workspace.read(cx).open.as_ref().unwrap();
            (session.editor().cloned().unwrap(), session.workspace.clone())
        });
        let long_path = WorkspacePath::new(&format!("{}.md", "a".repeat(190))).unwrap();
        notes.rename(&WorkspacePath::new("a.md").unwrap(), &long_path).unwrap();
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                e.set_path(long_path.clone(), cx);
                e.test_focus_unit(0, window, cx);
            })
        });
        cx.simulate_input("!");
        let local_text = cx.update(|_, cx| editor.read(cx).index_snapshot().1);
        std::fs::write(notes.fs_path(&long_path), "theirs from disk\n").unwrap();
        std::fs::write(dir.path().join("b.md"), "other\n").unwrap();
        let other_workspace = tempfile::tempdir().unwrap();
        workspace.update_in(cx, |w, window, cx| w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            workspace.update(cx, |w, cx| {
                let open = w.open.as_ref().unwrap();
                assert_eq!(open.tabs.len(), 2);
                assert_eq!(open.tabs[0].editor.as_ref(), Some(&editor), "保存失败的那页还在");
                assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "b.md");
                w.rename_current("should-not-rename".into(), window, cx);
                assert_eq!(w.open.as_ref().unwrap().editor().unwrap().read(cx).path().as_str(), "b.md");
                assert_eq!(editor.read(cx).path(), &long_path);
                assert!(!w.rename_pending, "failed save must prevent rename preparation");
                w.on_close_workspace(&crate::actions::CloseWorkspace, window, cx);
                assert!(w.open.is_some());
                w.open_workspace(other_workspace.path(), window, cx);
                assert_eq!(w.open.as_ref().unwrap().workspace.root(), notes.root());
                w.on_quit(&crate::actions::Quit, window, cx);
                assert!(!w.session_closing && w.pending_operation.is_none(), "close/quit must be vetoed");
            })
        });
        assert_eq!(std::fs::read_to_string(notes.fs_path(&long_path)).unwrap(), "theirs from disk\n");
        cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, local_text));
    }

    fn hit_paths(cx: &mut VisualTestContext, search: &Entity<SearchService>, query: &str) -> Vec<String> {
        let result: std::rc::Rc<std::cell::RefCell<Option<Vec<String>>>> = Default::default();
        let sink = result.clone();
        cx.update(|_, cx| {
            let task = search.read(cx).search(query.to_owned(), 20, cx);
            cx.spawn(async move |_| {
                let hits = task.await.unwrap();
                *sink.borrow_mut() = Some(hits.iter().map(|h| h.path.as_str().to_owned()).collect());
            })
            .detach();
        });
        cx.run_until_parked();
        result.borrow().clone().expect("search task finished")
    }

    fn catalog_paths(cx: &mut VisualTestContext, search: &Entity<SearchService>) -> Vec<String> {
        let result = std::rc::Rc::new(std::cell::RefCell::new(None));
        let sink = result.clone();
        cx.update(|_, cx| {
            let task = search.read(cx).note_summaries(cx);
            cx.spawn(async move |_| {
                let mut paths: Vec<_> = task.await.into_iter().map(|note| note.path.to_string()).collect();
                paths.sort();
                *sink.borrow_mut() = Some(paths);
            })
            .detach();
        });
        cx.run_until_parked();
        result.borrow_mut().take().expect("catalog task finished")
    }

    fn check_export_paths_touched(cx: &mut TestAppContext, png: bool) {
        let (dir, _data, workspace) = open(cx, Some("anchor\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (editor, search) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.editor().cloned().unwrap(), open.search.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let bytes = cx.update(|_, cx| {
            crate::render::export_diagram(
                "graph LR\n A[exportneedle] --> B[Done]",
                false,
                "Helvetica",
                cx.text_system().clone(),
                png,
            )
            .unwrap()
        });
        assert_eq!(std::str::from_utf8(&bytes).is_ok(), !png);
        let path =
            WorkspacePath::new(if png { "a.assets/diagram.png" } else { "a.assets/diagram.svg" }).unwrap();
        std::fs::create_dir_all(dir.path().join("a.assets")).unwrap();
        std::fs::write(dir.path().join(path.as_str()), bytes).unwrap();

        // Use the real editor subscription, without a watcher event or a direct handler call.
        editor.update(cx, |_, cx| cx.emit(crate::editor::EditorEvent::PathsTouched(vec![path])));
        cx.run_until_parked();
        assert_eq!(catalog_paths(cx, &search), ["a.md"], "UTF-8 SVG is still an attachment, not a note");
        cx.update(|_, cx| {
            // Failed PNG reads count as writes too: an unchanged catalog alone would miss the bug.
            assert_eq!(search.read(cx).writes_since_optimize(), 0, "exports must not attempt text indexing");
            let w = workspace.read(cx);
            let open = w.open.as_ref().unwrap();
            assert!(open.recent.is_empty(), "export does not change recent notes");
            assert_eq!(open.tree.read(cx).selected(), None, "export does not reselect the note");
            assert!(w.state.workspaces.is_empty(), "export does not persist tab state");
            assert_eq!(open.tabs.len(), 1);
            assert_eq!(open.editor(), Some(&editor));
        });
        assert!(hit_paths(cx, &search, "exportneedle").is_empty());
        assert_eq!(hit_paths(cx, &search, "anchor"), ["a.md"]);
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn paths_touched_png_export_does_not_index_attachment(cx: &mut TestAppContext) {
        check_export_paths_touched(cx, true);
    }

    #[gpui_kit::test]
    fn paths_touched_svg_export_does_not_index_attachment(cx: &mut TestAppContext) {
        check_export_paths_touched(cx, false);
    }

    #[gpui_kit::test]
    fn paths_touched_mixed_event_indexes_only_notes(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("anchor\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (editor, search, tree) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.editor().cloned().unwrap(), open.search.clone(), open.tree.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        std::fs::create_dir_all(dir.path().join("a.assets")).unwrap();
        image::RgbaImage::new(2, 2).save(dir.path().join("a.assets/diagram.png")).unwrap();
        std::fs::write(dir.path().join("a.assets/diagram.svg"), "<svg>exportneedle</svg>").unwrap();
        std::fs::write(dir.path().join("a.assets/source.md"), "exportneedle\n").unwrap();
        std::fs::write(dir.path().join("copy.md"), "mixedanchor\n").unwrap();
        let copy = WorkspacePath::new("copy.md").unwrap();
        editor.update(cx, |e, cx| {
            e.set_path(copy.clone(), cx);
            cx.emit(crate::editor::EditorEvent::PathsTouched(vec![
                WorkspacePath::new("a.assets/diagram.png").unwrap(),
                copy.clone(),
                WorkspacePath::new("a.assets/diagram.svg").unwrap(),
                WorkspacePath::new("a.assets/source.md").unwrap(),
            ]));
        });
        cx.run_until_parked();
        assert_eq!(catalog_paths(cx, &search), ["a.md", "copy.md"]);
        assert_eq!(hit_paths(cx, &search, "mixedanchor"), ["copy.md"]);
        assert!(hit_paths(cx, &search, "exportneedle").is_empty());
        cx.update(|_, cx| {
            assert!(tree.read(cx).contains(&copy));
            assert_eq!(tree.read(cx).selected(), Some(&copy));
            let w = workspace.read(cx);
            let open = w.open.as_ref().unwrap();
            assert_eq!(open.recent.first(), Some(&copy));
            assert_eq!(w.state.workspaces[open.workspace.id()].tabs, ["copy.md"]);
            search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn paths_touched_exports_refresh_tree_references_and_render_cache(cx: &mut TestAppContext) {
        use crate::render::{Attachment, State};

        let (dir, _data, workspace) = open(cx, Some("anchor\n\n![[used.png]]\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (editor, search, images) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.editor().cloned().unwrap(), open.search.clone(), open.images.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let note = WorkspacePath::new("a.md").unwrap();
        let used = WorkspacePath::new("a.assets/used.png").unwrap();
        let orphan = WorkspacePath::new("a.assets/orphan.svg").unwrap();
        std::fs::create_dir_all(dir.path().join("a.assets")).unwrap();
        image::RgbaImage::new(8, 4).save(dir.path().join(used.as_str())).unwrap();
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                images.update(cx, |s, cx| {
                    let state = s.image(used.clone(), 100, 1., cx);
                    matches!(state, State::Ready { pixels, .. } if pixels.width == 8)
                })
            })
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| images.update(cx, |s, cx| s.attachment("orphan.svg", &note, cx)))
                == Attachment::Missing
        });
        // Cache a missing render as well as an existing image before export writes the files.
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                images.update(cx, |s, cx| matches!(s.image(orphan.clone(), 100, 1., cx), State::Failed(_)))
            })
        });
        image::RgbaImage::new(16, 6).save(dir.path().join(used.as_str())).unwrap();
        std::fs::write(
            dir.path().join(orphan.as_str()),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="6"><rect width="12" height="6"/></svg>"#,
        )
        .unwrap();
        editor.update(cx, |_, cx| {
            cx.emit(crate::editor::EditorEvent::PathsTouched(vec![used.clone(), orphan.clone()]));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                images.update(cx, |s, cx| s.attachment("orphan.svg", &note, cx)),
                Attachment::Found(orphan.clone()),
                "export must refresh the cached attachment catalog"
            );
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                images.update(cx, |s, cx| {
                    let used_state = s.image(used.clone(), 100, 1., cx);
                    let orphan_state = s.image(orphan.clone(), 100, 1., cx);
                    matches!(used_state, State::Ready { pixels, .. } if pixels.width == 16)
                        && matches!(orphan_state, State::Ready { .. })
                })
            })
        });
        wait_until(cx, |cx| cx.update(|_, cx| workspace.read(cx).references_task.is_none()));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let clip = cx.debug_bounds("file-tree-clip:a.md").expect("export adds the attachment count badge");
        cx.simulate_click(clip.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for selector in ["file-tree-attachment:a.assets/used.png", "file-tree-attachment:a.assets/orphan.svg"]
        {
            assert!(cx.debug_bounds(selector).is_some(), "{selector} appears in tree");
        }
        assert!(cx.debug_bounds("file-tree-folder:a.assets").is_none());
        assert!(
            cx.debug_bounds("file-tree-orphan:a.assets/orphan.svg").is_some(),
            "new export has no references"
        );
        assert!(
            cx.debug_bounds("file-tree-orphan:a.assets/used.png").is_none(),
            "existing embed remains referenced"
        );
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    /// 文件监听的一批变化：文件树重扫、打开中的那篇立刻重载 / 进入已删除态、其余按指纹对齐索引。
    #[gpui_kit::test]
    fn workspace_changes_refresh_tree_editor_and_index(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("alpha anchor\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (tree, editor, search) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.tree.clone(), open.editor().cloned().unwrap(), open.search.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        assert_eq!(hit_paths(cx, &search, "anchor"), ["a.md"]);

        // 外部新建 b.md
        std::fs::write(dir.path().join("b.md"), "bravo anchor\n").unwrap();
        let b = WorkspacePath::new("b.md").unwrap();
        let batch = crate::watch::Batch {
            changed: vec![b.clone()],
            removed: vec![],
            attachments: vec![],
            rescan: false,
        };
        workspace.update_in(cx, |w, window, cx| w.on_workspace_changed(&batch, window, cx));
        // 文件树在后台重扫
        cx.run_until_parked();
        cx.update(|_, cx| assert!(tree.read(cx).contains(&b)));
        wait_until(cx, |cx| hit_paths(cx, &search, "anchor").len() == 2);

        // 外部改了打开中的 a.md（干净）：立刻重载，不用等 2 s 轮询
        let a = WorkspacePath::new("a.md").unwrap();
        let file = dir.path().join("a.md");
        std::fs::write(&file, "alpha rewritten\n").unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(5))
            .unwrap();
        let batch = crate::watch::Batch {
            changed: vec![a.clone()],
            removed: vec![],
            attachments: vec![],
            rescan: false,
        };
        workspace.update_in(cx, |w, window, cx| w.on_workspace_changed(&batch, window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).index_snapshot().1, "alpha rewritten\n");
            assert_eq!(editor.read(cx).banner(), Some(&crate::editor::Banner::Reloaded));
        });
        // 重载事件让索引跟上
        wait_until(cx, |cx| hit_paths(cx, &search, "rewritten") == ["a.md"]);

        // 外部删了打开中的 a.md：编辑器进入已删除态，树里没了，索引里也没了
        std::fs::remove_file(&file).unwrap();
        let batch = crate::watch::Batch {
            changed: vec![],
            removed: vec![a.clone()],
            attachments: vec![],
            rescan: false,
        };
        workspace.update_in(cx, |w, window, cx| w.on_workspace_changed(&batch, window, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(editor.read(cx).is_deleted());
            assert!(!tree.read(cx).contains(&a));
            assert_eq!(tree.read(cx).selected(), None);
        });
        wait_until(cx, |cx| hit_paths(cx, &search, "anchor") == ["b.md"]);

        // 横幅"关闭"：编辑器被丢掉
        editor.update(cx, |_, cx| cx.emit(crate::editor::EditorEvent::CloseRequested));
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).open.as_ref().unwrap().editor().is_none()));
    }

    #[gpui_kit::test]
    fn command_palette_shortcut_works_without_workspace(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, None);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let commands = workspace.read(cx).available_commands(window, cx);
            assert_eq!(
                commands.iter().map(|command| command.id).collect::<Vec<_>>(),
                ["settings", "about", "check-updates", "open-workspace", "new-workspace", "quit"]
            );
            assert!(
                commands
                    .iter()
                    .find(|command| command.id == "open-workspace")
                    .unwrap()
                    .shortcut
                    .contains('O')
            );
        });
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some()));
        cx.simulate_input("new note");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("picker-row-0").is_none(), "note commands need a workspace");
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| assert!(workspace.read(cx).quick_open.is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(window.focused(cx), Some(workspace.read(cx).focus_handle.clone()));
        });
    }

    #[gpui_kit::test]
    fn command_palette_returns_to_search_without_editor_commands(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, Some("# Heading\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.run_until_parked();
        let (editor, heading) = cx.update(|window, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap();
            let heading = editor.read(cx).headings()[0].2;
            editor.update(cx, |e, cx| e.focus_block(heading, window, cx));
            (editor, heading)
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_input("全文搜索");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let search_focus = cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            let workspace = workspace.read(cx);
            assert_eq!(workspace.sidebar_tab, SidebarTab::Search);
            assert!(workspace.quick_open.is_none());
            assert!(
                workspace
                    .available_commands(window, cx)
                    .iter()
                    .all(|command| !matches!(command.scope, crate::actions::CommandScope::Editor))
            );
            assert!(
                !editor.read(cx).command_available(&crate::actions::ConvertBlock(2)),
                "leaving the editor through a palette command must exit source editing"
            );
            window.focused(cx).unwrap()
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_hit(WorkspacePath::new("a.md").unwrap(), 0, true, window, cx);
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(editor.read(cx).highlighted_block(), Some(heading));
            assert_eq!(window.focused(cx), Some(search_focus.clone()));
            assert_eq!(editor.read(cx).index_snapshot().1, "# Heading\n");
        });
        assert!(cx.debug_bounds("unit-1").is_some(), "hit renders its preview");
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| assert_eq!(window.focused(cx), Some(search_focus)));
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn command_palette_can_open_note_picker_without_losing_caret(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, Some("# Heading\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.run_until_parked();
        let editor = cx.update(|window, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            editor
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-left");
        let original = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_input("快速打开笔记");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_some());
            assert!(editor.read(cx).command_available(&crate::actions::ConvertBlock(2)));
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(window.focused(cx), Some(original));
        });
        cx.simulate_input("X");
        cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "# XHeading\n"));
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn command_palette_restores_caret_and_executes_editor_action(cx: &mut TestAppContext) {
        let (_dir, _data, workspace) = open(cx, Some("# Heading\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.run_until_parked();
        let editor = cx.update(|window, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            editor
        });
        cx.run_until_parked();
        cx.simulate_input("!");
        cx.simulate_keystrokes("cmd-left");
        let original = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focused(cx).unwrap()
        });
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert_eq!(window.focused(cx), Some(original));
        });
        cx.simulate_input("X");
        cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "# XHeading!\n"));
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_input("heading 2");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(editor.read(cx).index_snapshot().1, "## XHeading!\n");
            assert!(editor.read(cx).command_available(&crate::actions::ConvertBlock(1)));
        });
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.simulate_input("undo");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert_eq!(editor.read(cx).index_snapshot().1, "# XHeading!\n");
            assert!(editor.read(cx).command_available(&crate::actions::ConvertBlock(2)));
            assert_eq!(workspace.read(cx).recent_commands, ["undo", "heading-2"]);
        });
        cx.simulate_keystrokes("cmd-p");
        cx.run_until_parked();
        cx.simulate_input("> redo");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert_eq!(editor.read(cx).index_snapshot().1, "## XHeading!\n");
            assert!(editor.read(cx).command_available(&crate::actions::ConvertBlock(1)));
            assert_eq!(workspace.read(cx).recent_commands, ["redo", "undo", "heading-2"]);
        });
        cx.simulate_keystrokes("cmd-shift-p");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let first = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(first.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(
                editor.read(cx).index_snapshot().1,
                "# XHeading!\n",
                "most recent available command is undo"
            );
            assert_eq!(workspace.read(cx).recent_commands, ["undo", "redo", "heading-2"]);
        });
        // 临时目录早于 GPUI 实体释放，先停止索引线程，避免在已删除的目录中继续初始化 RocksDB。
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn wiki_completion_uses_workspace_catalog_when_index_is_unavailable(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            // 停掉索引后再创建文件，验证从磁盘补全标题，而非依赖同步时机。
            open.search.read(cx).close_blocking();
            open.editor().cloned().unwrap()
        });
        std::fs::write(dir.path().join("new.md"), "---\ntitle: 尚未索引\n---\n\nbody\n").unwrap();
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                let id = e.headings()[0].2;
                e.focus_block(id, window, cx);
            })
        });
        cx.run_until_parked();
        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.simulate_input(" [[尚未索引");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("wiki-row-0").is_some()
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).index_snapshot().1, "# Source [[new]]\n");
        });
    }

    #[gpui_kit::test]
    fn heading_completion_inserts_and_clicks_fragment_without_index(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            open.editor().cloned().unwrap()
        });
        std::fs::write(dir.path().join("b.md"), "---\ntitle: 尚未索引\n---\n\n# Intro\n\n**中文**\n----\n")
            .unwrap();
        cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx)));
        cx.run_until_parked();
        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.simulate_input(" [[尚未索引#文");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("wiki-row-0").is_some()
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).index_snapshot().1, "# Source [[b#中文]]\n");
            let link = aero_core::links::scan(&editor.read(cx).index_snapshot().1).remove(0);
            editor.update(cx, |_, cx| {
                cx.emit(crate::editor::EditorEvent::LinkClicked {
                    target: link.target,
                    fragment: link.fragment,
                })
            });
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let open = workspace.read(cx).open.as_ref().unwrap();
                let e = open.editor().unwrap().read(cx);
                e.path().as_str() == "b.md"
                    && e.headings()
                        .iter()
                        .any(|(_, text, id)| text == "中文" && e.highlighted_block() == Some(*id))
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# Source [[b#中文]]\n");
    }

    #[gpui_kit::test]
    fn block_ref_completion_assigns_indexes_and_clicks_target(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let (editor, search, backlinks) = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.editor().cloned().unwrap(), open.search.clone(), open.backlinks.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let original = "---\ntitle: 尚未索引\n---\n\nneedle 正文\n";
        std::fs::write(dir.path().join("b.md"), original).unwrap();
        cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx)));
        cx.run_until_parked();
        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.simulate_input(" [[尚未索引#^needle");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("wiki-row-0").is_some()
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), original);
        cx.simulate_keystrokes("enter");
        let source = cx.update(|_, cx| editor.read(cx).index_snapshot().1);
        let link = aero_core::links::scan(&source).remove(0);
        assert_eq!(link.target, "b");
        let fragment = link.fragment.clone().unwrap();
        assert!(fragment.starts_with('^'));
        let target = std::fs::read_to_string(dir.path().join("b.md")).unwrap();
        assert!(target.contains(&format!("needle 正文 {fragment}")));
        cx.update(|_, cx| {
            editor.update(cx, |_, cx| {
                cx.emit(crate::editor::EditorEvent::LinkClicked {
                    target: link.target,
                    fragment: link.fragment,
                })
            })
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let open = workspace.read(cx).open.as_ref().unwrap();
                let e = open.editor().unwrap().read(cx);
                e.path().as_str() == "b.md" && e.highlighted_block().is_some()
            })
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), source);
        wait_until(cx, |cx| cx.update(|_, cx| backlinks.read(cx).hits().len() == 1));
        assert_eq!(hit_paths(cx, &search, "needle"), ["b.md"]);
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn auto_pairs_workspace_completion_save_and_undo(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            let editor = open.editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            editor
        });
        std::fs::write(dir.path().join("b.md"), "---\ntitle: Target\n---\n正文\n").unwrap();
        cx.run_until_parked();
        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.simulate_input(" (**中文**) [[Target");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("wiki-row-0").is_some()
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| editor.update(cx, |e, cx| e.save_now(cx)));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# Source (**中文**) [[b]]\n");
        cx.simulate_keystrokes("cmd-z");
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).index_snapshot().1, "# Source (**中文**) [[Target]]\n");
            editor.update(cx, |e, cx| e.save_now(cx));
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "# Source (**中文**) [[Target]]\n"
        );
    }

    #[gpui_kit::test]
    fn inline_format_command_palette_restores_selection_and_saves(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            let editor = open.editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            editor
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-shift-left");
        cx.simulate_keystrokes("cmd-shift-p");
        cx.simulate_input("粗体");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(workspace.read(cx).recent_commands.first().copied(), Some("format-bold"));
            assert_eq!(editor.read(cx).index_snapshot().1, "# **Source**\n");
        });
        // 命令面板返回后保持正文选区，可以直接替换，再取消格式。
        cx.simulate_input("中文");
        cx.simulate_keystrokes("shift-left shift-left");
        cx.simulate_keystrokes("cmd-b");
        cx.update(|_, cx| editor.update(cx, |e, cx| e.save_now(cx)));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# 中文\n");
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn emoji_command_palette_restores_selection_and_saves_unicode(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            let editor = open.editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            editor
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-shift-left cmd-shift-p");
        cx.simulate_input("emoji");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("picker-row-0").expect("system emoji command");
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(workspace.read(cx).recent_commands.first().copied(), Some("emoji"));
            assert_eq!(editor.read(cx).index_snapshot().1, "# Source\n");
        });
        cx.simulate_input("\u{1F44D}\u{1F3FD}");
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).index_snapshot().1, "# \u{1F44D}\u{1F3FD}\n");
        });
        cx.simulate_keystrokes("cmd-z");
        cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "# Source\n"));
        cx.simulate_keystrokes("cmd-shift-z");
        cx.update(|_, cx| editor.update(cx, |e, cx| e.save_now(cx)));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), "# \u{1F44D}\u{1F3FD}\n");
    }

    #[gpui_kit::test]
    fn inline_link_command_palette_preserves_selection_and_saves_with_note_completion(
        cx: &mut TestAppContext,
    ) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            let editor = open.editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx));
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("https://example.com".into()));
            editor
        });
        std::fs::write(dir.path().join("b.md"), "---\ntitle: Target\n---\n正文\n").unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-shift-left");
        cx.simulate_keystrokes("cmd-shift-p");
        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.simulate_input("插入或编辑链接");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert!(workspace.read(cx).quick_open.is_none());
            assert_eq!(workspace.read(cx).recent_commands.first().copied(), Some("edit-link"));
            assert_eq!(editor.read(cx).index_snapshot().1, "# [Source](https://example.com/)\n");
        });
        // 命令面板恢复原选区；新地址选区留在正文，可直接替换。
        cx.simulate_input("https://new.example");
        cx.simulate_keystrokes("cmd-right");
        cx.simulate_input(" ");
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("Target");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("wiki-row-0").is_some()
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| editor.update(cx, |e, cx| e.save_now(cx)));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "# [Source](https://new.example) [[b]]\n"
        );
    }

    #[gpui_kit::test]
    fn embed_completion_loads_assets_and_note_fragments_without_index(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Source\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            open.editor().cloned().unwrap()
        });
        std::fs::create_dir(dir.path().join("a.assets")).unwrap();
        std::fs::write(dir.path().join("a.assets/图.png"), b"image unchanged").unwrap();
        std::fs::write(dir.path().join("b.md"), "---\ntitle: 嵌入笔记\n---\n\nneedle 正文\n").unwrap();
        cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_block(e.headings()[0].2, window, cx)));
        cx.run_until_parked();
        for query in [" ![[图", " ![[嵌入笔记", " ![[b#^needle"] {
            // Standalone fixtures have no watcher; deliver the disk change explicitly.
            cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
            cx.simulate_input(query);
            wait_until(cx, |cx| {
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.debug_bounds("wiki-row-0").is_some()
            });
            cx.simulate_keystrokes("enter");
        }
        let source = cx.update(|_, cx| editor.read(cx).index_snapshot().1);
        assert!(source.starts_with("# Source ![[图.png]] ![[b]] ![[b#^"));
        let embeds = aero_core::links::scan_embeds(&source);
        assert_eq!(embeds.len(), 3);
        let fragment = embeds[2].fragment.as_deref().unwrap();
        assert!(
            std::fs::read_to_string(dir.path().join("b.md"))
                .unwrap()
                .contains(&format!("needle 正文 {fragment}"))
        );
        assert_eq!(std::fs::read(dir.path().join("a.assets/图.png")).unwrap(), b"image unchanged");
        assert!(aero_core::links::scan(&source).is_empty());
        cx.update(|_, cx| editor.update(cx, |e, cx| e.save_now(cx)));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("a.md")).unwrap(), source);
    }

    #[gpui_kit::test]
    fn tag_completion_workspace_loads_front_matter_and_inserts(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let editor = cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let open = workspace.read(cx).open.as_ref().unwrap();
            open.search.read(cx).close_blocking();
            open.editor().cloned().unwrap()
        });
        std::fs::write(dir.path().join("tags.md"), "---\ntags: [rust]\n---\n").unwrap();
        cx.update(|window, cx| editor.update(cx, |e, cx| e.start_writing(window, cx)));
        cx.run_until_parked();
        cx.simulate_input("next #Ru");
        wait_until(cx, |cx| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("tag-row-0").is_some()
        });
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| assert!(editor.read(cx).index_snapshot().1.trim_end().ends_with("next #rust")));
    }

    #[gpui_kit::test]
    fn rename_updates_links_editor_tree_search_and_backlinks(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Target\n\n自己 [[a]]\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let (search, view, editor, tree) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.search.clone(), open.backlinks.clone(), open.editor().cloned().unwrap(), open.tree.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        std::fs::write(dir.path().join("b.md"), "引用 [[a#Target|别名]]\n").unwrap();
        // b 尚未索引；重命名不能依赖索引齐全。
        workspace.update_in(cx, |w, window, cx| w.rename_current("新名字".into(), window, cx));
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        let new = WorkspacePath::new("新名字.md").unwrap();
        cx.update(|_, cx| {
            assert_eq!(editor.read(cx).path(), &new);
            assert_eq!(editor.read(cx).index_snapshot().1, "# Target\n\n自己 [[新名字]]\n");
            assert!(tree.read(cx).contains(&new));
            assert!(!tree.read(cx).contains(&WorkspacePath::new("a.md").unwrap()));
        });
        assert!(!dir.path().join("a.md").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.md")).unwrap(),
            "引用 [[新名字#Target|别名]]\n"
        );
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 1));
        assert_eq!(hit_paths(cx, &search, "Target"), ["新名字.md"]);
        // 后续输入/保存必须写新路径，不得复活旧文件。
        editor.update_in(cx, |e, window, cx| e.start_writing(window, cx));
        cx.simulate_input("追加正文");
        editor.update_in(cx, |e, _, cx| e.save_now(cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saved(_)))
        });
        assert!(!dir.path().join("a.md").exists());
        assert!(std::fs::read_to_string(dir.path().join("新名字.md")).unwrap().contains("追加正文"));
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn rename_submission_returns_before_disk_change_and_blocks_hidden_input(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# base\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        editor.update_in(cx, |e, window, cx| e.focus_block(e.headings()[0].2, window, cx));
        workspace.update_in(cx, |w, window, cx| {
            let open = w.open.as_ref().unwrap();
            let old = WorkspacePath::new("a.md").unwrap();
            let target = WorkspacePath::new("new.md").unwrap();
            let plan =
                aero_core::rename::RenamePlan::prepare(&open.workspace, old.clone(), target.clone()).unwrap();
            w.execute_change_name(
                crate::diagnostics::Operation::new("rename", Default::default()),
                PreparedRename { plan, old, target, directory: false, description: "test rename".into() },
                window,
                cx,
            );
            assert!(w.session_busy());
            assert!(w.open.is_some(), "session ownership remains until completion");
            assert!(w.focus_handle.is_focused(window));
            assert!(dir.path().join("a.md").exists(), "submission must not execute disk changes inline");
            assert!(!dir.path().join("new.md").exists());
            w.on_new_tab(&NewTab, window, cx);
            w.close_editor(&editor, window, cx);
            assert_eq!(w.open.as_ref().unwrap().tabs.len(), 1);
        });
        cx.simulate_input("must not edit hidden text");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).session_busy()));
        assert!(!dir.path().join("a.md").exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("new.md")).unwrap(), "# base\n");
        cx.update(|_, cx| assert_eq!(editor.read(cx).index_snapshot().1, "# base\n"));
    }

    #[gpui_kit::test]
    fn rename_failure_resumes_editors_without_resurrecting_old_paths(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("base\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().unwrap().clone());
        workspace.update_in(cx, |w, window, cx| {
            let workspace = w.open.as_ref().unwrap().workspace.clone();
            let old = WorkspacePath::new("a.md").unwrap();
            let target = WorkspacePath::new("new.md").unwrap();
            let plan =
                aero_core::rename::RenamePlan::prepare(&workspace, old.clone(), target.clone()).unwrap();
            w.execute_change_name(
                crate::diagnostics::Operation::new("rename", Default::default()),
                PreparedRename {
                    plan,
                    old: old.clone(),
                    target: target.clone(),
                    directory: false,
                    description: "test rename".into(),
                },
                window,
                cx,
            );
            // An external move makes execute fail; watcher/restore/save must not recreate the source.
            workspace.rename(&old, &target).unwrap();
            editor.update(cx, |e, cx| {
                e.check_external(cx);
                e.restore_deleted(cx);
                e.save_now(cx);
            });
            assert!(!dir.path().join("a.md").exists());
        });
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).session_busy()));
        editor.update_in(cx, |e, window, cx| {
            assert_eq!(e.path().as_str(), "new.md");
            e.start_writing(window, cx);
        });
        cx.simulate_input("after failure");
        editor.update(cx, |e, cx| e.save_now(cx));
        wait_until(cx, |cx| cx.update(|_, cx| matches!(editor.read(cx).save_state(), SaveState::Saved(_))));
        assert!(!dir.path().join("a.md").exists());
        assert!(std::fs::read_to_string(dir.path().join("new.md")).unwrap().contains("after failure"));
    }

    #[gpui_kit::test]
    fn rename_cancels_when_editing_continues_during_preparation(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Target\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        workspace.update_in(cx, |w, window, cx| {
            w.rename_current("new".into(), window, cx);
            let editor = w.open.as_ref().unwrap().editor().cloned().unwrap();
            editor.update(cx, |e, cx| e.start_writing(window, cx));
        });
        cx.simulate_input("继续编辑");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        assert!(dir.path().join("a.md").exists());
        assert!(!dir.path().join("new.md").exists());
        cx.update(|_, cx| {
            let e = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx);
            assert_eq!(e.path().as_str(), "a.md");
            assert!(e.index_snapshot().1.contains("继续编辑"));
        });
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn rename_large_batch_can_be_cancelled_before_any_file_changes(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Target\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        for i in 0..21 {
            std::fs::write(dir.path().join(format!("source-{i}.md")), "[[a]]\n").unwrap();
        }
        workspace.update_in(cx, |w, window, cx| w.rename_current("new".into(), window, cx));
        wait_until(cx, |cx| cx.has_pending_prompt());
        assert!(cx.pending_prompt().unwrap().1.contains("21"));
        assert!(dir.path().join("a.md").exists());
        assert!(!dir.path().join("new.md").exists());
        cx.simulate_prompt_answer("取消");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        for i in 0..21 {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(format!("source-{i}.md"))).unwrap(),
                "[[a]]\n"
            );
        }
        assert!(dir.path().join("a.md").exists());
        assert!(!dir.path().join("new.md").exists());
        // 再次发起并接受，同一批引用全部更新。
        workspace.update_in(cx, |w, window, cx| w.rename_current("new".into(), window, cx));
        wait_until(cx, |cx| cx.has_pending_prompt());
        cx.simulate_prompt_answer("重命名并更新");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        assert!(!dir.path().join("a.md").exists());
        assert!(dir.path().join("new.md").exists());
        for i in 0..21 {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(format!("source-{i}.md"))).unwrap(),
                "[[new]]\n"
            );
        }
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn move_directory_updates_open_editor_links_index_and_future_saves(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("[target](group/target.md)\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().search.read(cx).phase()
                    == crate::search::Phase::Idle
            })
        });
        std::fs::create_dir_all(dir.path().join("group/empty")).unwrap();
        std::fs::create_dir(dir.path().join("dest")).unwrap();
        std::fs::write(dir.path().join("group/target.md"), "movingunique\n\n[back](../a.md)\n").unwrap();
        workspace.update_in(cx, |w, window, cx| {
            w.open_note(WorkspacePath::new("group/target.md").unwrap(), window, cx)
        });
        workspace.update_in(cx, |w, window, cx| {
            w.move_entry(
                WorkspacePath::new("group").unwrap(),
                WorkspacePath::new("dest/moved").unwrap(),
                window,
                cx,
            )
        });
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        let (editor, search) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.editor().cloned().unwrap(), open.search.clone())
        });
        assert_eq!(editor.read_with(cx, |e, _| e.path().as_str().to_owned()), "dest/moved/target.md");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "[target](dest/moved/target.md)\n"
        );
        assert!(dir.path().join("dest/moved/empty").is_dir());
        editor.update_in(cx, |e, window, cx| e.start_writing(window, cx));
        cx.run_until_parked();
        cx.simulate_input("added");
        cx.simulate_keystrokes("cmd-s");
        wait_until(cx, |cx| {
            cx.update(|_, cx| !matches!(editor.read(cx).save_state(), crate::editor::SaveState::Saving))
        });
        assert!(!dir.path().join("group/target.md").exists());
        wait_until(cx, |cx| cx.update(|_, cx| matches!(search.read(cx).phase(), crate::search::Phase::Idle)));
        let task = cx.update(|_, cx| search.read(cx).search("movingunique".into(), 10, cx));
        let hits = cx.foreground_executor().block_on(task).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|hit| hit.path.as_str() == "dest/moved/target.md"));
        assert!(std::fs::read_to_string(dir.path().join("dest/moved/target.md")).unwrap().contains("added"));
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn file_tree_drag_and_f2_move_files_through_workspace(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, point, px};
        let (dir, _data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().search.read(cx).phase()
                    == crate::search::Phase::Idle
            })
        });
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
            let tree = workspace.read(cx).open.as_ref().unwrap().tree.clone();
            tree.update(cx, |t, cx| {
                t.reveal_folder("", cx);
                t.rescan();
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let from = cx.debug_bounds("file-tree-note:a.md").unwrap().center();
        let to = cx.debug_bounds("file-tree-folder:empty").unwrap().center();
        cx.simulate_mouse_move(from, None, Modifiers::default());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(from + point(px(10.), px(0.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        assert!(dir.path().join("empty/a.md").is_file());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let note = cx.debug_bounds("file-tree-note:empty/a.md").unwrap();
        cx.simulate_click(note.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("f2");
        cx.run_until_parked();
        cx.simulate_input("renamed");
        cx.simulate_keystrokes("enter");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        assert!(dir.path().join("empty/renamed.md").is_file());
        assert!(!dir.path().join("empty/a.md").exists());
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn tab_menu_renames_the_file_without_showing_it_as_a_heading(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# 安全\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("editor-title").is_none(), "正文从一级标题开始，不另画文件名");
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::actions::RenameActiveTab), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("tab-rename").is_some());
        cx.simulate_input("笔记");
        cx.simulate_keystrokes("enter");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        assert!(dir.path().join("笔记.md").is_file());
        assert!(!dir.path().join("a.md").exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("笔记.md")).unwrap(), "# 安全\n");
        cx.update(|_, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx);
            assert_eq!(editor.title(), "笔记");
            workspace.read(cx).open.as_ref().unwrap().search.read(cx).close_blocking();
        });
    }

    #[gpui_kit::test]
    fn retitle_transaction_updates_incoming_links_without_renaming_file(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("---\ntitle: Old title\n---\nbody\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().search.read(cx).phase()
                    == crate::search::Phase::Idle
            })
        });
        std::fs::write(dir.path().join("b.md"), "[[Old title]] [path](a.md)\n").unwrap();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("editor-title").is_none(), "正文不显示文件名或 front matter 标题");
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::actions::RetitleActiveTab), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("tab-rename").is_some(), "修改标题在标签页上输入");
        cx.simulate_input("New title");
        cx.simulate_keystrokes("enter");
        wait_until(cx, |cx| cx.update(|_, cx| !workspace.read(cx).rename_pending));
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            let editor = open.editor().unwrap().read(cx);
            assert_eq!(editor.title(), "New title");
            assert_eq!(editor.path().as_str(), "a.md");
            open.search.read(cx).close_blocking();
        });
        assert_eq!(std::fs::read_to_string(dir.path().join("b.md")).unwrap(), "[[New title]] [path](a.md)\n");
        assert!(!dir.path().join("New title.md").exists());
    }

    #[gpui_kit::test]
    fn backlink_count_and_selected_block_filter_use_full_index(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("first ^one\n\nsecond ^two\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let (search, view) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.search.clone(), open.backlinks.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        std::fs::write(dir.path().join("b.md"), format!("{}\n[[a#^one]] [[a#^two]]\n", "[[a]] ".repeat(205)))
            .unwrap();
        cx.update(|_, cx| search.update(cx, |s, cx| s.note_changed(WorkspacePath::new("b.md").unwrap(), cx)));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).total() == Some(207)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let unit = cx.debug_bounds("unit-1").unwrap();
        cx.simulate_click(unit.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let filter = cx.debug_bounds("backlinks-block").expect("selected ^id block exposes its references");
        cx.simulate_click(filter.center(), gpui_kit::Modifiers::default());
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 1));
        cx.update(|_, cx| {
            assert_eq!(view.read(cx).total(), Some(207));
            assert_eq!(view.read(cx).hits()[0].label, "a#^one");
        });
        workspace.update_in(cx, |w, _, cx| {
            w.panel_visible = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("backlink-count").is_none());
        workspace
            .update_in(cx, |w, window, cx| w.on_show_backlinks(&crate::actions::ShowBacklinks, window, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|_, cx| {
            assert!(!workspace.read(cx).panel_visible, "references no longer open a side panel")
        });
        let footer = cx.debug_bounds("document-references").unwrap();
        assert!(footer.top() < cx.debug_bounds("editor").unwrap().bottom());
        workspace.update_in(cx, |w, window, cx| w.rename_current("renamed".into(), window, cx));
        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap();
                editor.read(cx).path().as_str() == "renamed.md" && view.read(cx).total() == Some(207)
            })
        });
        // The toast occludes the filter until its virtual-time transitions finish.
        for duration in [400, 5000, 250] {
            cx.executor().advance_clock(std::time::Duration::from_millis(duration));
            cx.run_until_parked();
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let unit = cx.debug_bounds("unit-2").unwrap();
        cx.simulate_click(unit.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let filter = cx.debug_bounds("backlinks-block").expect("renamed editor still tracks block selection");
        cx.update(|_, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap();
            assert_eq!(editor.read(cx).selected_reference(cx).as_deref(), Some("two"));
        });
        let indexed = cx.update(|_, cx| {
            search.read(cx).backlinks(WorkspacePath::new("renamed.md").unwrap(), Some("^two".into()), 200, cx)
        });
        let indexed = cx.foreground_executor().block_on(indexed).unwrap();
        assert_eq!(indexed.matched, 1);
        assert_eq!(indexed.hits.len(), 1);
        cx.simulate_click(filter.center(), gpui_kit::Modifiers::default());
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 1));
        cx.update(|_, cx| assert_eq!(view.read(cx).hits()[0].label, "renamed#^two"));
        workspace.update_in(cx, |w, window, cx| w.open_note(WorkspacePath::new("b.md").unwrap(), window, cx));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).total() == Some(0)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("backlinks-block").is_none());
        cx.update(|_, cx| search.read(cx).close_blocking());
    }

    #[gpui_kit::test]
    fn backlinks_refresh_navigate_and_reject_stale_positions(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("# Target\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let (search, view) = cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            (open.search.clone(), open.backlinks.clone())
        });
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let b = WorkspacePath::new("b.md").unwrap();
        std::fs::write(dir.path().join("b.md"), "# 引用 [[a]]\n\n> 再次 [[a|目标]]\n").unwrap();
        cx.update(|_, cx| search.update(cx, |s, cx| s.note_changed(b.clone(), cx)));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 2));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("backlink-0").is_some(), "反链列表显示来源文档");
        assert!(cx.debug_bounds("backlink-rich-0").is_none(), "列表不再展开正文摘要");

        // 从真实面板行点击到来源标题块。
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("backlink-0").expect("反链行已渲染");
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx);
            assert_eq!(editor.path(), &b);
            assert_eq!(editor.highlighted_block(), editor.headings().first().map(|(_, _, id)| *id));
        });

        // 切回目标；保存 / 外部更新后已有结果也需要刷新。
        workspace.update_in(cx, |w, window, cx| w.open_note(WorkspacePath::new("a.md").unwrap(), window, cx));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 2));
        std::fs::write(dir.path().join("b.md"), "没有链接了\n").unwrap();
        cx.update(|_, cx| search.update(cx, |s, cx| s.note_changed(b.clone(), cx)));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().is_empty()));

        std::fs::write(dir.path().join("b.md"), "# 来源\n\n[[a]]\n").unwrap();
        cx.update(|_, cx| search.update(cx, |s, cx| s.note_changed(b.clone(), cx)));
        wait_until(cx, |cx| cx.update(|_, cx| view.read(cx).hits().len() == 1));
        // 查询完成后、监听接到事件前内容改变：仍打开来源，但不闪烁错误块。
        std::fs::write(dir.path().join("b.md"), "# 已改动\n\n前面多了一段\n\n[[a]]\n").unwrap();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("backlink-0").unwrap();
        cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let editor = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx);
            assert_eq!(editor.path(), &b);
            assert!(editor.highlighted_block().is_none(), "stale position must not highlight another block");
        });

        // 连续切换及关闭不能被在途查询的旧结果覆盖：两页都关掉后停在空白页，反链面板是空的。
        workspace.update_in(cx, |w, window, cx| {
            w.open_note(WorkspacePath::new("a.md").unwrap(), window, cx);
            w.open_note(b, window, cx);
            for _ in 0..2 {
                let editor = w.open.as_ref().unwrap().editor().cloned().unwrap();
                w.close_editor(&editor, window, cx);
            }
            assert!(w.open.as_ref().unwrap().editor().is_none());
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(view.read(cx).hits().is_empty()));
    }

    /// 真实点击预览里的 wikilink（mouse down、一帧、mouse up——真机上两者之间必有重绘）：
    /// 不能被"点块进编辑态"吃掉，要经 TextView → 编辑器事件 → 工作区解析，打开目标并按标题片段定位。
    #[gpui_kit::test]
    fn clicking_a_wikilink_in_the_preview_opens_target_and_reveals_heading(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("[[B#**标题**]] 见\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        std::fs::write(dir.path().join("b.md"), "# 甲\n\n正文\n\n## 标题\n\n更多\n").unwrap();
        let search = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.clone());
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let source = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap());

        // Standalone fixtures have no watcher; deliver the disk change explicitly.
        cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.read(cx).catalog.invalidate());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let block = cx.debug_bounds("unit-1").expect("段落已渲染");
        let at = block.origin + gpui_kit::point(gpui_kit::px(6.), gpui_kit::px(10.));
        cx.simulate_mouse_down(at, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(at, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::default());

        wait_until(cx, |cx| {
            cx.update(|_, cx| {
                let open = workspace.read(cx).open.as_ref().unwrap();
                let Some(editor) = open.editor() else { return false };
                let e = editor.read(cx);
                e.path().as_str() == "b.md" && e.highlighted_block().is_some()
            })
        });
        cx.update(|_, cx| {
            assert!(!source.read(cx).is_editing(), "点链接不该把来源块切进编辑态");
            let e = workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx);
            // 目标大小写不同（[[B]] → b.md）、片段带行内标记（**标题** → ## 标题）也要命中
            let second = e.headings().get(1).map(|(_, _, id)| *id);
            assert_eq!(e.highlighted_block(), second, "带标题片段的链接应定位到该标题块");
        });
    }

    /// 同名多篇（歧义）：不猜、不创建，编辑器留在原地。
    #[gpui_kit::test]
    fn wikilink_click_on_ambiguous_target_creates_nothing(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("见 [[cargo]]\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        for dir_name in ["x", "y"] {
            std::fs::create_dir_all(dir.path().join(dir_name)).unwrap();
            std::fs::write(dir.path().join(dir_name).join("cargo.md"), "c\n").unwrap();
        }
        let search = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().search.clone());
        wait_until(cx, |cx| cx.update(|_, cx| search.read(cx).phase() == crate::search::Phase::Idle));
        let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap());
        cx.update(|_, cx| {
            editor.update(cx, |_, cx| {
                cx.emit(crate::editor::EditorEvent::LinkClicked { target: "cargo".into(), fragment: None })
            });
        });
        for _ in 0..5 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!dir.path().join("cargo.md").exists(), "歧义目标不能在源目录新建同名文件");
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "a.md");
        });
    }

    /// 未解析链接点击不创建笔记，编辑器留在原地。
    #[gpui_kit::test]
    fn wikilink_click_does_not_create_a_missing_note(cx: &mut TestAppContext) {
        let (dir, _data, workspace) = open(cx, Some("见 [[新笔记]]\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        cx.update(|window, cx| {
            window
                .replace_root(cx, |window, cx| gpui_kit::component::Root::new(workspace.clone(), window, cx));
        });
        let editor = cx.update(|_, cx| workspace.read(cx).open.as_ref().unwrap().editor().cloned().unwrap());
        cx.update(|_, cx| {
            editor.update(cx, |_, cx| {
                cx.emit(crate::editor::EditorEvent::LinkClicked {
                    target: "新笔记".into(), fragment: None
                })
            });
        });
        for _ in 0..5 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!dir.path().join("新笔记.md").exists());
        cx.update(|_, cx| {
            let open = workspace.read(cx).open.as_ref().unwrap();
            assert_eq!(open.editor().unwrap().read(cx).path().as_str(), "a.md");
        });
    }

    #[gpui_kit::test]
    fn dropping_a_tree_note_onto_the_editor_inserts_a_link(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, point, px};
        let (_dir, _data, workspace) = open(cx, Some("正文\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let body = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                workspace.read(cx).open.as_ref().unwrap().editor().unwrap().read(cx).index_snapshot().1
            })
        };
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let from = cx.debug_bounds("file-tree-note:a.md").unwrap().center();
        let onto = cx.debug_bounds("editor").unwrap().center();
        let drag = |cx: &mut VisualTestContext, modifiers: Modifiers| {
            cx.simulate_mouse_move(from, None, Modifiers::default());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(from + point(px(16.), px(0.)), MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(onto, MouseButton::Left, modifiers);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_mouse_up(onto, MouseButton::Left, modifiers);
            cx.run_until_parked();
        };
        drag(cx, Modifiers::default());
        let text = body(cx);
        assert!(text.contains("[[a]]"), "{text}");
        assert!(!text.contains("![[a]]"), "{text}");
        let alt = Modifiers { alt: true, ..Default::default() };
        drag(cx, alt);
        let text = body(cx);
        assert!(text.contains("![[a]]"), "{text}");
    }

    #[gpui_kit::test]
    fn link_preview_setting_is_saved_and_restored(cx: &mut TestAppContext) {
        use crate::paths::LinkPreviewMode;
        let (_dir, data, workspace) = open(cx, Some("body\n"));
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        workspace.update_in(cx, |w, window, cx| {
            w.on_link_preview_command(&crate::actions::LinkPreviewCommand, window, cx)
        });
        assert_eq!(PersistedState::load(data.path()).link_preview, LinkPreviewMode::Command);
    }
}
