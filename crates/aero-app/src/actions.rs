//! 动作与快捷键（`ui_design.md` 第 14 节，M1a 子集）。
//!
//! 编辑器相关的绑定放在 `Input` 上下文里、并在 `gpui_kit::init` **之后**注册：
//! GPUI 对同一上下文深度的绑定按注册顺序取后者，这样 `up` / `down` / `cmd-z` 先到我们手里，
//! 处理不了（光标不在首行 / 末行）时 `cx.propagate()` 再交还给 gpui-base 的文本控件。

use gpui_kit::*;
use std::collections::BTreeMap;
use std::rc::Rc;

actions!(
    aero,
    [
        Quit,
        /// 关于 Aero
        About,
        /// 检查这个构建是否带更新渠道
        CheckForUpdates,
        /// ⌘,：设置
        OpenSettings,
        /// ⌘H：隐藏 Aero
        Hide,
        /// ⌥⌘H：隐藏其他应用
        HideOthers,
        /// 全部显示
        ShowAll,
        /// 打开文件夹作为 workspace
        OpenWorkspace,
        /// 新建 workspace（选位置，创建 daily/ 与欢迎笔记）
        NewWorkspace,
        /// 回到首次运行页
        CloseWorkspace,
        NewNote,
        ImportNoteCopy,
        MigrateNoteHierarchy,
        /// 今日日记 `daily/YYYY-MM-DD.md`，不存在则创建（3.4）
        OpenDaily,
        ToggleSidebar,
        TogglePanel,
        SplitEditor,
        SplitSameEditor,
        SplitEditorVertical,
        SplitActiveHorizontal,
        SplitActiveVertical,
        CloseEditorPane,
        CloseEditorSplit,
        FocusOtherEditor,
        /// ⌘⌥\：专注模式，只留正文与一条保存 / 冲突指示（`ui_design.md` 2.2）
        ToggleFocusMode,
        /// ⌘[：回到上一条浏览记录（3.3）
        HistoryBack,
        /// ⌘]：前进到下一条浏览记录（3.3）
        HistoryForward,
        /// 手动立即保存
        SaveNow,
        ExportMarkdown,
        ExportHtml,
        ExportJson,
        PrintNote,
        /// 把文件树里选中的笔记（没有则是打开中的笔记）移到废纸篓
        DeleteNote,
        /// ⌘⇧F：左侧栏切到搜索视图并聚焦输入框（`ui_design.md` 4.2）
        OpenSearch,
        /// 本地语义搜索、模型下载与隐私设置
        OpenSearchSettings,
        /// ⌘⇧E：左侧栏切回文件视图，并在树里定位当前笔记
        OpenFiles,
        /// 左侧栏切到标签视图（`ui_design.md` 4.3）
        OpenTags,
        /// 链接悬停预览：悬停 500 ms（8.1）
        LinkPreviewHover,
        /// 链接悬停预览：按住 ⌘ 才显示
        LinkPreviewCommand,
        /// 链接悬停预览：关闭
        LinkPreviewOff,
        /// ⌘P：快速打开（3.2）
        QuickOpen,
        CommandPalette,
        /// ⌘T：在当前标签右边开一个空白的「新标签页」（`ui_design.md` 2.3）
        NewTab,
        /// ⌘W：关闭当前标签页
        CloseTab,
        /// 关闭当前之外的所有标签页
        CloseOtherTabs,
        /// 标签页右键：重命名当前笔记的文件
        RenameActiveTab,
        /// 标签页右键：改 front matter 里的 title，不改文件名
        RetitleActiveTab,
        /// ⌘⇧T：重新打开最近关闭的标签页
        ReopenClosedTab,
        /// ⌘⇧] / ⌃⇥：下一个标签页
        NextTab,
        /// ⌘⇧[ / ⌃⇧⇥：上一个标签页
        PrevTab,
        /// 收藏 / 取消收藏当前笔记
        ToggleFavorite,
        /// 右侧面板切到反链
        ShowBacklinks,
        /// 右侧面板切到大纲
        ShowOutline,
    ]
);

/// ⌘1–⌘8 跳到第 n 个标签页（从 0 数），⌘9 跳到最后一个（`usize::MAX`）
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct ActivateTab(pub usize);

/// 文件树右键菜单：收藏 / 取消收藏某一篇
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct ToggleFavoriteNote(pub String);

/// 文件树右键菜单：在新标签页打开
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct OpenInNewTab(pub String);

actions!(
    picker,
    [
        /// 搜索视图 / 快速打开里 ↑↓ 移动选中项
        SelectPrev,
        SelectNext,
        /// Esc：关闭快速打开 / 从搜索框回到编辑器
        Dismiss,
    ]
);

/// 文件树右键菜单：对某一篇笔记（workspace 相对路径）的操作
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct TrashNote(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct RevealInFinder(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct CopyNotePath(pub String);

/// 标签树右键菜单：把这个标签全库改成新名字（4.4）
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = aero, no_json)]
pub struct RenameTag(pub String);

actions!(
    editor,
    [
        /// 光标在首行时移到上一块，否则交给文本控件
        BlockUp,
        /// 光标在末行时移到下一块
        BlockDown,
        /// ⏎：拆块 / 列表续行；代码块等多行单位里 propagate 给文本控件插入换行。
        /// 必须以动作截获而不是监听 PressEnter：gpui-base 在 submit 模式下会 propagate，
        /// 平台随后把 "\n" 当作输入塞进控件。
        SplitBlock,
        /// 文档级撤销（文本控件自己的撤销栈被绕过，见 9.5）
        DocUndo,
        DocRedo,
        /// Esc：块选中态 → 浏览态（编辑态里的 Esc 由文本控件的 `Escape` 动作冒泡到编辑器，先进块选中态）
        BlurEditor,
        /// 菜单确认或增加列表结构层级，其他输入场景交给文本控件
        MenuConfirm,
        /// ⇧Tab：列表正文降低结构层级，其他输入场景保持原行为
        ListOutdent,
        /// 笔记补全：⇧⏎ 插入并选中显示别名；其余情况仍是软换行。
        LinkAlias,
        /// ⌘K：选区变为行内链接，已有链接选中地址，无选区打开笔记补全。
        EditLink,
        OpenCharacterPalette,
        /// 块选中态（`ui_design.md` 6）：↑↓ 移动选中
        SelectBlockUp,
        SelectBlockDown,
        /// ⇧↑↓：扩展块选区；编辑态里光标在首 / 末行时把选区升级为块选中
        ExtendBlockUp,
        ExtendBlockDown,
        /// ⏎：编辑选中的块（光标在块末）
        EditSelectedBlock,
        /// PDF 块选中时左右翻页，⌘⏎ 在系统阅读器打开。
        PdfPreviousPage,
        PdfNextPage,
        OpenPdf,
        /// ⌫ / ⌦：删除选中的块（可撤销）
        DeleteSelectedBlocks,
        /// ⌘C / ⌘X：把选中的块作为 Markdown 源码复制 / 剪切
        CopySelectedBlocks,
        CutSelectedBlocks,
        /// 全屏看图里的 `Space` / `Esc`：关闭浮层（只在 `ImageViewer` 上下文里绑定，不影响正文输入）
        CloseImageViewer,
        /// `⌘V`：剪贴板里是位图 / 文件就导入到 `<note>.assets/`；是文字就交还给文本控件
        PasteAttachment,
        PastePlainText,
        /// `⌘⇧H`：把上次用过的颜色应用到选中的文字或选中的块（7.7）
        ApplyLastColor,
        /// `⌘/`：打开颜色菜单（7.7）。块菜单（5.3）做出来之后它会变成菜单里的"颜色 ▸"
        OpenColorMenu,
        /// `⌘F`：文档内查找（5.8）；`⌘⌥F` 带上替换行
        OpenFind,
        OpenFindReplace,
        /// 查找条里的 `Esc`
        CloseFind,
        /// 查找条里的 `⏎` / `⇧⏎`
        FindNext,
        FindPrev,
        /// `⌘⇧O`：标题跳转（9 / 14）
        OpenHeadingJump,
        /// 标题跳转里的 `↑` / `↓` / `⏎` / `Esc`
        HeadingJumpPrev,
        HeadingJumpNext,
        ConfirmHeadingJump,
        CloseHeadingJump,
        /// 颜色菜单里的 `Tab` / `Esc`
        ConfirmColorMenu,
        ConfirmSyncSource,
        CloseColorMenu,
        /// 属性条里的 `⏎` / `Esc`（5.1）
        CommitPropertyEdit,
        CancelPropertyEdit,
        /// 当前笔记在「隐藏标记」和「整篇源码」之间换（9.1）
        ToggleNoteSource,
        /// 偏好：聚焦时显示源码，等于原来的 Live Preview（9.1）
        ToggleFocusSource,
    ]
);

/// 颜色菜单里的方向键：`(dx, dy)`，见 `editor::color_menu::step`。
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = editor, no_json)]
pub struct MoveColorMenu(pub i8, pub i8);

/// `⌘⌥0–8` 转换块类型（`ui_design.md` 6 / 7.1）
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = editor, no_json)]
pub struct ConvertBlock(pub u8);

#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = editor, no_json)]
pub struct FormatInline(pub aero_core::inline_format::Format);

/// 可以改键位的快捷键（`ui_design.md` 14）。`defaults` 必须与 [`init`] 里注册的绑定一致：
/// 改键时按这里把默认键位解绑，再注册新键位。编辑器内部的键位（方向键、⏎、⇥）不在此列。
pub struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    pub action: fn() -> Box<dyn Action>,
    /// 默认键位与上下文谓词
    pub defaults: &'static [(&'static str, Option<&'static str>)],
}

pub fn shortcuts() -> &'static [Shortcut] {
    &[
        Shortcut {
            id: "settings",
            label: "设置…",
            action: || Box::new(OpenSettings),
            defaults: &[("cmd-,", None)],
        },
        Shortcut {
            id: "open-workspace",
            label: "打开 Workspace…",
            action: || Box::new(OpenWorkspace),
            defaults: &[("cmd-o", None)],
        },
        Shortcut {
            id: "new-note",
            label: "新建笔记",
            action: || Box::new(NewNote),
            defaults: &[("cmd-n", None)],
        },
        Shortcut {
            id: "open-daily",
            label: "今日日记",
            action: || Box::new(OpenDaily),
            defaults: &[("cmd-shift-d", None)],
        },
        Shortcut {
            id: "save",
            label: "保存笔记",
            action: || Box::new(SaveNow),
            defaults: &[("cmd-s", None)],
        },
        Shortcut {
            id: "search",
            label: "全文搜索",
            action: || Box::new(OpenSearch),
            defaults: &[("cmd-shift-f", None)],
        },
        Shortcut {
            id: "files",
            label: "在文件树中定位当前笔记",
            action: || Box::new(OpenFiles),
            defaults: &[("cmd-shift-e", None)],
        },
        Shortcut {
            id: "quick-open",
            label: "快速打开",
            action: || Box::new(QuickOpen),
            defaults: &[("cmd-p", None)],
        },
        Shortcut {
            id: "command-palette",
            label: "命令面板",
            action: || Box::new(CommandPalette),
            defaults: &[("cmd-shift-p", None)],
        },
        Shortcut {
            id: "sidebar",
            label: "折叠 / 展开左侧栏",
            action: || Box::new(ToggleSidebar),
            defaults: &[("cmd-\\", None)],
        },
        Shortcut {
            id: "panel",
            label: "折叠 / 展开右侧面板",
            action: || Box::new(TogglePanel),
            defaults: &[("cmd-shift-\\", None), ("cmd-|", None)],
        },
        Shortcut {
            id: "focus-mode",
            label: "专注模式",
            action: || Box::new(ToggleFocusMode),
            defaults: &[("cmd-alt-\\", None)],
        },
        Shortcut {
            id: "history-back",
            label: "后退",
            action: || Box::new(HistoryBack),
            defaults: &[("cmd-[", None)],
        },
        Shortcut {
            id: "history-forward",
            label: "前进",
            action: || Box::new(HistoryForward),
            defaults: &[("cmd-]", None)],
        },
        Shortcut {
            id: "new-tab",
            label: "新建标签页",
            action: || Box::new(NewTab),
            defaults: &[("cmd-t", None)],
        },
        Shortcut {
            id: "close-tab",
            label: "关闭标签页",
            action: || Box::new(CloseTab),
            defaults: &[("cmd-w", None)],
        },
        Shortcut {
            id: "reopen-tab",
            label: "重新打开关闭的标签页",
            action: || Box::new(ReopenClosedTab),
            defaults: &[("cmd-shift-t", None)],
        },
        Shortcut {
            id: "next-tab",
            label: "下一个标签页",
            action: || Box::new(NextTab),
            defaults: &[("cmd-shift-]", None), ("cmd-}", None), ("ctrl-tab", None)],
        },
        Shortcut {
            id: "prev-tab",
            label: "上一个标签页",
            action: || Box::new(PrevTab),
            defaults: &[("cmd-shift-[", None), ("cmd-{", None), ("ctrl-shift-tab", None)],
        },
    ]
}

fn shortcut(id: &str) -> Option<&'static Shortcut> {
    shortcuts().iter().find(|shortcut| shortcut.id == id)
}

/// 键位的规范写法：`shift-cmd-p` 与 `cmd-shift-p` 是同一个键位。
fn canonical_keystrokes(keystrokes: &str) -> String {
    let parts: Vec<&str> = keystrokes.split('-').collect();
    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut key = String::new();
    for (ix, part) in parts.iter().enumerate() {
        if part.is_empty() {
            // 末尾的 "-" 本身是键位，例如 "cmd--"
            if ix + 1 == parts.len() {
                key = "-".into();
            }
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "cmd" | "super" | "win" | "platform" => modifiers.push("cmd"),
            "ctrl" | "control" => modifiers.push("ctrl"),
            "alt" | "option" => modifiers.push("alt"),
            "shift" => modifiers.push("shift"),
            "fn" | "function" => modifiers.push("fn"),
            _ => {
                key = part.to_ascii_lowercase();
                if part.len() == 1 && part.as_bytes()[0].is_ascii_uppercase() {
                    modifiers.push("shift");
                }
            }
        }
    }
    modifiers.sort_unstable();
    modifiers.dedup();
    let mut result = modifiers.join("-");
    if !result.is_empty() {
        result.push('-');
    }
    result.push_str(&key);
    result
}

/// 快捷键当前生效的键位：有自定义就用自定义，否则取第一条默认键位。
pub fn effective_keystroke(id: &str, overrides: &BTreeMap<String, String>) -> Option<String> {
    let shortcut = shortcut(id)?;
    match overrides.get(id) {
        Some(custom) => Some(custom.clone()),
        None => shortcut.defaults.first().map(|(keystrokes, _)| (*keystrokes).to_string()),
    }
}

/// 另一个快捷键已经占用了这个键位时，返回它的名字。
pub fn conflicting_shortcut(
    id: &str,
    keystrokes: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<&'static str> {
    let wanted = canonical_keystrokes(keystrokes);
    shortcuts()
        .iter()
        .filter(|shortcut| shortcut.id != id)
        .find(|shortcut| {
            let taken = match overrides.get(shortcut.id) {
                Some(custom) => vec![canonical_keystrokes(custom)],
                None => shortcut.defaults.iter().map(|(default, _)| canonical_keystrokes(default)).collect(),
            };
            taken.contains(&wanted)
        })
        .map(|shortcut| shortcut.label)
}

/// 键位不能用作快捷键的原因；可以就用时返回 `None`。
pub fn keybinding_rejection(
    id: &str,
    keystrokes: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<String> {
    let has_command_modifier = keystrokes.split('-').any(|part| {
        matches!(
            part.to_ascii_lowercase().as_str(),
            "cmd" | "super" | "win" | "platform" | "ctrl" | "control" | "alt" | "option"
        )
    });
    if !has_command_modifier {
        return Some("快捷键要带上 ⌘、⌃ 或 ⌥，否则会和输入正文抢键。".into());
    }
    conflicting_shortcut(id, keystrokes, overrides).map(|label| format!("「{label}」已经用了这个键位。"))
}

fn context_predicate(context: Option<&str>) -> Option<Rc<KeyBindingContextPredicate>> {
    context.map(|context| {
        Rc::new(KeyBindingContextPredicate::parse(context).expect("key binding context must be valid"))
    })
}

fn load_binding(
    keystrokes: &str,
    action: Box<dyn Action>,
    context: Option<&str>,
    cx: &App,
) -> Option<KeyBinding> {
    KeyBinding::load(keystrokes, action, context_predicate(context), false, None, cx).ok()
}

/// 键位能不能解析（保存前先确认，免得写进 `state.toml` 之后注册不上）。
pub fn keybinding_parses(id: &str, keystrokes: &str, cx: &App) -> bool {
    shortcut(id).is_some_and(|shortcut| load_binding(keystrokes, (shortcut.action)(), None, cx).is_some())
}

/// 快捷键当前键位的显示文本（`⌘⌥P`）；解析不了就原样显示。
pub fn shortcut_display(id: &str, overrides: &BTreeMap<String, String>, cx: &App) -> String {
    let Some(keystrokes) = effective_keystroke(id, overrides) else {
        return String::new();
    };
    let Some(shortcut) = shortcut(id) else {
        return keystrokes;
    };
    match load_binding(&keystrokes, (shortcut.action)(), None, cx) {
        Some(binding) => binding
            .keystrokes()
            .iter()
            .map(|key| gpui_kit::component::kbd::Kbd::format(key.as_keystroke()))
            .collect::<Vec<_>>()
            .join(" "),
        None => keystrokes,
    }
}

/// 录到的按键写成键位字符串（与 `KeyBinding::load` 的写法一致）。
pub fn unparse_keystroke(keystroke: &Keystroke) -> String {
    let mut result = String::new();
    if keystroke.modifiers.function {
        result.push_str("fn-");
    }
    if keystroke.modifiers.control {
        result.push_str("ctrl-");
    }
    if keystroke.modifiers.alt {
        result.push_str("alt-");
    }
    if keystroke.modifiers.platform {
        result.push_str("cmd-");
    }
    if keystroke.modifiers.shift {
        result.push_str("shift-");
    }
    result.push_str(&keystroke.key);
    result
}

/// 已经注册进 keymap 的自定义键位（id → 键位），下次应用时据此解绑。
#[derive(Default)]
struct AppliedKeybindings(BTreeMap<String, String>);

impl Global for AppliedKeybindings {}

/// 把自定义键位注册进 keymap：先解绑默认键位，再注册新键位（后注册的胜出）。
/// 恢复默认的快捷键重新注册一遍默认键位，因为之前解绑过。
pub fn apply_keybindings(overrides: &BTreeMap<String, String>, cx: &mut App) {
    let applied = cx.try_global::<AppliedKeybindings>().map(|applied| applied.0.clone()).unwrap_or_default();
    let mut bindings = Vec::new();
    let mut next = BTreeMap::new();
    for shortcut in shortcuts() {
        let custom = overrides.get(shortcut.id).map(String::as_str).filter(|custom| {
            !shortcut
                .defaults
                .iter()
                .any(|(default, _)| canonical_keystrokes(default) == canonical_keystrokes(custom))
        });
        let previous = applied.get(shortcut.id).map(String::as_str);
        let name = (shortcut.action)().name();
        if let Some(previous) = previous
            && Some(previous) != custom
        {
            for (_, context) in shortcut.defaults {
                if let Some(binding) = load_binding(previous, Box::new(Unbind(name.into())), *context, cx) {
                    bindings.push(binding);
                }
            }
        }
        match custom {
            Some(custom) => {
                for (default, context) in shortcut.defaults {
                    if let Some(binding) = load_binding(default, Box::new(Unbind(name.into())), *context, cx)
                    {
                        bindings.push(binding);
                    }
                }
                for (_, context) in shortcut.defaults {
                    if let Some(binding) = load_binding(custom, (shortcut.action)(), *context, cx) {
                        bindings.push(binding);
                    }
                }
                next.insert(shortcut.id.to_string(), custom.to_string());
            }
            None => {
                if previous.is_some() {
                    for (default, context) in shortcut.defaults {
                        if let Some(binding) = load_binding(default, (shortcut.action)(), *context, cx) {
                            bindings.push(binding);
                        }
                    }
                }
            }
        }
    }
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
    cx.set_global(AppliedKeybindings(next));
}

#[derive(Clone, Copy)]
pub enum CommandScope {
    Global,
    Workspace,
    Note,
    NoteTarget,
    Editor,
}

pub struct Command {
    pub id: &'static str,
    pub label: &'static str,
    pub keywords: &'static str,
    pub scope: CommandScope,
    pub action: Box<dyn Action>,
    pub shortcut: String,
}

impl Command {
    fn new(
        id: &'static str,
        label: &'static str,
        keywords: &'static str,
        scope: CommandScope,
        action: impl Action,
    ) -> Self {
        Self { id, label, keywords, scope, action: Box::new(action), shortcut: String::new() }
    }
}

pub fn commands() -> Vec<Command> {
    use CommandScope::*;
    let mut commands = vec![
        Command::new("settings", "设置…", "settings preferences sz", Global, OpenSettings),
        Command::new("about", "关于 Aero", "about version gy", Global, About),
        Command::new("check-updates", "检查更新", "update jcgx", Global, CheckForUpdates),
        Command::new(
            "open-workspace",
            "打开 Workspace…",
            "open workspace folder dkgzq",
            Global,
            OpenWorkspace,
        ),
        Command::new("new-workspace", "新建 Workspace…", "new workspace xjgzq", Global, NewWorkspace),
        Command::new("close-workspace", "关闭 Workspace", "close workspace gbgzq", Workspace, CloseWorkspace),
        Command::new("new-note", "新建笔记", "new note xjbj", Workspace, NewNote),
        Command::new(
            "import-note-copy",
            "作为副本导入…",
            "import markdown copy dr fb",
            Workspace,
            ImportNoteCopy,
        ),
        Command::new(
            "migrate-note-hierarchy",
            "迁移笔记层级…",
            "migration hierarchy qy bj cj",
            Workspace,
            MigrateNoteHierarchy,
        ),
        Command::new("open-daily", "今日日记", "daily journal jrrj", Workspace, OpenDaily),
        Command::new("save", "保存笔记", "save note bcbj", Note, SaveNow),
        Command::new("export-md", "导出 Markdown…", "export markdown dc", Note, ExportMarkdown),
        Command::new("export-html", "导出 HTML…", "export html dc", Note, ExportHtml),
        Command::new("export-json", "导出 JSON…", "export json dc", Note, ExportJson),
        #[cfg(target_os = "macos")]
        Command::new("print-note", "打印笔记…", "print markdown dy", Note, PrintNote),
        Command::new("delete-note", "移到废纸篓", "delete trash ydfzl", NoteTarget, DeleteNote),
        Command::new("quick-open", "快速打开笔记…", "quick open ksdk", Workspace, QuickOpen),
        Command::new("search", "全文搜索", "search find qwss", Workspace, OpenSearch),
        Command::new(
            "search-settings",
            "搜索与隐私…",
            "search privacy semantic model settings ss ys",
            Workspace,
            OpenSearchSettings,
        ),
        Command::new(
            "files",
            "在文件树中定位当前笔记",
            "files explorer reveal locate wjs dw",
            Workspace,
            OpenFiles,
        ),
        Command::new("tags", "显示标签", "tags bq", Workspace, OpenTags),
        Command::new(
            "backlinks",
            "跳到文档链接与反链",
            "backlinks links references fl yy",
            Workspace,
            ShowBacklinks,
        ),
        Command::new("outline", "显示大纲", "outline headings dg", Workspace, ShowOutline),
        Command::new(
            "editor-split",
            "左右分栏 / 合并视图",
            "split editor columns fb hl",
            Workspace,
            SplitEditor,
        ),
        Command::new(
            "editor-split-close",
            "合并为单栏",
            "close merge split editor hf dl",
            Workspace,
            CloseEditorSplit,
        ),
        Command::new(
            "editor-pane-other",
            "切换到另一栏",
            "focus other editor pane qh ly l",
            Workspace,
            FocusOtherEditor,
        ),
        Command::new(
            "editor-pane-split-right",
            "向右拆分活动栏",
            "split active pane right",
            Workspace,
            SplitActiveHorizontal,
        ),
        Command::new(
            "editor-pane-split-down",
            "向下拆分活动栏",
            "split active pane down",
            Workspace,
            SplitActiveVertical,
        ),
        Command::new(
            "editor-pane-close",
            "关闭活动栏，保留笔记",
            "close active pane view",
            Workspace,
            CloseEditorPane,
        ),
        Command::new("editor-split-same", "同篇分栏", "same split editor", Workspace, SplitSameEditor),
        Command::new(
            "editor-split-direction",
            "切换左右 / 上下分栏",
            "vertical horizontal split editor",
            Workspace,
            SplitEditorVertical,
        ),
        Command::new("new-tab", "新建标签页", "new tab xjbqy", Workspace, NewTab),
        Command::new("close-tab", "关闭标签页", "close tab gbbqy", Workspace, CloseTab),
        Command::new(
            "close-other-tabs",
            "关闭其他标签页",
            "close other tabs gbqtbqy",
            Workspace,
            CloseOtherTabs,
        ),
        Command::new(
            "reopen-tab",
            "重新打开关闭的标签页",
            "reopen closed tab cxdk",
            Workspace,
            ReopenClosedTab,
        ),
        Command::new("next-tab", "下一个标签页", "next tab xygbqy", Workspace, NextTab),
        Command::new("prev-tab", "上一个标签页", "previous tab sygbqy", Workspace, PrevTab),
        Command::new(
            "favorite",
            "收藏 / 取消收藏当前笔记",
            "favorite star bookmark pin sc",
            Note,
            ToggleFavorite,
        ),
        Command::new(
            "link-preview-hover",
            "链接预览：悬停",
            "hover preview link ylxf",
            Workspace,
            LinkPreviewHover,
        ),
        Command::new(
            "link-preview-command",
            "链接预览：按住 ⌘",
            "command modifier preview link az",
            Workspace,
            LinkPreviewCommand,
        ),
        Command::new(
            "link-preview-off",
            "链接预览：关闭",
            "disable preview link gb",
            Workspace,
            LinkPreviewOff,
        ),
        Command::new("sidebar", "折叠 / 展开左侧栏", "toggle sidebar zcl", Workspace, ToggleSidebar),
        Command::new("panel", "折叠 / 展开右侧面板", "toggle panel ycmb", Workspace, TogglePanel),
        Command::new("focus-mode", "专注模式", "focus mode zzzms", Workspace, ToggleFocusMode),
        Command::new("history-back", "后退", "back history ht", Workspace, HistoryBack),
        Command::new("history-forward", "前进", "forward history qj", Workspace, HistoryForward),
        Command::new("undo", "撤销", "undo cx", Editor, DocUndo),
        Command::new("redo", "重做", "redo cz", Editor, DocRedo),
        Command::new("edit-link", "插入或编辑链接", "link url insert edit lj", Editor, EditLink),
        #[cfg(target_os = "macos")]
        Command::new("emoji", "表情与符号…", "emoji character symbols bq", Editor, OpenCharacterPalette),
        Command::new("color-last", "应用上次使用的颜色", "color last ysyd", Editor, ApplyLastColor),
        Command::new("color-menu", "颜色…", "color palette ys tsb", Editor, OpenColorMenu),
        Command::new("note-source", "查看源码", "source markdown ckym", Note, ToggleNoteSource),
        Command::new(
            "focus-source",
            "聚焦时显示源码",
            "focus source live preview jjxsxym",
            Workspace,
            ToggleFocusSource,
        ),
        Command::new("quit", "退出 Aero", "quit exit tc", Global, Quit),
    ];
    use aero_core::inline_format::Format;
    for (id, label, keywords, format) in [
        ("format-bold", "粗体", "bold strong ct", Format::Bold),
        ("format-italic", "斜体", "italic emphasis xt", Format::Italic),
        ("format-code", "行内代码", "inline code hndm", Format::Code),
        ("format-strike", "删除线", "strikethrough scx", Format::Strike),
        ("format-highlight", "黄色高亮", "highlight yellow hsgl", Format::Highlight),
    ] {
        commands.push(Command::new(id, label, keywords, Editor, FormatInline(format)));
    }
    for (n, (id, label, keywords)) in [
        ("text", "转换为正文", "text paragraph zw"),
        ("heading-1", "转换为标题 1", "heading 1 bt1"),
        ("heading-2", "转换为标题 2", "heading 2 bt2"),
        ("heading-3", "转换为标题 3", "heading 3 bt3"),
        ("bullet-list", "转换为无序列表", "bullet list wxlb"),
        ("ordered-list", "转换为有序列表", "ordered list yxlb"),
        ("task-list", "转换为任务列表", "task list rwlb"),
        ("quote", "转换为引用", "quote yy"),
        ("code", "转换为代码块", "code dmk"),
    ]
    .into_iter()
    .enumerate()
    {
        commands.push(Command::new(id, label, keywords, Editor, ConvertBlock(n as u8)));
    }
    commands
}

pub fn init(cx: &mut App) {
    use aero_core::inline_format::Format;
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-o", OpenWorkspace, None),
        KeyBinding::new("cmd-n", NewNote, None),
        KeyBinding::new("cmd-shift-d", OpenDaily, None),
        KeyBinding::new("cmd-s", SaveNow, None),
        KeyBinding::new("cmd-backspace", DeleteNote, Some("FileTree")),
        KeyBinding::new("f2", crate::file_tree::RenameSelection, Some("FileTree")),
        KeyBinding::new("cmd-shift-f", OpenSearch, None),
        KeyBinding::new("cmd-shift-e", OpenFiles, None),
        KeyBinding::new("cmd-p", QuickOpen, None),
        KeyBinding::new("cmd-shift-p", CommandPalette, None),
        // 搜索框 / 快速打开里的 ↑↓ / Esc：谓词写成 "Picker > Input"，匹配深度与 Input 自己的绑定相同、
        // 注册更晚，所以先于它们（以及下面编辑器的 up / down）匹配
        KeyBinding::new("up", SelectPrev, Some("Picker > Input")),
        KeyBinding::new("down", SelectNext, Some("Picker > Input")),
        KeyBinding::new("escape", Dismiss, Some("Picker > Input")),
        KeyBinding::new("cmd-\\", ToggleSidebar, None),
        KeyBinding::new("cmd-shift-\\", TogglePanel, None),
        KeyBinding::new("cmd-|", TogglePanel, None),
        KeyBinding::new("cmd-alt-\\", ToggleFocusMode, None),
        // 文本控件里 ⌘[ / ⌘] 仍是缩进 / 取消缩进（`Input` 上下文更深）；浏览态与工作区焦点下才是浏览历史。
        KeyBinding::new("cmd-[", HistoryBack, None),
        KeyBinding::new("cmd-]", HistoryForward, None),
        // 标签页（`ui_design.md` 14）。⇧ 与 [ ] 组合时 macOS 可能报成 { }，两种写法都绑
        KeyBinding::new("cmd-t", NewTab, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-shift-t", ReopenClosedTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-}", NextTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("cmd-shift-[", PrevTab, None),
        KeyBinding::new("cmd-{", PrevTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        // 编辑器：覆盖 gpui-base 同键绑定，处理不了时 propagate
        KeyBinding::new("up", BlockUp, Some("Input")),
        KeyBinding::new("down", BlockDown, Some("Input")),
        KeyBinding::new("enter", SplitBlock, Some("Input")),
        KeyBinding::new("tab", MenuConfirm, Some("Input")),
        KeyBinding::new("shift-tab", ListOutdent, Some("Editor > Input")),
        KeyBinding::new("shift-enter", LinkAlias, Some("Input")),
        KeyBinding::new("cmd-k", EditLink, Some("Editor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", gpui_kit::base::input::SelectAll, Some("Editor")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", gpui_kit::base::input::SelectAll, Some("Editor")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-cmd-space", OpenCharacterPalette, Some("Editor > Input")),
        KeyBinding::new("cmd-b", FormatInline(Format::Bold), Some("Editor")),
        KeyBinding::new("cmd-i", FormatInline(Format::Italic), Some("Editor")),
        KeyBinding::new("cmd-e", FormatInline(Format::Code), Some("Editor")),
        KeyBinding::new("cmd-shift-s", FormatInline(Format::Strike), Some("Editor")),
        KeyBinding::new("cmd-b", FormatInline(Format::Bold), Some("Editor > Input")),
        KeyBinding::new("cmd-i", FormatInline(Format::Italic), Some("Editor > Input")),
        KeyBinding::new("cmd-e", FormatInline(Format::Code), Some("Editor > Input")),
        KeyBinding::new("cmd-shift-s", FormatInline(Format::Strike), Some("Editor > Input")),
        // ⌘⇧H 应用上次用过的颜色（7.7）；没用过菜单时那就是黄色背景，与 `==` 同一条路
        KeyBinding::new("cmd-shift-h", ApplyLastColor, Some("Editor > Input")),
        // ⌘/ 是块菜单的键位（14 节）；块菜单还没做，先直接打开它唯一做好的那一项——颜色
        KeyBinding::new("cmd-/", OpenColorMenu, Some("Editor > Input")),
        // 文档内查找（5.8）：⌘F 比文本控件自己的 Search 更深；查找条里的 ⏎ / ⇧⏎ / Esc 走 FindBar 上下文，
        // 否则编辑器的 enter（拆块）与 escape（退出编辑）会抢走它们
        KeyBinding::new("cmd-f", OpenFind, Some("Editor > Input")),
        KeyBinding::new("cmd-f", OpenFind, Some("Editor")),
        KeyBinding::new("cmd-alt-f", OpenFindReplace, Some("Editor > Input")),
        KeyBinding::new("cmd-alt-f", OpenFindReplace, Some("Editor")),
        KeyBinding::new("cmd-shift-o", OpenHeadingJump, Some("Editor > Input")),
        KeyBinding::new("cmd-shift-o", OpenHeadingJump, Some("Editor")),
        KeyBinding::new("cmd-alt-f", OpenFindReplace, Some("FindBar > Input")),
        KeyBinding::new("enter", FindNext, Some("FindBar > Input")),
        KeyBinding::new("shift-enter", FindPrev, Some("FindBar > Input")),
        KeyBinding::new("escape", CloseFind, Some("FindBar > Input")),
        KeyBinding::new("escape", CloseFind, Some("FindBar")),
        // 标题跳转（9 / 14）：焦点在浮层的查询框上，↑ / ↓ / ⏎ / Esc 都要先于编辑器与文本控件的同键绑定
        KeyBinding::new("up", HeadingJumpPrev, Some("HeadingJump > Input")),
        KeyBinding::new("down", HeadingJumpNext, Some("HeadingJump > Input")),
        KeyBinding::new("enter", ConfirmHeadingJump, Some("HeadingJump > Input")),
        KeyBinding::new("escape", CloseHeadingJump, Some("HeadingJump > Input")),
        KeyBinding::new("up", HeadingJumpPrev, Some("HeadingJump")),
        KeyBinding::new("down", HeadingJumpNext, Some("HeadingJump")),
        KeyBinding::new("enter", ConfirmHeadingJump, Some("HeadingJump")),
        KeyBinding::new("escape", CloseHeadingJump, Some("HeadingJump")),
        // 颜色菜单（7.7）：焦点在菜单的过滤输入框上，这些绑定比控件自己的同键绑定更晚注册，先于它们匹配
        KeyBinding::new("up", MoveColorMenu(0, -1), Some("ColorMenu > Input")),
        KeyBinding::new("down", MoveColorMenu(0, 1), Some("ColorMenu > Input")),
        KeyBinding::new("left", MoveColorMenu(-1, 0), Some("ColorMenu > Input")),
        KeyBinding::new("right", MoveColorMenu(1, 0), Some("ColorMenu > Input")),
        // ⏎ 也要显式绑定：编辑器在 `Input` 上下文里把 enter 接成了拆块，那条绑定同样匹配菜单里的输入框
        KeyBinding::new("enter", ConfirmColorMenu, Some("ColorMenu > Input")),
        KeyBinding::new("tab", ConfirmColorMenu, Some("ColorMenu > Input")),
        KeyBinding::new("escape", CloseColorMenu, Some("ColorMenu > Input")),
        // ⌘/ 是开关：菜单开着时焦点在它自己的输入框上，外面那条绑定匹配不到这里
        KeyBinding::new("cmd-/", CloseColorMenu, Some("ColorMenu > Input")),
        KeyBinding::new("enter", ConfirmSyncSource, Some("SyncPicker > Input")),
        KeyBinding::new("cmd-z", DocUndo, Some("Input")),
        KeyBinding::new("cmd-shift-z", DocRedo, Some("Input")),
        KeyBinding::new("cmd-z", gpui_kit::base::input::Undo, Some("PdfPageInput > Input")),
        KeyBinding::new("cmd-shift-z", gpui_kit::base::input::Redo, Some("PdfPageInput > Input")),
        // 属性条（5.1）：焦点在属性输入框上，⏎ 提交、Esc 收起；⌘Z / ⇧⌘Z 只撤销输入框里的字，不动文档
        KeyBinding::new("enter", CommitPropertyEdit, Some("PropertyBar > Input")),
        KeyBinding::new("escape", CancelPropertyEdit, Some("PropertyBar > Input")),
        KeyBinding::new("cmd-z", gpui_kit::base::input::Undo, Some("PropertyBar > Input")),
        KeyBinding::new("cmd-shift-z", gpui_kit::base::input::Redo, Some("PropertyBar > Input")),
        // 编辑态里 ⇧↑↓ 越过块边界时升级为块选中；否则 propagate 给控件扩展字符选区
        KeyBinding::new("shift-up", ExtendBlockUp, Some("Input")),
        KeyBinding::new("shift-down", ExtendBlockDown, Some("Input")),
        // 浏览态 / 块选中态（编辑器容器持有焦点）。这些绑定在 Input 聚焦时也匹配，但深度更浅，
        // 只在控件那一层的绑定都 propagate 之后才轮到；处理器在没有块选区时 propagate。
        KeyBinding::new("cmd-z", DocUndo, Some("Editor")),
        KeyBinding::new("cmd-shift-z", DocRedo, Some("Editor")),
        KeyBinding::new("escape", BlurEditor, Some("Editor")),
        KeyBinding::new("escape", CloseImageViewer, Some("ImageViewer")),
        KeyBinding::new("space", CloseImageViewer, Some("ImageViewer")),
        // 比文本控件自己的 cmd-v 更具体：先看剪贴板里有没有图片 / 文件，没有就 propagate 回去按文字粘贴
        KeyBinding::new("cmd-v", PasteAttachment, Some("Editor > Input")),
        KeyBinding::new("cmd-v", PasteAttachment, Some("Editor")),
        KeyBinding::new("cmd-shift-v", PastePlainText, Some("Editor > Input")),
        KeyBinding::new("cmd-shift-v", PastePlainText, Some("Editor")),
        KeyBinding::new("up", SelectBlockUp, Some("Editor")),
        KeyBinding::new("down", SelectBlockDown, Some("Editor")),
        KeyBinding::new("shift-up", ExtendBlockUp, Some("Editor")),
        KeyBinding::new("shift-down", ExtendBlockDown, Some("Editor")),
        KeyBinding::new("enter", EditSelectedBlock, Some("Editor")),
        KeyBinding::new("left", PdfPreviousPage, Some("Editor")),
        KeyBinding::new("right", PdfNextPage, Some("Editor")),
        KeyBinding::new("cmd-enter", OpenPdf, Some("Editor")),
        KeyBinding::new("backspace", DeleteSelectedBlocks, Some("Editor")),
        KeyBinding::new("delete", DeleteSelectedBlocks, Some("Editor")),
        KeyBinding::new("cmd-c", CopySelectedBlocks, Some("Editor")),
        KeyBinding::new("cmd-x", CutSelectedBlocks, Some("Editor")),
        KeyBinding::new("cmd-shift-h", ApplyLastColor, Some("Editor")),
        KeyBinding::new("cmd-/", OpenColorMenu, Some("Editor")),
    ]);
    let input_context =
        Rc::new(KeyBindingContextPredicate::parse("Input").expect("Input is a valid key binding context"));
    let convert_block_bindings = (0..=8u8)
        .map(|n| {
            KeyBinding::load(
                &format!("cmd-alt-{n}"),
                Box::new(ConvertBlock(n)),
                Some(input_context.clone()),
                false,
                None,
                cx,
            )
            .expect("generated block conversion key binding is valid")
        })
        .collect::<Vec<_>>();
    cx.bind_keys(convert_block_bindings);
    let activate_tab_bindings = (1..=9usize)
        .map(|n| {
            KeyBinding::load(
                &format!("cmd-{n}"),
                Box::new(ActivateTab(if n == 9 { usize::MAX } else { n - 1 })),
                None,
                false,
                None,
                cx,
            )
            .expect("generated tab activation key binding is valid")
        })
        .collect::<Vec<_>>();
    cx.bind_keys(activate_tab_bindings);

    // 窗口里没人处理时的兜底。隐藏类动作走系统，不经过编辑器。
    cx.on_action(|_: &Quit, cx: &mut App| cx.quit());
    cx.on_action(|_: &Hide, cx: &mut App| cx.hide());
    cx.on_action(|_: &HideOthers, cx: &mut App| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx: &mut App| cx.unhide_other_apps());

    sync_menus(
        MenuState {
            preview: crate::paths::LinkPreviewMode::Hover,
            focus_shows_source: false,
            note_source: false,
        },
        cx,
    );
}

/// 应用菜单，顺序与 macOS 的应用菜单一致。
fn application_menu() -> Menu {
    Menu::new("Aero").items(vec![
        MenuItem::action("关于 Aero", About),
        MenuItem::action("检查更新", CheckForUpdates),
        MenuItem::action("设置…", OpenSettings),
        MenuItem::separator(),
        MenuItem::os_submenu("服务", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action("隐藏 Aero", Hide),
        MenuItem::action("隐藏其他", HideOthers),
        MenuItem::action("全部显示", ShowAll),
        MenuItem::separator(),
        MenuItem::action("退出 Aero", Quit),
    ])
}

pub struct MenuState {
    pub preview: crate::paths::LinkPreviewMode,
    pub focus_shows_source: bool,
    pub note_source: bool,
}

/// 按当前预览设置重画菜单（勾选「悬停 / 按住 ⌘ / 关闭」里的一项）。
pub fn sync_menus(state: MenuState, cx: &mut App) {
    let MenuState { preview, focus_shows_source, note_source } = state;
    use crate::paths::LinkPreviewMode;
    use aero_core::inline_format::Format;
    cx.set_menus(vec![
        application_menu(),
        Menu::new("文件").items(vec![
            MenuItem::action("打开 Workspace…", OpenWorkspace),
            MenuItem::action("新建 Workspace…", NewWorkspace),
            MenuItem::action("关闭 Workspace", CloseWorkspace),
            MenuItem::separator(),
            MenuItem::action("新建笔记", NewNote),
            MenuItem::action("作为副本导入…", ImportNoteCopy),
            MenuItem::action("迁移笔记层级…", MigrateNoteHierarchy),
            MenuItem::action("今日日记", OpenDaily),
            MenuItem::action("保存", SaveNow),
            MenuItem::action("导出 Markdown…", ExportMarkdown),
            MenuItem::action("导出 HTML…", ExportHtml),
            MenuItem::action("导出 JSON…", ExportJson),
            #[cfg(target_os = "macos")]
            MenuItem::action("打印笔记…", PrintNote),
            MenuItem::separator(),
            MenuItem::action("新建标签页", NewTab),
            MenuItem::action("关闭标签页", CloseTab),
            MenuItem::action("重新打开关闭的标签页", ReopenClosedTab),
            MenuItem::separator(),
            MenuItem::action("收藏 / 取消收藏", ToggleFavorite),
            MenuItem::action("移到废纸篓", DeleteNote),
        ]),
        Menu::new("编辑").items(vec![
            MenuItem::action("撤销", DocUndo),
            MenuItem::action("重做", DocRedo),
            MenuItem::separator(),
            MenuItem::action("剪切", gpui_kit::base::input::Cut),
            MenuItem::action("复制", gpui_kit::base::input::Copy),
            MenuItem::action("粘贴", gpui_kit::base::input::Paste),
            MenuItem::action("全选", gpui_kit::base::input::SelectAll),
            MenuItem::separator(),
            MenuItem::action("插入或编辑链接", EditLink),
            MenuItem::separator(),
            MenuItem::action("粗体", FormatInline(Format::Bold)),
            MenuItem::action("斜体", FormatInline(Format::Italic)),
            MenuItem::action("行内代码", FormatInline(Format::Code)),
            MenuItem::action("删除线", FormatInline(Format::Strike)),
            MenuItem::action("黄色高亮", FormatInline(Format::Highlight)),
            MenuItem::action("颜色…", OpenColorMenu),
            MenuItem::action("上次使用的颜色", ApplyLastColor),
            #[cfg(target_os = "macos")]
            MenuItem::separator(),
            #[cfg(target_os = "macos")]
            MenuItem::action("表情与符号…", OpenCharacterPalette),
        ]),
        Menu::new("视图").items(vec![
            MenuItem::action("文件", OpenFiles),
            MenuItem::action("搜索", OpenSearch),
            MenuItem::action("搜索与隐私…", OpenSearchSettings),
            MenuItem::action("标签", OpenTags),
            MenuItem::action("反链", ShowBacklinks),
            MenuItem::action("大纲", ShowOutline),
            MenuItem::separator(),
            MenuItem::action("下一个标签页", NextTab),
            MenuItem::action("上一个标签页", PrevTab),
            MenuItem::separator(),
            MenuItem::action("快速打开…", QuickOpen),
            MenuItem::action("命令面板…", CommandPalette),
            MenuItem::separator(),
            MenuItem::submenu(Menu::new("链接预览").items(vec![
                MenuItem::action("悬停", LinkPreviewHover).checked(preview == LinkPreviewMode::Hover),
                MenuItem::action("按住 ⌘", LinkPreviewCommand).checked(preview == LinkPreviewMode::Command),
                MenuItem::action("关闭", LinkPreviewOff).checked(preview == LinkPreviewMode::Off),
            ])),
            MenuItem::action("查看源码", ToggleNoteSource).checked(note_source),
            MenuItem::action("聚焦时显示源码", ToggleFocusSource).checked(focus_shows_source),
            MenuItem::separator(),
            MenuItem::action("折叠 / 展开左侧栏", ToggleSidebar),
            MenuItem::action("折叠 / 展开右侧面板", TogglePanel),
        ]),
    ]);
}

#[cfg(test)]
mod tests {
    #[test]
    fn custom_keystrokes_override_defaults_and_conflicts_are_detected() {
        use std::collections::BTreeMap;
        let mut overrides = BTreeMap::new();
        assert_eq!(super::effective_keystroke("quick-open", &overrides).as_deref(), Some("cmd-p"));
        assert_eq!(super::conflicting_shortcut("command-palette", "cmd-p", &overrides), Some("快速打开"));
        overrides.insert("quick-open".to_string(), "cmd-alt-p".to_string());
        assert_eq!(super::effective_keystroke("quick-open", &overrides).as_deref(), Some("cmd-alt-p"));
        assert_eq!(
            super::conflicting_shortcut("quick-open", "cmd-alt-p", &overrides),
            None,
            "自己的键位不算冲突"
        );
        assert_eq!(super::conflicting_shortcut("command-palette", "cmd-alt-p", &overrides), Some("快速打开"));
        assert_eq!(
            super::conflicting_shortcut("command-palette", "cmd-p", &overrides),
            None,
            "改掉的默认键位空出来了"
        );
        assert_eq!(
            super::conflicting_shortcut("command-palette", "alt-cmd-p", &overrides),
            Some("快速打开"),
            "修饰键顺序不影响判断"
        );
        assert_eq!(super::effective_keystroke("no-such-shortcut", &overrides), None);
    }

    #[test]
    fn keybindings_need_a_command_modifier_and_must_not_collide() {
        use std::collections::BTreeMap;
        let overrides = BTreeMap::new();
        assert!(super::keybinding_rejection("quick-open", "p", &overrides).is_some(), "单键会和正文抢键");
        assert!(super::keybinding_rejection("quick-open", "shift-p", &overrides).is_some());
        assert_eq!(super::keybinding_rejection("quick-open", "cmd-alt-p", &overrides), None);
        assert_eq!(
            super::keybinding_rejection("command-palette", "cmd-p", &overrides).as_deref(),
            Some("「快速打开」已经用了这个键位。")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn emoji_command_is_scoped_to_the_editor() {
        let command = super::commands()
            .into_iter()
            .find(|command| command.id == "emoji")
            .expect("system emoji command must be discoverable");
        assert_eq!(command.label, "表情与符号…");
        assert!(matches!(command.scope, super::CommandScope::Editor));
        assert!(command.keywords.contains("emoji"));
    }

    #[test]
    fn search_privacy_command_is_available_in_workspace() {
        let command = super::commands()
            .into_iter()
            .find(|c| c.id == "search-settings")
            .expect("search privacy settings must be discoverable");
        assert_eq!(command.label, "搜索与隐私…");
        assert!(matches!(command.scope, super::CommandScope::Workspace));
    }

    #[test]
    fn application_menu_follows_the_platform_order() {
        let labels: Vec<_> = super::application_menu()
            .items
            .iter()
            .filter_map(|item| match item {
                super::MenuItem::Action { name, .. } => Some(name.to_string()),
                super::MenuItem::SystemMenu(menu) => Some(menu.name.to_string()),
                super::MenuItem::Separator | super::MenuItem::Submenu(_) => None,
            })
            .collect();
        assert_eq!(
            labels,
            ["关于 Aero", "检查更新", "设置…", "服务", "隐藏 Aero", "隐藏其他", "全部显示", "退出 Aero",]
        );
    }

    #[test]
    fn focus_mode_is_reachable_from_the_command_palette() {
        let command = super::commands()
            .into_iter()
            .find(|c| c.id == "focus-mode")
            .expect("focus mode must be discoverable without the keyboard shortcut");
        assert!(matches!(command.scope, super::CommandScope::Workspace));
    }

    #[test]
    fn browsing_history_is_reachable_from_the_command_palette() {
        let commands = super::commands();
        let back = commands.iter().find(|c| c.id == "history-back").expect("后退必须能从命令面板找到");
        let forward = commands.iter().find(|c| c.id == "history-forward").expect("前进必须能从命令面板找到");
        assert!(matches!(back.scope, super::CommandScope::Workspace));
        assert!(matches!(forward.scope, super::CommandScope::Workspace));
    }
}
