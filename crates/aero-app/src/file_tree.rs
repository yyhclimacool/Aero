//! 左侧文件视图（资源管理器）：收藏、workspace 名与路径、笔记与目录树；拖放移动、行内重命名。
//!
//! 只显示文件夹与 `.md`（扩展名隐藏）；`*.assets/` 与其他文件由 `Workspace::notes()` 过滤掉。
//! 文件夹按名称排序，`daily/` 例外按日期倒序。收藏、workspace 标题与树行在同一个 VirtualList 里一起滚动。

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use aero_core::{Workspace, WorkspacePath};
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, VirtualListScrollHandle, h_flex, v_flex, v_virtual_list};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::{CopyNotePath, OpenInNewTab, RevealInFinder, ToggleFavoriteNote, TrashNote};

pub const ROW_HEIGHT: f32 = 28.;
/// 每深一层缩进的宽度
const INDENT: f32 = 14.;

pub enum FileTreeEvent {
    Open(WorkspacePath),
    /// ⌘ 点击 / 中键 / 右键「在新标签页打开」
    OpenInNewTab(WorkspacePath),
    /// 行上的 ☆ 或右键「收藏」
    ToggleFavorite(WorkspacePath),
    Move {
        from: WorkspacePath,
        to: WorkspacePath,
    },
    Reparent {
        path: WorkspacePath,
        parent: Option<WorkspacePath>,
        before: Option<WorkspacePath>,
    },
    Operation(crate::workspace::files::Operation),
}

actions!(file_tree, [RenameSelection]);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = file_tree, no_json)]
pub struct RenameEntry(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = file_tree, no_json)]
pub struct TrashAttachment(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = file_tree, no_json)]
pub struct TopLevelDocument(pub String);

struct RenameInput {
    path: WorkspacePath,
    directory: bool,
    input: Entity<gpui_kit::base::input::InputState>,
    _subscription: Subscription,
}

#[derive(Clone)]
struct DocumentLocation {
    parent: Option<WorkspacePath>,
    next: Option<WorkspacePath>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DocumentDropPosition {
    Before,
    After,
    Inside,
}

#[derive(Clone, PartialEq, Eq)]
struct DocumentDrop {
    target: WorkspacePath,
    parent: Option<WorkspacePath>,
    before: Option<WorkspacePath>,
    position: DocumentDropPosition,
}

fn document_locations(rows: &[aero_core::relations::Row]) -> BTreeMap<WorkspacePath, DocumentLocation> {
    let mut locations = BTreeMap::new();
    let paths: HashSet<_> = rows.iter().map(|row| &row.path).collect();
    let mut siblings = BTreeMap::new();
    for row in rows.iter().rev() {
        let parent = WorkspacePath::new(&format!("{}.md", row.path.parent()))
            .ok()
            .filter(|path| paths.contains(path))
            .or_else(|| WorkspacePath::new(row.path.parent()).ok());
        let next = siblings.insert(row.path.parent().to_owned(), row.path.clone());
        locations.insert(row.path.clone(), DocumentLocation { parent, next });
    }
    locations
}

/// 文件树里拖出来的一项。编辑区接受笔记（插入链接），树内接受移动。
#[derive(Clone)]
pub(crate) struct TreeDrag {
    pub(crate) workspace: String,
    pub(crate) path: WorkspacePath,
    pub(crate) directory: bool,
}

impl TreeDrag {
    fn target(&self, workspace: &str, directory: &str) -> Option<WorkspacePath> {
        if self.workspace != workspace
            || (self.directory
                && (directory == self.path.as_str() || directory.starts_with(&format!("{}/", self.path))))
        {
            return None;
        }
        let target = if directory.is_empty() {
            self.path.file_name().to_owned()
        } else {
            format!("{directory}/{}", self.path.file_name())
        };
        let target = WorkspacePath::new(&target).ok()?;
        (target != self.path).then_some(target)
    }
}

impl Render for TreeDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_sm()
            .child(self.path.file_name().to_owned())
    }
}

impl EventEmitter<FileTreeEvent> for FileTree {}

/// 内存中的目录树。`path` 是 workspace 内的相对目录（根为空串）。
#[derive(Default)]
struct Folder {
    name: String,
    path: String,
    folders: Vec<Folder>,
    notes: Vec<WorkspacePath>,
}

impl Folder {
    fn build(notes: &[WorkspacePath], folders: &[WorkspacePath]) -> Folder {
        let mut root = Folder::default();
        for folder in folders {
            root.ensure_dir(folder.as_str());
        }
        for note in notes {
            root.ensure_dir(note.parent()).notes.push(note.clone());
        }
        root.sort();
        root
    }

    fn ensure_dir(&mut self, dir: &str) -> &mut Folder {
        let mut cur = self;
        let mut prefix = String::new();
        for seg in dir.split('/').filter(|seg| !seg.is_empty()) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            let idx = match cur.folders.iter().position(|f| f.name == seg) {
                Some(i) => i,
                None => {
                    cur.folders.push(Folder {
                        name: seg.to_owned(),
                        path: prefix.clone(),
                        ..Default::default()
                    });
                    cur.folders.len() - 1
                }
            };
            cur = &mut cur.folders[idx];
        }
        cur
    }

    fn sort(&mut self) {
        self.folders.sort_by_key(|f| f.name.to_lowercase());
        // daily/ 按日期（文件名）倒序，其余按名称
        if self.name == "daily" {
            self.notes.sort_by(|a, b| b.stem().cmp(a.stem()));
        } else {
            self.notes.sort_by_key(|n| n.stem().to_lowercase());
        }
        for f in &mut self.folders {
            f.sort();
        }
    }
}

/// 一次磁盘枚举的结果：目录树与每篇笔记的附件。只读磁盘，可以在后台线程做。
struct Scan {
    tree: Result<(Folder, HashSet<WorkspacePath>), String>,
    attachments: BTreeMap<WorkspacePath, Vec<WorkspacePath>>,
    relations: Vec<aero_core::relations::Note>,
    relation_rows: Vec<aero_core::relations::Row>,
    document_locations: BTreeMap<WorkspacePath, DocumentLocation>,
}

#[cfg(test)]
thread_local! {
    static SCAN_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Scan {
    #[cfg(test)]
    fn read(workspace: &Arc<Workspace>) -> Scan {
        #[cfg(test)]
        SCAN_READS.with(|count| count.set(count.get() + 1));
        Self::from_catalog(crate::catalog::Catalog::new(workspace.clone()).snapshot())
    }

    fn from_catalog(snapshot: Result<Arc<crate::catalog::Snapshot>, String>) -> Scan {
        let mut attachments: BTreeMap<WorkspacePath, Vec<WorkspacePath>> = BTreeMap::new();
        let mut relations = Vec::new();
        let tree = snapshot.map(|snapshot| {
            relations = snapshot.relations.clone();
            let notes = snapshot.notes.iter().map(|n| n.path.clone()).collect::<Vec<_>>();
            for entry in &snapshot.attachments.entries {
                if let Some(note) = owner_note(&entry.path) {
                    attachments.entry(note).or_default().push(entry.path.clone());
                }
            }
            (Folder::build(&notes, &snapshot.folders), notes.into_iter().collect())
        });
        let relation_rows = aero_core::relations::rows(&relations);
        let document_locations = document_locations(&relation_rows);
        Scan { tree, attachments, relations, relation_rows, document_locations }
    }
}

#[derive(Clone, Debug)]
enum Row {
    /// 「收藏」分区标题，可折叠
    FavoritesHeader {
        expanded: bool,
    },
    Favorite {
        path: WorkspacePath,
    },
    /// 还没有收藏时的提示
    FavoritesEmpty,
    /// workspace 名与路径，可折叠；也是「移到 workspace 根目录」的落点
    WorkspaceHeader {
        expanded: bool,
    },
    /// 初次扫描尚未完成，不能把空快照当作空 workspace。
    WorkspaceLoading,
    /// workspace 里一篇笔记、一个文件夹都没有
    WorkspaceEmpty,
    Folder {
        path: String,
        name: String,
        depth: usize,
        expanded: bool,
    },
    Note {
        path: WorkspacePath,
        depth: usize,
    },
    /// `<note>.assets/` 里的附件；默认折叠，点笔记行上的 📎 展开（`ui_design.md` 4.1）
    Attachment {
        path: WorkspacePath,
        depth: usize,
    },
}

pub struct FileTree {
    relations: Vec<aero_core::relations::Note>,
    relation_rows: Vec<aero_core::relations::Row>,
    document_locations: BTreeMap<WorkspacePath, DocumentLocation>,
    catalog: Arc<crate::catalog::Catalog>,
    workspace: Arc<Workspace>,
    root: Folder,
    /// 与 root 同一快照的路径索引，监听批次只查询成员关系，不遍历或重建目录树。
    notes: HashSet<WorkspacePath>,
    loading: bool,
    expand_initial_folders: bool,
    reveal_after_scan: bool,
    scan_generation: u64,
    /// 展开的文件夹路径，以及展开了附件的笔记路径（笔记路径带 `.md`，不会与文件夹撞）
    expanded: HashSet<String>,
    /// 笔记 → 它 `<note>.assets/` 下的附件
    attachments: BTreeMap<WorkspacePath, Vec<WorkspacePath>>,
    /// 引用计数报告（后台扫描得来）；没有就不显示"未引用"
    references: Option<aero_core::attachments::References>,
    rows: Vec<Row>,
    row_sizes: Rc<Vec<Size<Pixels>>>,
    selected: Option<WorkspacePath>,
    selected_folder: Option<WorkspacePath>,
    /// 收藏的笔记（工作区持有并持久化，这里只显示）
    favorites: Vec<WorkspacePath>,
    /// 在某个标签页里打开着的笔记
    opened: HashSet<WorkspacePath>,
    favorites_collapsed: bool,
    workspace_collapsed: bool,
    rename_input: Option<RenameInput>,
    /// 后台重扫（`rescan_in_background`）进行中；期间又来请求就置 `scan_again`
    scanning: Option<Task<()>>,
    scan_again: bool,
    scroll: VirtualListScrollHandle,
    /// 点击行后树持有焦点，`⌘⌫` 等树内快捷键（上下文 `FileTree`）才有处可去
    focus_handle: FocusHandle,
    pub error: Option<String>,
    operation_error: Option<String>,
    document_drop: Option<DocumentDrop>,
    document_drop_bounds: Option<Bounds<Pixels>>,
    relation_issues: BTreeMap<WorkspacePath, String>,
}

impl FileTree {
    #[cfg(test)]
    pub fn new(workspace: Arc<Workspace>, cx: &mut Context<Self>) -> Self {
        Self::with_catalog(workspace.clone(), crate::catalog::Catalog::new(workspace), cx)
    }

    pub(crate) fn with_catalog(
        workspace: Arc<Workspace>,
        catalog: Arc<crate::catalog::Catalog>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = FileTree {
            relations: Vec::new(),
            relation_rows: Vec::new(),
            document_locations: BTreeMap::new(),
            catalog,
            workspace,
            root: Folder::default(),
            notes: HashSet::new(),
            loading: true,
            expand_initial_folders: true,
            reveal_after_scan: true,
            scan_generation: 0,
            expanded: HashSet::new(),
            attachments: BTreeMap::new(),
            references: None,
            rows: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            selected: None,
            selected_folder: None,
            favorites: Vec::new(),
            opened: HashSet::new(),
            favorites_collapsed: false,
            workspace_collapsed: false,
            rename_input: None,
            scanning: None,
            scan_again: false,
            scroll: VirtualListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            error: None,
            operation_error: None,
            document_drop: None,
            document_drop_bounds: None,
            relation_issues: BTreeMap::new(),
        };
        this.rebuild_rows();
        this.rescan_in_background(cx);
        this
    }

    /// Finder 拖进文件树：`.md` 复制进落点目录；其他文件拖到笔记上时进入该笔记的 `.assets/`。
    fn import_external(
        &mut self,
        paths: &[std::path::PathBuf],
        directory: &str,
        note: Option<&WorkspacePath>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(FileTreeEvent::Operation(crate::workspace::files::Operation::Import {
            paths: paths.to_vec(),
            directory: directory.to_owned(),
            note: note.cloned(),
        }));
    }

    pub(crate) fn set_operation_error(&mut self, error: Option<String>) {
        self.operation_error = error.clone();
        self.error = error;
    }

    #[cfg(test)]
    pub(crate) fn operation_error(&self) -> Option<&str> {
        self.operation_error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn available_note_path(&self, directory: &str, base: &str) -> WorkspacePath {
        next_note_path(directory, base, |path| self.notes.contains(path) || self.workspace.exists(path))
    }

    /// 重新枚举磁盘上的笔记和目录（包括空目录）与每篇笔记的附件。用户操作之后调用，调用方紧接着要用新树。
    #[cfg(test)]
    pub fn rescan(&mut self) {
        self.scan_generation += 1;
        self.scan_again = false;
        let scan = Scan::read(&self.workspace);
        self.apply(self.scan_generation, scan);
    }

    /// 文件监听触发的重扫放到后台：目录遍历在有安全软件逐个审计文件访问的机器上可能要几秒，
    /// 不能卡住界面。扫描中又来请求就先显示本次结果，再补扫一次，同时最多一个在跑。
    pub fn rescan_in_background(&mut self, cx: &mut Context<Self>) {
        if self.scanning.is_some() {
            // A queued refresh must not invalidate the in-flight snapshot. Busy
            // workspaces may change during every scan, otherwise loading never ends.
            self.scan_again = true;
            return;
        }
        self.scan_generation += 1;
        let generation = self.scan_generation;
        let catalog = self.catalog.clone();
        catalog.invalidate();
        let scan = cx.background_spawn(async move { Scan::from_catalog(catalog.snapshot()) });
        self.scanning = Some(cx.spawn(async move |this, cx| {
            let scan = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.scanning = None;
                this.apply(generation, scan);
                if std::mem::take(&mut this.scan_again) {
                    this.rescan_in_background(cx);
                }
                cx.notify();
            });
        }));
    }

    fn apply(&mut self, generation: u64, scan: Scan) {
        if generation != self.scan_generation {
            return;
        }
        self.loading = false;
        match scan.tree {
            Ok((root, notes)) => {
                // 默认只在首次成功加载时展开第一层；加载期间的显式收起优先。
                if std::mem::take(&mut self.expand_initial_folders) {
                    self.expanded.extend(root.folders.iter().map(|folder| folder.path.clone()));
                }
                self.root = root;
                self.notes = notes;
                self.error = self.operation_error.clone();
            }
            Err(e) => self.error = Some(e),
        }
        self.attachments = scan.attachments;
        self.relations = scan.relations;
        self.relation_rows = scan.relation_rows;
        self.document_locations = scan.document_locations;
        self.document_drop = None;
        self.document_drop_bounds = None;
        if let Some(folder) = &self.selected_folder {
            self.selected =
                WorkspacePath::new(&format!("{folder}.md")).ok().filter(|path| self.notes.contains(path));
        }
        self.rebuild_rows();
        // 普通刷新保留手动滚动位置；只补做初次加载或扫描期间请求的定位。
        if self.reveal_after_scan {
            // An older scan can finish before the one that sees a new note.
            self.reveal_after_scan = !self.scroll_to_selection() && self.scan_again;
        }
    }

    fn scroll_to_selection(&self) -> bool {
        let Some(ix) = self.rows.iter().position(|row| match row {
            Row::Note { path, .. } => self.selected.as_ref() == Some(path),
            Row::Folder { path, .. } => self.selected_folder.as_ref().is_some_and(|p| p.as_str() == path),
            _ => false,
        }) else {
            return false;
        };
        self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        true
    }

    /// 后台扫出来的引用计数（工作区送进来）：用来标出没人引用的附件。
    pub fn set_references(&mut self, references: aero_core::attachments::References, cx: &mut Context<Self>) {
        self.references = Some(references);
        cx.notify();
    }

    /// 笔记行上的 📎：展开 / 收起它的附件。
    fn toggle_attachments(&mut self, note: &WorkspacePath, cx: &mut Context<Self>) {
        if !self.expanded.remove(note.as_str()) {
            self.expanded.insert(note.as_str().to_owned());
        }
        self.rebuild_rows();
        cx.notify();
    }

    /// 工作区送来的收藏列表与打开中的笔记（标签页）。
    pub fn set_favorites(&mut self, favorites: Vec<WorkspacePath>, cx: &mut Context<Self>) {
        if self.favorites != favorites {
            self.favorites = favorites;
            self.rebuild_rows();
            cx.notify();
        }
    }

    pub fn set_opened(&mut self, opened: HashSet<WorkspacePath>, cx: &mut Context<Self>) {
        if self.opened != opened {
            self.opened = opened;
            cx.notify();
        }
    }

    /// 收起所有文件夹（收藏与 workspace 分区保持原样）。
    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expand_initial_folders = false;
        self.expanded.clear();
        self.rebuild_rows();
        cx.notify();
    }

    /// 面包屑点文件夹：展开到它、选中并滚到它那一行。
    pub fn reveal_folder(&mut self, dir: &str, cx: &mut Context<Self>) {
        self.workspace_collapsed = false;
        let mut prefix = String::new();
        for seg in dir.split('/').filter(|s| !s.is_empty()) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            self.expanded.insert(prefix.clone());
        }
        self.selected =
            WorkspacePath::new(&format!("{dir}.md")).ok().filter(|path| self.notes.contains(path));
        self.selected_folder = WorkspacePath::new(dir).ok();
        self.reveal_after_scan = self.loading || self.scanning.is_some();
        self.rebuild_rows();
        self.scroll_to_selection();
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_scanning(&self) -> bool {
        self.scanning.is_some()
    }

    /// 树里是否有这篇笔记（上次 `rescan` 时磁盘上的、且没被忽略规则过滤掉）。
    pub fn contains(&self, path: &WorkspacePath) -> bool {
        self.notes.contains(path)
    }

    /// 当前选中的文件夹（选中的是笔记时取其所在目录），用于新建笔记的位置规则（3.5）。
    pub fn selected_dir(&self) -> Option<String> {
        self.selected_folder
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| self.selected.as_ref().map(|p| p.parent().to_owned()))
    }

    pub fn selected(&self) -> Option<&WorkspacePath> {
        self.selected.as_ref()
    }

    pub fn selected_folder(&self) -> Option<&WorkspacePath> {
        self.selected_folder.as_ref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    pub fn select(&mut self, path: Option<WorkspacePath>, cx: &mut Context<Self>) {
        self.selected_folder = None;
        // 展开到该笔记
        if let Some(p) = &path {
            self.workspace_collapsed = false;
            let mut prefix = String::new();
            for seg in p.parent().split('/').filter(|s| !s.is_empty()) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                self.expanded.insert(prefix.clone());
            }
        }
        self.selected = path;
        self.reveal_after_scan = self.selected.is_some() && (self.loading || self.scanning.is_some());
        self.rebuild_rows();
        self.scroll_to_selection();
        cx.notify();
    }

    fn root_contains_folder(&self, path: &str) -> bool {
        fn contains(folder: &Folder, path: &str) -> bool {
            folder.path == path || folder.folders.iter().any(|child| contains(child, path))
        }
        contains(&self.root, path)
    }

    fn rebuild_rows(&mut self) {
        fn walk(
            f: &Folder,
            depth: usize,
            expanded: &HashSet<String>,
            attachments: &BTreeMap<WorkspacePath, Vec<WorkspacePath>>,
            ordering: &BTreeMap<WorkspacePath, usize>,
            out: &mut Vec<Row>,
        ) {
            for sub in &f.folders {
                if f.notes.iter().any(|note| {
                    note.children_dir().is_some_and(|dir| dir.as_str().eq_ignore_ascii_case(&sub.path))
                }) {
                    continue;
                }
                let is_open = expanded.contains(&sub.path);
                out.push(Row::Folder {
                    path: sub.path.clone(),
                    name: sub.name.clone(),
                    depth,
                    expanded: is_open,
                });
                if is_open {
                    walk(sub, depth + 1, expanded, attachments, ordering, out);
                }
            }
            let mut notes: Vec<_> = f.notes.iter().collect();
            if f.name != "daily" {
                notes.sort_by_key(|note| ordering.get(*note).copied().unwrap_or(usize::MAX));
            }
            for n in notes {
                out.push(Row::Note { path: n.clone(), depth });
                if let Some(sub) = f.folders.iter().find(|sub| {
                    n.children_dir().is_some_and(|dir| dir.as_str().eq_ignore_ascii_case(&sub.path))
                }) && expanded.contains(&sub.path)
                {
                    walk(sub, depth + 1, expanded, attachments, ordering, out);
                }
                if expanded.contains(n.as_str()) {
                    for file in attachments.get(n).into_iter().flatten() {
                        out.push(Row::Attachment { path: file.clone(), depth: depth + 1 });
                    }
                }
            }
        }
        let mut rows = vec![Row::FavoritesHeader { expanded: !self.favorites_collapsed }];
        if !self.favorites_collapsed {
            if self.favorites.is_empty() {
                rows.push(Row::FavoritesEmpty);
            }
            rows.extend(self.favorites.iter().map(|path| Row::Favorite { path: path.clone() }));
        }
        rows.push(Row::WorkspaceHeader { expanded: !self.workspace_collapsed });
        if !self.workspace_collapsed {
            let before = rows.len();
            self.relation_issues = self
                .relation_rows
                .iter()
                .filter_map(|row| row.issue.as_ref().map(|issue| (row.path.clone(), issue.clone())))
                .collect();
            let ordering =
                self.relation_rows.iter().enumerate().map(|(index, row)| (row.path.clone(), index)).collect();
            walk(&self.root, 0, &self.expanded, &self.attachments, &ordering, &mut rows);
            if rows.len() == before {
                rows.push(if self.loading { Row::WorkspaceLoading } else { Row::WorkspaceEmpty });
            }
        }
        self.row_sizes = Rc::new(vec![size(px(200.), px(ROW_HEIGHT)); rows.len()]);
        self.rows = rows;
    }

    fn toggle_section(&mut self, favorites: bool, cx: &mut Context<Self>) {
        if favorites {
            self.favorites_collapsed = !self.favorites_collapsed;
        } else {
            self.workspace_collapsed = !self.workspace_collapsed;
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn toggle_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        self.selected_folder = WorkspacePath::new(path).ok();
        self.selected =
            WorkspacePath::new(&format!("{path}.md")).ok().filter(|path| self.notes.contains(path));
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_owned());
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn open(&mut self, path: WorkspacePath, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(path.clone());
        self.selected_folder = None;
        self.focus_handle.focus(window, cx);
        cx.emit(if new_tab { FileTreeEvent::OpenInNewTab(path) } else { FileTreeEvent::Open(path) });
        cx.notify();
    }

    fn start_rename(&mut self, path: WorkspacePath, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::base::input::{InputEvent, InputState};
        let directory = self.workspace.fs_path(&path).is_dir();
        let name = if directory { path.file_name() } else { path.stem() };
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.set_selected_range(0..name.len(), cx);
            s.focus(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => this.finish_rename(window, cx),
            InputEvent::Blur => {
                this.rename_input = None;
                cx.notify();
            }
            _ => {}
        });
        self.rename_input = Some(RenameInput { path, directory, input, _subscription: subscription });
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.rename_input.as_ref() else { return };
        let value = edit.input.read(cx).value();
        let name = value.trim();
        if name.is_empty()
            || name.starts_with('.')
            || name.ends_with(".assets")
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            self.set_operation_error(Some("请输入有效文件名，不能包含路径或隐藏目录名".into()));
            cx.notify();
            return;
        }
        let attachment = edit.path.as_str().contains(".assets/");
        let name = if edit.directory {
            name.to_owned()
        } else if attachment {
            if name.contains('.') {
                name.to_owned()
            } else {
                match edit.path.as_str().rsplit_once('.') {
                    Some((_, ext)) => format!("{name}.{ext}"),
                    None => name.to_owned(),
                }
            }
        } else if name.ends_with(".md") {
            name.to_owned()
        } else {
            format!("{name}.md")
        };
        let target =
            if edit.path.parent().is_empty() { name } else { format!("{}/{name}", edit.path.parent()) };
        let to = WorkspacePath::new(&target).expect("validated entry name");
        let from = edit.path.clone();
        self.rename_input = None;
        self.set_operation_error(None);
        self.focus_handle.focus(window, cx);
        if from != to && attachment {
            cx.emit(FileTreeEvent::Operation(crate::workspace::files::Operation::AttachmentRename {
                from,
                to,
            }));
        } else if from != to {
            cx.emit(FileTreeEvent::Move { from, to });
        }
        cx.notify();
    }

    fn trash_attachment(&mut self, path: WorkspacePath, cx: &mut Context<Self>) {
        cx.emit(FileTreeEvent::Operation(crate::workspace::files::Operation::Trash { path, note: false }));
    }

    fn document_drop_at(&self, target: &WorkspacePath, y: Pixels) -> Option<DocumentDrop> {
        let location = self.document_locations.get(target)?;
        let (parent, before, position) = if y < px(8.) {
            (location.parent.clone(), Some(target.clone()), DocumentDropPosition::Before)
        } else if y > px(ROW_HEIGHT - 8.) {
            (location.parent.clone(), location.next.clone(), DocumentDropPosition::After)
        } else {
            (Some(target.clone()), None, DocumentDropPosition::Inside)
        };
        Some(DocumentDrop { target: target.clone(), parent, before, position })
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover = theme.list_hover;
        let active = theme.list_active;
        let warning = theme.warning;
        let accent = theme.primary;
        // 树行比 workspace 标题深一层
        let indent = |depth: usize| px(8. + (depth + 1) as f32 * INDENT);
        let row_path = match &self.rows[ix] {
            Row::Folder { path, .. } => Some(path.as_str()),
            // 附件不参与行内重命名（改名要连着引用一起改，见 11 节）
            Row::Note { path, .. } | Row::Attachment { path, .. } => Some(path.as_str()),
            _ => None,
        };
        if let Some(edit) = self.rename_input.as_ref().filter(|edit| Some(edit.path.as_str()) == row_path) {
            return div()
                .id("file-tree-rename-input")
                .debug_selector(|| "file-tree-rename-input".into())
                .w_full()
                .h(px(ROW_HEIGHT))
                .child(gpui_kit::component::input::Input::new(&edit.input))
                .into_any_element();
        }
        let chevron = |expanded: bool| {
            Icon::new(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                .size(px(14.))
                .text_color(muted)
        };

        match self.rows[ix].clone() {
            Row::FavoritesHeader { expanded } => h_flex()
                .id("favorites-header")
                .debug_selector(|| "file-tree-favorites".into())
                .w_full()
                .h(px(ROW_HEIGHT))
                .pl(px(8.))
                .pr_2()
                .gap_1()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(chevron(expanded))
                .child(Icon::new(IconName::Star).size(px(13.)).text_color(muted))
                .child(div().flex_1().child("收藏"))
                .when(!self.favorites.is_empty(), |el| el.child(self.favorites.len().to_string()))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_section(true, cx)))
                .into_any_element(),
            Row::FavoritesEmpty => div()
                .w_full()
                .h(px(ROW_HEIGHT))
                .pl(indent(0))
                .pr_2()
                .flex()
                .items_center()
                .text_xs()
                .text_color(muted)
                .truncate()
                .child("还没有收藏。在笔记上点 ☆ 收藏")
                .into_any_element(),
            Row::Favorite { path } => {
                let exists = self.loading || self.contains(&path);
                let selected = self.selected.as_ref() == Some(&path);
                let (open_path, star_path) = (path.clone(), path.clone());
                let dir = path.parent().to_owned();
                h_flex()
                    .id(("favorite", ix))
                    .debug_selector({
                        let rel = path.as_str().to_owned();
                        move || format!("file-tree-favorite:{rel}")
                    })
                    .group("tree-row")
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pl(indent(0))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(active))
                    .when(!selected, |s| s.hover(move |s| s.bg(hover)))
                    .text_sm()
                    .child(Icon::new(IconName::StarFill).size(px(13.)).text_color(warning))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(!exists, |s| s.text_color(muted).line_through())
                            .child(path.stem().to_owned()),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(dir))
                    .child(self.star_button(ix, &star_path, true, cx))
                    .when(!exists, |el| {
                        el.tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new("这篇笔记已经不在了").build(window, cx)
                        })
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        let new_tab = event.modifiers().platform || event.is_middle_click();
                        this.open(open_path.clone(), new_tab, window, cx)
                    }))
                    .context_menu({
                        let rel = path.as_str().to_owned();
                        move |menu, _, _| {
                            menu.menu("在新标签页打开", Box::new(OpenInNewTab(rel.clone())))
                                .menu("取消收藏", Box::new(ToggleFavoriteNote(rel.clone())))
                        }
                    })
                    .into_any_element()
            }
            Row::WorkspaceHeader { expanded } => {
                let name = self
                    .workspace
                    .root()
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                h_flex()
                    .id("file-tree-root")
                    .debug_selector(|| "file-tree-root".into())
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pl(px(8.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(chevron(expanded))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_section(false, cx)))
                    .can_drop({
                        let workspace = self.workspace.id().to_owned();
                        move |value, _, _| {
                            value.downcast_ref::<gpui_kit::ExternalPaths>().is_some()
                                || value.downcast_ref::<TreeDrag>().is_some_and(|d| {
                                    (!d.directory && d.workspace == workspace)
                                        || d.target(&workspace, "").is_some()
                                })
                        }
                    })
                    .drag_over::<TreeDrag>({
                        let workspace = self.workspace.id().to_owned();
                        move |style, drag, _, _| {
                            if (!drag.directory && drag.workspace == workspace)
                                || drag.target(&workspace, "").is_some()
                            {
                                style.bg(active)
                            } else {
                                style
                            }
                        }
                    })
                    .on_drop(cx.listener(|this, drag: &TreeDrag, _, cx| {
                        if !drag.directory && drag.workspace == this.workspace.id() {
                            cx.emit(FileTreeEvent::Reparent {
                                path: drag.path.clone(),
                                parent: None,
                                before: None,
                            });
                            return;
                        }
                        if let Some(to) = drag.target(this.workspace.id(), "") {
                            cx.emit(FileTreeEvent::Move { from: drag.path.clone(), to });
                        }
                    }))
                    .on_drop(cx.listener(|this, paths: &gpui_kit::ExternalPaths, _, cx| {
                        this.import_external(paths.paths(), "", None, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::WorkspaceEmpty | Row::WorkspaceLoading => div()
                .w_full()
                .h(px(ROW_HEIGHT))
                .pl(indent(0))
                .pr_2()
                .flex()
                .items_center()
                .text_xs()
                .text_color(muted)
                .truncate()
                .child(if self.loading {
                    "正在读取笔记目录…"
                } else {
                    "这个 workspace 还没有笔记。按 ⌘N 新建一篇。"
                })
                .into_any_element(),
            Row::Folder { path, name, depth, expanded } => h_flex()
                .id(("folder", ix))
                .debug_selector({
                    let path = path.clone();
                    move || format!("file-tree-folder:{path}")
                })
                .w_full()
                .h(px(ROW_HEIGHT))
                .pl(indent(depth))
                .pr_2()
                .gap_1()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .when(self.selected_folder.as_ref().is_some_and(|f| f.as_str() == path), |s| s.bg(active))
                .hover(move |s| s.bg(hover))
                .text_sm()
                .child(chevron(expanded))
                .child(
                    Icon::new(if expanded { IconName::FolderOpen } else { IconName::Folder })
                        .size(px(14.))
                        .text_color(muted),
                )
                .child(div().flex_1().truncate().child(name))
                .on_drag(
                    TreeDrag {
                        workspace: self.workspace.id().into(),
                        path: WorkspacePath::new(&path).expect("folder path"),
                        directory: true,
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
                .can_drop({
                    let workspace = self.workspace.id().to_owned();
                    let path = path.clone();
                    move |value, _, _| {
                        value.downcast_ref::<gpui_kit::ExternalPaths>().is_some()
                            || value
                                .downcast_ref::<TreeDrag>()
                                .is_some_and(|d| d.target(&workspace, &path).is_some())
                    }
                })
                .drag_over::<TreeDrag>({
                    let workspace = self.workspace.id().to_owned();
                    let path = path.clone();
                    move |style, drag, _, _| {
                        if drag.target(&workspace, &path).is_some() { style.bg(active) } else { style }
                    }
                })
                .on_drop(cx.listener({
                    let path = path.clone();
                    move |this, drag: &TreeDrag, _, cx| {
                        if let Some(to) = drag.target(this.workspace.id(), &path) {
                            if drag.directory {
                                cx.emit(FileTreeEvent::Move { from: drag.path.clone(), to });
                            } else {
                                cx.emit(FileTreeEvent::Reparent {
                                    path: drag.path.clone(),
                                    parent: WorkspacePath::new(&path).ok(),
                                    before: None,
                                });
                            }
                        }
                    }
                }))
                .on_drop(cx.listener({
                    let path = path.clone();
                    move |this, paths: &gpui_kit::ExternalPaths, _, cx| {
                        this.import_external(paths.paths(), &path, None, cx);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener({
                    let path = path.clone();
                    move |this, _, window, cx| {
                        this.focus_handle.focus(window, cx);
                        this.toggle_folder(&path, cx);
                    }
                }))
                .context_menu({
                    let path = path.clone();
                    move |menu, _, _| menu.menu("重命名", Box::new(RenameEntry(path.clone())))
                })
                .into_any_element(),
            Row::Note { path, depth } => {
                let selected = self.selected.as_ref() == Some(&path);
                let opened = self.opened.contains(&path);
                let favorite = self.favorites.contains(&path);
                let rel = path.as_str().to_owned();
                let child_dir = path.children_dir().filter(|dir| self.root_contains_folder(dir.as_str()));
                let drop_position = self
                    .document_drop
                    .as_ref()
                    .filter(|drop| drop.target == path && cx.has_active_drag())
                    .map(|drop| drop.position);
                h_flex()
                    .id(("note", ix))
                    .debug_selector({
                        let rel = rel.clone();
                        move || format!("file-tree-note:{rel}")
                    })
                    .group("tree-row")
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .relative()
                    .pl(indent(depth))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(active))
                    .when(!selected, |s| s.hover(move |s| s.bg(hover)))
                    .text_sm()
                    .when_some(child_dir, |row, dir| {
                        let selector = format!("file-tree-children:{path}");
                        row.child(
                            div()
                                .id(SharedString::from(selector.clone()))
                                .debug_selector(move || selector.clone())
                                .child(chevron(self.expanded.contains(dir.as_str())))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        this.toggle_folder(dir.as_str(), cx);
                                    }),
                                ),
                        )
                    })
                    // 与文件夹的箭头同宽的一格：打开在某个标签页里的笔记画一个点（4.1 的 ●）
                    .child(div().w(px(14.)).flex_none().flex().justify_center().when(opened, |el| {
                        el.child(
                            div()
                                .debug_selector({
                                    let rel = rel.clone();
                                    move || format!("file-tree-opened:{rel}")
                                })
                                .size(px(5.))
                                .rounded_full()
                                .bg(if selected { theme.foreground } else { muted }),
                        )
                    }))
                    .child(Icon::new(IconName::FileText).size(px(14.)).text_color(if opened {
                        theme.foreground
                    } else {
                        muted
                    }))
                    .child(
                        div().flex_1().truncate().child(
                            self.relations
                                .iter()
                                .find(|note| note.path == path)
                                .map(|note| note.title.clone())
                                .unwrap_or_else(|| path.stem().into()),
                        ),
                    )
                    .map(|el| {
                        let issue = self.relation_issues.get(&path).cloned();
                        el.when_some(issue, |el, issue| {
                            el.child(
                                div()
                                    .id(("relation-issue", ix))
                                    .flex_none()
                                    .child(
                                        Icon::new(IconName::CircleAlert)
                                            .size(px(14.))
                                            .text_color(theme.warning),
                                    )
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(issue.clone())
                                            .build(window, cx)
                                    }),
                            )
                        })
                    })
                    .child(self.star_button(ix, &path, favorite, cx))
                    // 📎 与附件数：点它展开 / 收起附件，不打开笔记（4.1）
                    .when_some(self.attachments.get(&path).map(Vec::len).filter(|n| *n > 0), |el, count| {
                        let note = path.clone();
                        el.child(
                            div()
                                .id(("clip", ix))
                                .debug_selector({
                                    let note = note.clone();
                                    move || format!("file-tree-clip:{note}")
                                })
                                .px_1()
                                .rounded_md()
                                .text_xs()
                                .text_color(muted)
                                .hover(move |s| s.bg(hover))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_attachments(&note, cx);
                                }))
                                .child(format!("📎{count}")),
                        )
                    })
                    .on_drag(
                        TreeDrag {
                            workspace: self.workspace.id().into(),
                            path: path.clone(),
                            directory: false,
                        },
                        {
                            let tree = cx.weak_entity();
                            move |drag, _, window, cx| {
                                let _ = tree.update(cx, |tree, cx| {
                                    tree.document_drop = None;
                                    tree.document_drop_bounds = None;
                                    tree.focus_handle.focus(window, cx);
                                    cx.notify();
                                });
                                cx.new(|_| drag.clone())
                            }
                        },
                    )
                    .can_drop({
                        let workspace = self.workspace.id().to_owned();
                        let target = path.clone();
                        move |value, _, _| {
                            value.downcast_ref::<gpui_kit::ExternalPaths>().is_some()
                                || value.downcast_ref::<TreeDrag>().is_some_and(|drag| {
                                    drag.workspace == workspace
                                        && if drag.directory {
                                            target.children_dir().is_some_and(|dir| {
                                                drag.target(&workspace, dir.as_str()).is_some()
                                            })
                                        } else {
                                            drag.path != target
                                        }
                                })
                        }
                    })
                    .drag_over::<TreeDrag>({
                        let workspace = self.workspace.id().to_owned();
                        let target = path.children_dir().expect("note child directory");
                        move |style, drag, _, _| {
                            if drag.directory && drag.target(&workspace, target.as_str()).is_some() {
                                style.bg(active)
                            } else {
                                style
                            }
                        }
                    })
                    .when_some(drop_position, |el, position| {
                        el.child(
                            div()
                                .debug_selector(move || match position {
                                    DocumentDropPosition::Before => "document-drop-before".into(),
                                    DocumentDropPosition::After => "document-drop-after".into(),
                                    DocumentDropPosition::Inside => "document-drop-inside".into(),
                                })
                                .absolute()
                                .left_0()
                                .right_0()
                                .map(|el| match position {
                                    DocumentDropPosition::Before => el.top_0().h(px(2.)).bg(accent),
                                    DocumentDropPosition::After => el.bottom_0().h(px(2.)).bg(accent),
                                    DocumentDropPosition::Inside => {
                                        el.top_0().bottom_0().border_1().border_color(accent)
                                    }
                                }),
                        )
                    })
                    .on_drag_move(cx.listener({
                        let target = path.clone();
                        move |this, event: &DragMoveEvent<TreeDrag>, _, cx| {
                            let drag = event.drag(cx);
                            if drag.directory
                                || drag.workspace != this.workspace.id()
                                || drag.path == target
                                || !event.bounds.contains(&event.event.position)
                            {
                                return;
                            }
                            let y = event.event.position.y - event.bounds.top();
                            this.document_drop_bounds = Some(event.bounds);
                            let drop = this.document_drop_at(&target, y);
                            if this.document_drop != drop {
                                this.document_drop = drop;
                                cx.notify();
                            }
                        }
                    }))
                    .on_drop(cx.listener({
                        let target = path.clone();
                        move |this, drag: &TreeDrag, _, cx| {
                            if drag.directory {
                                if let Some(to) = target
                                    .children_dir()
                                    .and_then(|dir| drag.target(this.workspace.id(), dir.as_str()))
                                {
                                    cx.emit(FileTreeEvent::Move { from: drag.path.clone(), to });
                                }
                                this.document_drop = None;
                                this.document_drop_bounds = None;
                                cx.notify();
                                return;
                            }
                            if drag.workspace == this.workspace.id() && drag.path != target {
                                let drop = this
                                    .document_drop
                                    .take()
                                    .filter(|d| d.target == target)
                                    .or_else(|| this.document_drop_at(&target, px(ROW_HEIGHT / 2.)));
                                this.document_drop = None;
                                this.document_drop_bounds = None;
                                if let Some(drop) = drop {
                                    cx.emit(FileTreeEvent::Reparent {
                                        path: drag.path.clone(),
                                        parent: drop.parent,
                                        before: drop.before,
                                    });
                                }
                                cx.notify();
                            }
                        }
                    }))
                    .drag_over::<gpui_kit::ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().list_active))
                    .on_drop(cx.listener({
                        let path = path.clone();
                        move |this, paths: &gpui_kit::ExternalPaths, _, cx| {
                            this.import_external(paths.paths(), path.parent(), Some(&path), cx);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        let new_tab = event.modifiers().platform || event.is_middle_click();
                        this.open(path.clone(), new_tab, window, cx)
                    }))
                    // 右键菜单（4.1 的子集；新建走 ⌘N）
                    .context_menu(move |menu, _, _| {
                        menu.menu("在新标签页打开", Box::new(OpenInNewTab(rel.clone())))
                            .menu(
                                if favorite { "取消收藏" } else { "收藏" },
                                Box::new(ToggleFavoriteNote(rel.clone())),
                            )
                            .separator()
                            .menu("重命名", Box::new(RenameEntry(rel.clone())))
                            .menu("移至顶层", Box::new(TopLevelDocument(rel.clone())))
                            .menu("移到废纸篓", Box::new(TrashNote(rel.clone())))
                            .separator()
                            .menu("在 Finder 中显示", Box::new(RevealInFinder(rel.clone())))
                            .menu("复制路径", Box::new(CopyNotePath(rel.clone())))
                    })
                    .into_any_element()
            }
            Row::Attachment { path, depth } => {
                // 报告还没算出来时不显示"未引用"，免得把正常附件误标成孤儿
                let unreferenced = self.references.as_ref().is_some_and(|r| r.count(&path) == 0);
                let file = self.workspace.fs_path(&path);
                h_flex()
                    .id(("attachment", ix))
                    .debug_selector({
                        let rel = path.as_str().to_owned();
                        move || format!("file-tree-attachment:{rel}")
                    })
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pl(indent(depth) + px(18.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_xs()
                    .text_color(muted)
                    .child(div().flex_1().truncate().child(path.file_name().to_owned()))
                    .when(unreferenced, |el| {
                        el.child(
                            div()
                                .debug_selector({
                                    let rel = path.as_str().to_owned();
                                    move || format!("file-tree-orphan:{rel}")
                                })
                                .text_color(warning)
                                .child("未引用"),
                        )
                    })
                    // 双击用系统应用打开（只读，4.1）
                    .on_click(move |event, _, cx| {
                        if matches!(event, ClickEvent::Mouse(click) if click.down.click_count >= 2) {
                            cx.open_url(&crate::paths::file_url(&file));
                        }
                    })
                    .context_menu({
                        let rel = path.as_str().to_owned();
                        move |menu, _, _| {
                            menu.menu("重命名", Box::new(RenameEntry(rel.clone())))
                                .menu("删除", Box::new(TrashAttachment(rel.clone())))
                        }
                    })
                    .into_any_element()
            }
        }
    }
}

impl FileTree {
    /// 行尾的 ☆：悬停这一行才出现，点它收藏 / 取消收藏，不打开笔记。
    fn star_button(
        &self,
        ix: usize,
        path: &WorkspacePath,
        favorite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (pressed, color) =
            (theme.list_active, if favorite { theme.warning } else { theme.muted_foreground });
        let path = path.clone();
        div()
            .id(("star", ix))
            .debug_selector({
                let rel = path.as_str().to_owned();
                move || format!("file-tree-star:{rel}")
            })
            .flex_none()
            .p(px(2.))
            .rounded_sm()
            .invisible()
            .group_hover("tree-row", |s| s.visible())
            .hover(move |s| s.bg(pressed))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(FileTreeEvent::ToggleFavorite(path.clone()));
            }))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(if favorite { "取消收藏" } else { "收藏" })
                    .build(window, cx)
            })
            .child(
                Icon::new(if favorite { IconName::StarFill } else { IconName::Star })
                    .size(px(13.))
                    .text_color(color),
            )
            .into_any_element()
    }
}

/// `notes/a.assets/x.png` → `notes/a.md`；不在某篇笔记附件目录里的附件返回 `None`。
fn owner_note(path: &WorkspacePath) -> Option<WorkspacePath> {
    let at = path.as_str().find(".assets/")?;
    WorkspacePath::new(&format!("{}.md", &path.as_str()[..at])).ok()
}

impl Render for FileTree {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = v_flex()
            .id("file-tree-rows")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .px_1()
            .child(
                v_virtual_list(cx.entity().clone(), "rows", self.row_sizes.clone(), |this, range, _, cx| {
                    range.map(|ix| this.render_row(ix, cx)).collect()
                })
                .track_scroll(&self.scroll),
            )
            .vertical_scrollbar(&self.scroll);

        v_flex()
            .id("file-tree")
            .track_focus(&self.focus_handle)
            .key_context("FileTree")
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<TreeDrag>, _, cx| {
                if this.document_drop_bounds.is_some_and(|bounds| !bounds.contains(&event.event.position)) {
                    this.document_drop = None;
                    this.document_drop_bounds = None;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &RenameSelection, window, cx| {
                if let Some(path) = this.selected.as_ref().or(this.selected_folder.as_ref()).cloned() {
                    this.start_rename(path, window, cx);
                }
            }))
            .on_action(cx.listener(|this, action: &RenameEntry, window, cx| {
                if let Ok(path) = WorkspacePath::new(&action.0) {
                    this.start_rename(path, window, cx);
                }
            }))
            .on_action(cx.listener(|this, action: &TrashAttachment, _, cx| {
                if let Ok(path) = WorkspacePath::new(&action.0) {
                    this.trash_attachment(path, cx);
                }
            }))
            .on_action(cx.listener(|_this, action: &TopLevelDocument, _, cx| {
                if let Ok(path) = WorkspacePath::new(&action.0) {
                    cx.emit(FileTreeEvent::Reparent { path, parent: None, before: None });
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && cx.stop_active_drag(window) {
                    this.document_drop = None;
                    this.document_drop_bounds = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "escape" && this.rename_input.is_some() {
                    this.rename_input = None;
                    this.focus_handle.focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .size_full()
            .when_some(self.error.clone(), |this, err| {
                this.child(div().p_3().text_xs().text_color(cx.theme().danger).child(err))
            })
            .child(list)
    }
}

#[cfg(test)]
fn next_note_path(dir: &str, base: &str, mut taken: impl FnMut(&WorkspacePath) -> bool) -> WorkspacePath {
    let mut n = 0;
    loop {
        let name = if n == 0 { format!("{base}.md") } else { format!("{base} {n}.md") };
        let full = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        let path = WorkspacePath::new(&full).expect("generated note path is valid");
        if !taken(&path) {
            return path;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::{FileTree, Row};
    use aero_core::Workspace;
    use gpui_kit::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use std::sync::Arc;

    fn setup(cx: &mut TestAppContext) -> (tempfile::TempDir, Arc<Workspace>, Entity<FileTree>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::init(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("source/child")).unwrap();
        std::fs::create_dir_all(dir.path().join("empty")).unwrap();
        std::fs::write(dir.path().join("source/a.md"), "# A\n").unwrap();
        std::fs::write(dir.path().join("root.md"), "# Root\n").unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let (tree, _) = cx.add_window_view(|_, cx| FileTree::new(workspace.clone(), cx));
        tree.update(cx, |tree, _| {
            tree.rebuild_rows();
        });
        cx.run_until_parked();
        // Standalone tree fixtures route requests through the same background worker.
        cx.update(|cx| {
            let workspace = workspace.clone();
            cx.subscribe(&tree, move |tree, event, cx| {
                if let super::FileTreeEvent::Operation(operation) = event {
                    let operation = operation.clone();
                    let workspace = workspace.clone();
                    let weak = tree.downgrade();
                    cx.spawn(async move |cx| {
                        let error = cx
                            .background_spawn(async move {
                                crate::workspace::files::execute_test(&workspace, operation)
                                    .unwrap_or_else(Some)
                            })
                            .await;
                        let _ = weak.update(cx, |tree, cx| {
                            tree.set_operation_error(error);
                            tree.rescan_in_background(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            })
            .detach();
        });
        tree.read_with(cx, |tree, _| {
            assert!(!tree.is_scanning(), "setup must wait for the initial scan");
            assert!(tree.contains(&aero_core::WorkspacePath::new("source/a.md").unwrap()));
        });
        (dir, workspace, tree)
    }

    fn large_workspace() -> (tempfile::TempDir, Arc<Workspace>) {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..100 {
            std::fs::write(dir.path().join(format!("{i:04}.md")), "note").unwrap();
        }
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        (dir, workspace)
    }

    #[gpui_kit::test]
    fn background_rescan_preserves_manual_scroll_away_from_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (dir, workspace) = large_workspace();
        let (tree, visual) = cx.add_window_view(|_, cx| FileTree::new(workspace, cx));
        draw(visual);
        let selected = aero_core::WorkspacePath::new("0000.md").unwrap();
        tree.update(visual, |tree, cx| tree.select(Some(selected.clone()), cx));
        draw(visual);
        tree.update(visual, |tree, cx| {
            tree.scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-1400.)));
            cx.notify();
        });
        draw(visual);
        let offset = tree.read_with(visual, |tree, _| tree.scroll.offset());
        assert_eq!(offset.y, gpui_kit::px(-1400.));
        assert!(visual.debug_bounds("file-tree-note:0000.md").is_none());
        std::fs::write(dir.path().join("new.md"), "external addition").unwrap();
        tree.update(visual, |tree, cx| tree.rescan_in_background(cx));
        draw(visual);
        tree.read_with(visual, |tree, _| {
            assert!(tree.contains(&aero_core::WorkspacePath::new("new.md").unwrap()));
            assert_eq!(tree.selected(), Some(&selected));
            assert_eq!(tree.scroll.offset(), offset, "background refresh must not recenter selection");
        });
        tree.update(visual, |tree, cx| {
            tree.rescan();
            cx.notify();
        });
        draw(visual);
        assert_eq!(tree.read_with(visual, |tree, _| tree.scroll.offset()), offset);
    }

    #[gpui_kit::test]
    fn initial_async_selection_reveals_note_after_scan(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_dir, workspace) = large_workspace();
        let (tree, visual) = cx.add_window_view(|_, cx| {
            let mut tree = FileTree::new(workspace, cx);
            tree.select(Some(aero_core::WorkspacePath::new("0099.md").unwrap()), cx);
            assert!(tree.is_scanning());
            tree
        });
        draw(visual);
        assert!(visual.debug_bounds("file-tree-note:0099.md").is_some(), "initial selection must reveal");
        assert!(tree.read_with(visual, |tree, _| tree.scroll.offset().y < gpui_kit::px(0.)));
    }

    #[gpui_kit::test]
    fn explicit_selection_during_pending_rescan_reveals_new_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (dir, workspace) = large_workspace();
        let (tree, visual) = cx.add_window_view(|_, cx| FileTree::new(workspace, cx));
        draw(visual);
        std::fs::write(dir.path().join("new.md"), "new note").unwrap();
        tree.update(visual, |tree, cx| {
            tree.rescan_in_background(cx);
            tree.select(Some(aero_core::WorkspacePath::new("new.md").unwrap()), cx);
        });
        draw(visual);
        assert!(visual.debug_bounds("file-tree-note:new.md").is_some());
        std::fs::create_dir_all(dir.path().join("new-folder/deep")).unwrap();
        tree.update(visual, |tree, cx| {
            tree.rescan_in_background(cx);
            tree.reveal_folder("new-folder/deep", cx);
        });
        draw(visual);
        assert!(visual.debug_bounds("file-tree-folder:new-folder/deep").is_some());
    }

    #[gpui_kit::test]
    fn startup_tree_loads_in_background_and_preserves_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("nested/deep")).unwrap();
        std::fs::write(dir.path().join("nested/deep/n.md"), "note").unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let note = aero_core::WorkspacePath::new("nested/deep/n.md").unwrap();
        let (tree, visual) = cx.add_window_view(|_, cx| {
            let reads = super::SCAN_READS.with(|count| count.get());
            let mut tree = FileTree::new(workspace, cx);
            assert_eq!(super::SCAN_READS.with(|count| count.get()), reads, "no foreground Scan::read");
            assert!(tree.root.folders.is_empty(), "construction must not enumerate the workspace");
            assert!(tree.is_scanning(), "initial population must use the background scanner");
            tree.select(Some(note.clone()), cx);
            tree.set_favorites(vec![note.clone()], cx);
            tree
        });
        visual.run_until_parked();
        tree.read_with(visual, |tree, _| {
            assert!(!tree.is_scanning());
            assert!(tree.contains(&note));
            assert_eq!(tree.selected(), Some(&note));
            assert!(tree.expanded.contains("nested"));
            assert!(tree.expanded.contains("nested/deep"));
            assert!(tree.rows.iter().any(|row| matches!(row, Row::Note { path, .. } if path == &note)));
            assert!(tree.rows.iter().any(|row| matches!(row, Row::Favorite { path } if path == &note)));
        });
    }

    #[gpui_kit::test]
    fn naming_checks_only_candidates_and_preserves_files_missing_from_the_cached_tree(
        cx: &mut TestAppContext,
    ) {
        let (dir, workspace, tree) = setup(cx);
        let path = aero_core::WorkspacePath::new("未命名.md").unwrap();
        std::fs::write(dir.path().join(path.as_str()), "external contents").unwrap();
        let next = tree.read_with(cx, |tree, _| {
            assert!(!tree.contains(&path), "tree deliberately predates the external creation");
            let reads = super::SCAN_READS.with(|count| count.get());
            let next = tree.available_note_path("", "未命名");
            assert_eq!(super::SCAN_READS.with(|count| count.get()), reads);
            next
        });
        assert_eq!(next.as_str(), "未命名 1.md");
        workspace.create_bytes(&next, b"new contents").unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join(path.as_str())).unwrap(), "external contents");
        assert!(workspace.create_bytes(&next, b"must not overwrite").is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join(next.as_str())).unwrap(), "new contents");
    }

    #[gpui_kit::test]
    fn background_refresh_preserves_import_failure_feedback(cx: &mut TestAppContext) {
        let (_dir, _workspace, tree) = setup(cx);
        tree.update(cx, |tree, cx| {
            let reads = super::SCAN_READS.with(|count| count.get());
            tree.import_external(&[std::path::PathBuf::from("/missing-aero-import.txt")], "", None, cx);
            assert_eq!(super::SCAN_READS.with(|count| count.get()), reads);
            assert!(tree.error.is_none(), "the UI only submits the import request");
        });
        cx.run_until_parked();
        tree.read_with(cx, |tree, _| {
            assert!(!tree.is_scanning());
            assert!(tree.error.as_ref().is_some_and(|error| error.contains("missing-aero-import.txt")));
        });
    }

    #[gpui_kit::test]
    fn initial_scan_honors_collapsed_sections_and_revealed_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("nested/deep")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let (tree, visual) = cx.add_window_view(|_, cx| {
            let mut tree = FileTree::new(workspace, cx);
            tree.collapse_all(cx);
            tree.toggle_section(true, cx);
            tree.reveal_folder("nested/deep", cx);
            assert!(tree.rows.iter().any(|row| matches!(row, Row::WorkspaceLoading)));
            tree
        });
        visual.run_until_parked();
        tree.read_with(visual, |tree, _| {
            assert!(!tree.loading);
            assert_eq!(tree.selected_folder().map(|p| p.as_str()), Some("nested/deep"));
            assert!(tree.expanded.contains("nested/deep"));
            assert!(!tree.expanded.contains("other"), "initial expansion must not undo collapse_all");
            assert!(tree.rows.iter().any(|row| matches!(row, Row::FavoritesHeader { expanded: false })));
            assert!(
                tree.rows.iter().any(|row| matches!(row, Row::Folder { path, .. } if path == "nested/deep"))
            );
        });
    }

    #[gpui_kit::test]
    fn background_refresh_updates_membership_without_rebuilding_for_queries(cx: &mut TestAppContext) {
        let (dir, _workspace, tree) = setup(cx);
        let removed = aero_core::WorkspacePath::new("root.md").unwrap();
        let added = aero_core::WorkspacePath::new("source/new.md").unwrap();
        std::fs::remove_file(dir.path().join(removed.as_str())).unwrap();
        std::fs::write(dir.path().join(added.as_str()), "new").unwrap();
        tree.update(cx, |tree, cx| {
            tree.rescan_in_background(cx);
            assert!(tree.is_scanning());
            assert!(tree.contains(&removed));
            assert!(!tree.contains(&added));
        });
        cx.run_until_parked();
        tree.read_with(cx, |tree, _| {
            assert!(!tree.is_scanning());
            assert!(!tree.contains(&removed));
            let row_sizes = tree.row_sizes.clone();
            for _ in 0..2048 {
                assert!(tree.contains(&added));
            }
            assert!(std::rc::Rc::ptr_eq(&row_sizes, &tree.row_sizes));
        });
    }

    #[gpui_kit::test]
    fn stale_scan_cannot_overwrite_a_synchronous_refresh(cx: &mut TestAppContext) {
        let (dir, workspace, tree) = setup(cx);
        let stale = super::Scan::read(&workspace);
        let removed = aero_core::WorkspacePath::new("root.md").unwrap();
        let added = aero_core::WorkspacePath::new("new.md").unwrap();
        std::fs::remove_file(dir.path().join(removed.as_str())).unwrap();
        std::fs::write(dir.path().join(added.as_str()), "new").unwrap();
        tree.update(cx, |tree, cx| {
            tree.rescan_in_background(cx);
            let generation = tree.scan_generation;
            tree.rescan();
            tree.apply(generation, stale);
            assert!(tree.contains(&added));
            assert!(!tree.contains(&removed));
        });
        cx.run_until_parked();
        tree.read_with(cx, |tree, _| {
            assert!(tree.contains(&added));
            assert!(!tree.contains(&removed));
            assert!(!tree.is_scanning());
        });
    }

    #[gpui_kit::test]
    fn queued_rescan_publishes_completed_snapshot_then_catches_up(cx: &mut TestAppContext) {
        let (dir, workspace, tree) = setup(cx);
        let intermediate = aero_core::WorkspacePath::new("intermediate.md").unwrap();
        let latest = aero_core::WorkspacePath::new("latest.md").unwrap();
        std::fs::write(dir.path().join(intermediate.as_str()), "intermediate").unwrap();
        let stale = super::Scan::read(&workspace);
        tree.update(cx, |tree, cx| {
            tree.rescan_in_background(cx);
            let generation = tree.scan_generation;
            std::fs::remove_file(dir.path().join(intermediate.as_str())).unwrap();
            std::fs::write(dir.path().join(latest.as_str()), "latest").unwrap();
            tree.rescan_in_background(cx);
            tree.rescan_in_background(cx);
            assert!(tree.scan_again);
            tree.apply(generation, stale);
            assert!(tree.contains(&intermediate), "queued changes must not discard completed work");
        });
        cx.run_until_parked();
        tree.read_with(cx, |tree, _| {
            assert!(!tree.is_scanning());
            assert!(!tree.scan_again);
            assert!(tree.contains(&latest));
            assert!(!tree.contains(&intermediate));
        });
    }

    #[gpui_kit::test]
    fn changes_during_initial_scan_do_not_leave_the_tree_loading(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("nested")).unwrap();
        std::fs::write(dir.path().join("nested/note.md"), "note").unwrap();
        let workspace = Arc::new(Workspace::open(dir.path()).unwrap());
        let snapshot = super::Scan::read(&workspace);
        let note = aero_core::WorkspacePath::new("nested/note.md").unwrap();
        let (tree, visual) = cx.add_window_view(|_, cx| {
            let mut tree = FileTree::new(workspace, cx);
            let generation = tree.scan_generation;
            // A busy code directory can emit more changes throughout every scan.
            for _ in 0..20 {
                tree.rescan_in_background(cx);
            }
            assert!(tree.scan_again);
            tree.apply(generation, snapshot);
            assert!(!tree.loading, "publish the first completed scan even with a refresh queued");
            assert!(tree.contains(&note));
            assert!(!tree.rows.iter().any(|row| matches!(row, Row::WorkspaceLoading)));
            tree
        });
        visual.run_until_parked();
        tree.read_with(visual, |tree, _| {
            assert!(!tree.is_scanning());
            assert!(!tree.scan_again);
            assert!(tree.contains(&note));
        });
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        draw(cx);
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
        draw(cx);
    }

    #[gpui_kit::test]
    fn workspace_header_uses_one_row_without_a_path_line(cx: &mut TestAppContext) {
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        for _ in 0..2 {
            let header = cx.debug_bounds("file-tree-root").unwrap();
            assert_eq!(header.size.height, gpui_kit::px(super::ROW_HEIGHT));
            let folder = cx.debug_bounds("file-tree-folder:empty").unwrap();
            assert_eq!(folder.top(), header.bottom(), "no blank path row below the workspace name");
            cx.update(|_, cx| {
                let tree = tree.read(cx);
                let ix = tree.rows.iter().position(|row| matches!(row, Row::WorkspaceHeader { .. })).unwrap();
                assert_eq!(tree.row_sizes[ix].height, header.size.height);
            });
            click(cx, "file-tree-root");
            assert!(cx.debug_bounds("file-tree-folder:empty").is_none());
            click(cx, "file-tree-root");
        }
    }

    #[gpui_kit::test]
    fn dropping_finder_files_imports_notes_and_assets(cx: &mut TestAppContext) {
        let (dir, _workspace, tree) = setup(cx);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("新笔记.md"), "# 新\n").unwrap();
        std::fs::write(outside.path().join("图.png"), b"png").unwrap();
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        let drop = |cx: &mut VisualTestContext, selector: &'static str, file: &std::path::Path| {
            draw(cx);
            let at = cx.debug_bounds(selector).expect(selector).center();
            let paths = gpui_kit::ExternalPaths([file.to_path_buf()].into_iter().collect());
            cx.simulate_event(gpui_kit::FileDropEvent::Entered { position: at, paths });
            cx.simulate_event(gpui_kit::FileDropEvent::Submit { position: at });
            draw(cx);
        };
        drop(cx, "file-tree-folder:empty", &outside.path().join("新笔记.md"));
        let err = cx.update(|_, cx| tree.read(cx).error.clone());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("empty/新笔记.md")).map_err(|e| e.to_string()),
            Ok("# 新\n".into()),
            "tree error: {err:?}"
        );
        drop(cx, "file-tree-note:source/a.md", &outside.path().join("图.png"));
        assert_eq!(std::fs::read(dir.path().join("source/a.assets/图.png")).unwrap(), b"png");
        drop(cx, "file-tree-folder:empty", &outside.path().join("图.png"));
        assert!(!dir.path().join("empty/图.png").exists(), "文件夹上不接收非笔记文件");
    }

    #[gpui_kit::test]
    fn file_tree_shows_empty_directories(cx: &mut TestAppContext) {
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        cx.update(|_, cx| {
            assert!(
                tree.read(cx)
                    .rows
                    .iter()
                    .any(|row| matches!(row, Row::Folder { path, .. } if path == "empty")),
                "empty directories must be included in the rendered tree"
            );
        });
        assert!(cx.debug_bounds("file-tree-folder:empty").is_some());
        assert!(cx.debug_bounds("file-tree-folder:source/child").is_some());
    }

    #[gpui_kit::test]
    fn unified_tree_keeps_daily_notes_in_reverse_date_order(cx: &mut TestAppContext) {
        let (dir, _workspace, tree) = setup(cx);
        std::fs::create_dir(dir.path().join("daily")).unwrap();
        for date in ["2026-12-23", "2026-12-24", "2026-12-25"] {
            std::fs::write(dir.path().join(format!("daily/{date}.md")), date).unwrap();
        }
        tree.update(cx, |tree, cx| {
            tree.rescan();
            tree.reveal_folder("daily", cx);
        });
        tree.read_with(cx, |tree, _| {
            let dates = tree
                .rows
                .iter()
                .filter_map(|row| match row {
                    Row::Note { path, .. } if path.parent() == "daily" => Some(path.stem()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(dates, ["2026-12-25", "2026-12-24", "2026-12-23"]);
        });
    }

    #[gpui_kit::test]
    fn unified_tree_merges_paired_folders_and_has_no_view_switch(cx: &mut TestAppContext) {
        let (dir, _workspace, tree) = setup(cx);
        std::fs::create_dir_all(dir.path().join("project")).unwrap();
        std::fs::create_dir_all(dir.path().join("orphan")).unwrap();
        for (path, bytes) in [
            ("project.md", "parent"),
            ("project/child.md", "child"),
            ("orphan/child.md", "orphan"),
            ("empty.md", "empty parent"),
        ] {
            std::fs::write(dir.path().join(path), bytes).unwrap();
        }
        let child = aero_core::WorkspacePath::new("project/child.md").unwrap();
        tree.update(cx, |tree, cx| {
            tree.rescan();
            tree.select(Some(child.clone()), cx);
        });
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        cx.update(|_, cx| {
            let tree = tree.read(cx);
            assert!(
                !tree.rows.iter().any(
                    |row| matches!(row, Row::Folder { path, .. } if path == "project" || path == "empty")
                )
            );
            assert!(tree.rows.iter().any(|row| matches!(row, Row::Folder { path, .. } if path == "orphan")));
            assert!(
                tree.rows.iter().any(|row| matches!(row, Row::Note { path, depth: 1 } if path == &child))
            );
        });
        assert!(cx.debug_bounds("tree-view-toggle").is_none());
        assert!(cx.debug_bounds("file-tree-children:project.md").is_some());
        assert!(cx.debug_bounds("file-tree-children:empty.md").is_some());
        assert_eq!(std::fs::read_to_string(dir.path().join("project/child.md")).unwrap(), "child");
    }

    #[gpui_kit::test]
    fn revealing_a_paired_folder_selects_its_parent_note(cx: &mut TestAppContext) {
        let (dir, _workspace, tree) = setup(cx);
        std::fs::create_dir(dir.path().join("project")).unwrap();
        std::fs::write(dir.path().join("project.md"), "parent").unwrap();
        std::fs::write(dir.path().join("project/child.md"), "child").unwrap();
        tree.update(cx, |tree, cx| {
            tree.rescan();
            tree.reveal_folder("project", cx);
        });
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        cx.update(|_, cx| {
            let tree = tree.read(cx);
            assert_eq!(tree.selected().map(|path| path.as_str()), Some("project.md"));
            assert_eq!(tree.selected_folder().map(|path| path.as_str()), Some("project"));
            assert_eq!(tree.selected_dir().as_deref(), Some("project"));
        });
        assert!(cx.debug_bounds("file-tree-folder:project").is_none());
        assert!(cx.debug_bounds("file-tree-note:project/child.md").is_some());
        tree.update_in(cx, |tree, window, cx| tree.focus(window, cx));
        cx.simulate_keystrokes("f2");
        cx.update(|_, cx| {
            let tree = tree.read(cx);
            let rename = tree.rename_input.as_ref().unwrap();
            assert_eq!(rename.path.as_str(), "project.md");
            assert!(!rename.directory);
        });
    }

    #[gpui_kit::test]
    fn directory_drop_on_a_parent_note_uses_its_children_directory(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point, px};
        use std::{cell::RefCell, rc::Rc};
        let (dir, _workspace, tree) = setup(cx);
        std::fs::write(dir.path().join("project.md"), "parent").unwrap();
        tree.update(cx, |tree, _| tree.rescan());
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let requests = requests.clone();
            cx.subscribe(&tree, move |_, event, _| {
                if let super::FileTreeEvent::Move { from, to } = event {
                    requests.borrow_mut().push((from.to_string(), to.to_string()));
                }
            })
            .detach();
        });
        draw(cx);
        let from = cx.debug_bounds("file-tree-folder:source").unwrap().center();
        let to = cx.debug_bounds("file-tree-note:project.md").unwrap().center();
        cx.simulate_mouse_move(from, None, Modifiers::default());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(from + point(px(10.), px(0.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(cx);
        assert_eq!(requests.borrow().as_slice(), &[("source".into(), "project/source".into())]);
    }

    #[gpui_kit::test]
    fn note_drop_on_an_ordinary_folder_requests_reparenting(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point, px};
        use std::{cell::RefCell, rc::Rc};
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let requests = requests.clone();
            cx.subscribe(&tree, move |_, event, _| {
                if let super::FileTreeEvent::Reparent { path, parent, before } = event {
                    requests.borrow_mut().push((
                        path.to_string(),
                        parent.as_ref().map(ToString::to_string),
                        before.clone(),
                    ));
                }
            })
            .detach();
        });
        draw(cx);
        let from = cx.debug_bounds("file-tree-note:source/a.md").unwrap().center();
        let to = cx.debug_bounds("file-tree-folder:empty").unwrap().center();
        cx.simulate_mouse_move(from, None, Modifiers::default());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(from + point(px(10.), px(0.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(cx);
        assert_eq!(requests.borrow().as_slice(), &[("source/a.md".into(), Some("empty".into()), None)]);
    }

    #[gpui_kit::test]
    fn folder_selection_is_the_new_note_directory(cx: &mut TestAppContext) {
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        click(cx, "file-tree-folder:empty");
        assert_eq!(tree.read_with(cx, |t, _| t.selected_dir()), Some("empty".into()));
    }

    #[gpui_kit::test]
    fn note_drop_previews_match_sibling_order_and_cancel_without_a_request(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point, px};
        use std::{cell::RefCell, rc::Rc};
        let (dir, workspace, tree) = setup(cx);
        let parent_id = aero_core::identity::new_document_id();
        let first_id = aero_core::identity::new_document_id();
        for (name, id, parent, order) in [
            ("p", parent_id.clone(), None, 0),
            ("p/a", first_id.clone(), Some(parent_id.clone()), 1024),
            ("p/a/a-child", aero_core::identity::new_document_id(), Some(first_id), 1024),
            ("p/b", aero_core::identity::new_document_id(), Some(parent_id), 2048),
            ("r", aero_core::identity::new_document_id(), None, 4096),
        ] {
            let parent = parent.map(|id| format!("  parent: {id}\n")).unwrap_or_default();
            let path = dir.path().join(format!("{name}.md"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                dir.path().join(format!("{name}.md")),
                format!("---\naero:\n  id: {id}\n{parent}  order: {order}\n---\n# {name}\n"),
            )
            .unwrap();
        }
        tree.update(cx, |tree, _| {
            tree.expanded.extend(["p".to_owned(), "p/a".to_owned()]);
            tree.apply(tree.scan_generation, super::Scan::read(&workspace));
        });
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let requests = requests.clone();
            cx.subscribe(&tree, move |_, event, _| {
                if let super::FileTreeEvent::Reparent { path, parent, before } = event {
                    requests.borrow_mut().push((path.clone(), parent.clone(), before.clone()));
                }
            })
            .detach();
        });
        let drag = |cx: &mut VisualTestContext, y: gpui_kit::Pixels| {
            draw(cx);
            let from = cx.debug_bounds("file-tree-note:r.md").unwrap().center();
            let bounds = cx.debug_bounds("file-tree-note:p/a.md").unwrap();
            let to = point(bounds.center().x, bounds.top() + y);
            cx.simulate_mouse_move(from, None, Modifiers::default());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(from + point(px(10.), px(0.)), MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            draw(cx);
            assert_eq!(
                cx.debug_bounds("file-tree-note:p/a.md").unwrap(),
                bounds,
                "preview must not move rows"
            );
            to
        };
        let path = |s| aero_core::WorkspacePath::new(s).unwrap();
        for (y, indicator, before) in [
            (px(2.), "document-drop-before", Some(path("p/a.md"))),
            (px(super::ROW_HEIGHT - 2.), "document-drop-after", Some(path("p/b.md"))),
        ] {
            let to = drag(cx, y);
            assert!(cx.debug_bounds(indicator).is_some());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            draw(cx);
            assert_eq!(requests.borrow().last(), Some(&(path("r.md"), Some(path("p.md")), before)));
            assert!(cx.debug_bounds(indicator).is_none());
        }
        let count = requests.borrow().len();
        let to = drag(cx, px(super::ROW_HEIGHT / 2.));
        assert!(cx.debug_bounds("document-drop-inside").is_some());
        cx.simulate_keystrokes("escape");
        draw(cx);
        assert!(cx.debug_bounds("document-drop-inside").is_none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(cx);
        assert_eq!(requests.borrow().len(), count);
        let to = drag(cx, px(2.));
        let blank = point(to.x, cx.debug_bounds("file-tree-note:r.md").unwrap().bottom() + px(120.));
        cx.simulate_mouse_move(blank, MouseButton::Left, Modifiers::default());
        draw(cx);
        assert!(cx.debug_bounds("document-drop-before").is_none());
        cx.simulate_keystrokes("escape");
    }

    #[gpui_kit::test]
    fn tree_drag_moves_files_and_directories_without_opening_them(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, point, px};
        use std::{cell::RefCell, rc::Rc};
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let moves = Rc::new(RefCell::new(Vec::new()));
        let opened = Rc::new(RefCell::new(0));
        cx.update(|_, cx| {
            let moves = moves.clone();
            let opened = opened.clone();
            cx.subscribe(&tree, move |_, event, _| match event {
                super::FileTreeEvent::Move { from, to } => {
                    moves.borrow_mut().push((from.to_string(), to.to_string()))
                }
                super::FileTreeEvent::Open(_) | super::FileTreeEvent::OpenInNewTab(_) => {
                    *opened.borrow_mut() += 1
                }
                super::FileTreeEvent::Reparent { path, parent, before } => {
                    assert!(before.is_none());
                    let target = parent.as_ref().map_or_else(
                        || path.file_name().to_owned(),
                        |parent| format!("{parent}/{}", path.file_name()),
                    );
                    moves.borrow_mut().push((path.to_string(), target));
                }
                super::FileTreeEvent::Operation(_) | super::FileTreeEvent::ToggleFavorite(_) => {}
            })
            .detach();
        });
        for (source, dest, expected) in [
            ("file-tree-note:source/a.md", "file-tree-folder:empty", Some(("source/a.md", "empty/a.md"))),
            ("file-tree-folder:source", "file-tree-folder:empty", Some(("source", "empty/source"))),
            ("file-tree-note:source/a.md", "file-tree-root", Some(("source/a.md", "a.md"))),
            ("file-tree-folder:source", "file-tree-folder:source/child", None),
        ] {
            draw(cx);
            let from = cx.debug_bounds(source).unwrap().center();
            let to = cx.debug_bounds(dest).unwrap().center();
            let count = moves.borrow().len();
            cx.simulate_mouse_move(from, None, Modifiers::default());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(from + point(px(10.), px(0.)), MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            draw(cx);
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            draw(cx);
            if let Some((from, to)) = expected {
                assert_eq!(moves.borrow().len(), count + 1);
                assert_eq!(moves.borrow().last(), Some(&(from.into(), to.into())));
            } else {
                assert_eq!(moves.borrow().len(), count);
            }
        }
        assert_eq!(*opened.borrow(), 0);
    }

    #[gpui_kit::test]
    fn tree_rename_confirms_and_cancels_without_writing_files(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc};
        let (dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let moves = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let sink = moves.clone();
            cx.subscribe(&tree, move |_, event, _| {
                if let super::FileTreeEvent::Move { from, to } = event {
                    sink.borrow_mut().push((from.to_string(), to.to_string()));
                }
            })
            .detach();
        });
        click(cx, "file-tree-note:source/a.md");
        cx.simulate_keystrokes("f2");
        draw(cx);
        cx.simulate_input("renamed");
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(&*moves.borrow(), &[("source/a.md".into(), "source/renamed.md".into())]);
        assert!(dir.path().join("source/a.md").is_file());
        cx.simulate_keystrokes("f2");
        draw(cx);
        cx.simulate_input("cancelled");
        cx.simulate_keystrokes("escape");
        draw(cx);
        assert!(cx.debug_bounds("file-tree-rename-input").is_none());
        assert_eq!(moves.borrow().len(), 1);
        click(cx, "file-tree-folder:empty");
        cx.simulate_keystrokes("f2");
        draw(cx);
        cx.simulate_input("renamed-folder");
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(moves.borrow().last(), Some(&("empty".into(), "renamed-folder".into())));
    }

    /// 资源管理器（4.1）：收藏分区、打开中的笔记带点、⌘ 点击发「新标签页打开」、行尾 ☆ 只切换收藏。
    #[gpui_kit::test]
    fn favorites_opened_markers_and_star_buttons(cx: &mut TestAppContext) {
        use std::{cell::RefCell, collections::HashSet, rc::Rc};
        let (_dir, _workspace, tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        let events = Rc::new(RefCell::new(Vec::<String>::new()));
        cx.update(|_, cx| {
            let sink = events.clone();
            cx.subscribe(&tree, move |_, event, _| {
                sink.borrow_mut().push(match event {
                    super::FileTreeEvent::Open(p) => format!("open:{p}"),
                    super::FileTreeEvent::OpenInNewTab(p) => format!("new-tab:{p}"),
                    super::FileTreeEvent::ToggleFavorite(p) => format!("star:{p}"),
                    _ => "other".into(),
                })
            })
            .detach();
        });
        draw(cx);
        assert!(cx.update(|_, cx| tree.read(cx).rows.iter().any(|r| matches!(r, Row::FavoritesEmpty))));
        let a = aero_core::WorkspacePath::new("source/a.md").unwrap();
        let root = aero_core::WorkspacePath::new("root.md").unwrap();
        cx.update(|_, cx| {
            tree.update(cx, |t, cx| {
                t.set_favorites(vec![a.clone()], cx);
                t.set_opened(HashSet::from([root.clone()]), cx);
            })
        });
        draw(cx);
        assert!(cx.debug_bounds("file-tree-opened:root.md").is_some(), "打开中的笔记带点");
        assert!(cx.debug_bounds("file-tree-opened:source/a.md").is_none());

        click(cx, "file-tree-favorite:source/a.md");
        let row = cx.debug_bounds("file-tree-note:root.md").unwrap().center();
        cx.simulate_click(row, Modifiers::command());
        draw(cx);
        assert_eq!(&*events.borrow(), &["open:source/a.md", "new-tab:root.md"]);

        // ☆ 在悬停的行上出现；点它不打开笔记
        cx.simulate_mouse_move(row, None, Modifiers::default());
        draw(cx);
        click(cx, "file-tree-star:root.md");
        assert_eq!(events.borrow().last().map(String::as_str), Some("star:root.md"));
        assert_eq!(events.borrow().len(), 3);

        click(cx, "file-tree-favorites");
        assert!(cx.debug_bounds("file-tree-favorite:source/a.md").is_none(), "收藏分区可以收起");
        click(cx, "file-tree-root");
        assert!(cx.debug_bounds("file-tree-note:root.md").is_none(), "workspace 分区可以收起");
    }

    #[test]
    fn tree_drop_rejects_cross_workspace_and_noop_targets() {
        let drag = super::TreeDrag {
            workspace: "one".into(),
            path: aero_core::WorkspacePath::new("dir/n.md").unwrap(),
            directory: false,
        };
        assert!(drag.target("two", "target").is_none());
        assert!(drag.target("one", "dir").is_none());
    }

    #[gpui_kit::test]
    fn file_tree_f2_opens_inline_rename(cx: &mut TestAppContext) {
        let (_dir, _workspace, _tree) = setup(cx);
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        click(cx, "file-tree-note:source/a.md");
        cx.simulate_keystrokes("f2");
        draw(cx);
        assert!(cx.debug_bounds("file-tree-rename-input").is_some());
    }

    /// `<note>.assets/` 默认折叠：笔记行上显示 📎 与附件数，点开才列出来；
    /// 后台算出的引用报告把没人引用的标成"未引用"。
    #[gpui_kit::test]
    fn attachments_fold_under_their_note_and_mark_unreferenced_ones(cx: &mut TestAppContext) {
        let (dir, workspace, tree) = setup(cx);
        std::fs::create_dir_all(dir.path().join("source/a.assets")).unwrap();
        std::fs::write(dir.path().join("source/a.assets/used.png"), b"png").unwrap();
        std::fs::write(dir.path().join("source/a.assets/orphan.png"), b"png").unwrap();
        std::fs::write(dir.path().join("source/a.md"), "# A\n\n![[used.png]]\n").unwrap();
        // 附件目录本身不出现在树里
        cx.update(|cx| {
            tree.update(cx, |t, cx| {
                t.rescan();
                cx.notify();
            })
        });
        let cx = &mut VisualTestContext::from_window(cx.windows()[0], cx);
        draw(cx);
        assert!(cx.debug_bounds("file-tree-folder:source/a.assets").is_none(), "附件目录不当文件夹显示");
        assert!(cx.debug_bounds("file-tree-attachment:source/a.assets/used.png").is_none(), "默认折叠");
        let clip = cx.debug_bounds("file-tree-clip:source/a.md").expect("笔记行应有 📎 徽标");

        // 点 📎 展开：两个附件都列出来，且不会顺带打开笔记
        cx.simulate_click(clip.center(), Modifiers::default());
        draw(cx);
        cx.update(|_, cx| assert_eq!(tree.read(cx).selected(), None, "点徽标不选中 / 不打开笔记"));
        for name in ["used.png", "orphan.png"] {
            let selector = format!("file-tree-attachment:source/a.assets/{name}");
            assert!(
                cx.update(|_, cx| tree.read(cx).rows.iter().any(|row| matches!(
                    row,
                    Row::Attachment { path, .. } if path.file_name() == name
                ))),
                "{selector} 应有附件行"
            );
        }
        // 报告还没来时不标"未引用"
        assert!(cx.debug_bounds("file-tree-orphan:source/a.assets/orphan.png").is_none());

        let report = aero_core::attachments::References::read(&workspace).unwrap();
        cx.update(|_, cx| tree.update(cx, |t, cx| t.set_references(report, cx)));
        draw(cx);
        assert!(
            cx.debug_bounds("file-tree-orphan:source/a.assets/orphan.png").is_some(),
            "没人引用的附件要标出来"
        );
        assert!(
            cx.debug_bounds("file-tree-orphan:source/a.assets/used.png").is_none(),
            "被引用的不该标未引用"
        );

        // 再点一次收起
        let clip = cx.debug_bounds("file-tree-clip:source/a.md").unwrap();
        cx.simulate_click(clip.center(), Modifiers::default());
        draw(cx);
        cx.update(|_, cx| {
            assert!(!tree.read(cx).rows.iter().any(|row| matches!(row, Row::Attachment { .. })));
        });
    }
}
