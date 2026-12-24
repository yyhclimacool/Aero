# M2 标签页与窗口外框验收

更新日期：2026-09-23。对应 [UI 设计 2.1 / 2.3 / 4.1 / 14](../ui_design.md) 与 [方案决策 21](../project_plan.md)。

已交付：多标签页、按三栏对齐的标题栏、编辑区顶部的路径、带收藏的资源管理器、重写的三栏布局与分割线。
还没做：钉住标签页、分栏、资源管理器里的新建文件夹。

已接入（只有无头回归，真实窗口未核对）：`⌘[` / `⌘]` 浏览历史、Workspace 切换器、专注模式（见文末「导航壳层」），`⌘F` / `⌘⌥F` 文档内查找与替换（见文末「文档内查找」），`⌘⇧O` 标题跳转（见文末「标题跳转」），主题 / 正文字体与字号 / 正文列宽 / 自定义快捷键（见文末「个性化」）。

## 范围

- **标签页**：每篇文档一页。打开已打开的笔记就切过去；当前是空白的「新标签页」就放进这一页；否则在当前标签右边新开。搜索 ↑↓ 预览共用一个预览页（标题斜体），⏎、编辑或双击标签后留下来。`+` / ⌘T 开空白页（新建笔记、打开笔记、关闭标签页三个入口）。⌘W 关闭并停在右边那页，关掉最后一页留一张空白页；⌘⇧T 重开；⌘⇧[ ] 或 ⌃⇥ / ⌃⇧⇥ 切换；⌘1–8 第 n 页、⌘9 最后一页；中键关闭；拖动排序。命令面板另有关闭其他标签页。
- **没显示的页**：保留自己的编辑器（撤销、滚动），照常自动保存、接文件监听；切走时立刻落盘并进索引，切回时先检查外部修改。重命名、关闭 / 切换 Workspace、退出要求每页都能落盘，有一页保存失败就否决，那页的内容还在。
- **会话**：打开的标签页与当前页按 Workspace 记在 `state.toml`，重启恢复；只加载当前页，其余切到才读盘。已经不在的笔记跳过。
- **标题栏**：左侧栏上方 文件 / 搜索 / 标签 与折叠按钮，中间标签条与 `+`，右侧面板上方 反链 / 大纲 与折叠按钮；收起的一侧只留折叠按钮。点搜索切到搜索视图并聚焦输入框。按钮悬停提示带快捷键。
- **路径**：`Workspace › 文件夹 › 笔记.md`。点文件夹在树里展开并选中，点笔记名定位到笔记，点 Workspace 名切回文件视图；右端 ☆ 收藏。
- **资源管理器**：标题行（新建笔记、全部收起、定位当前笔记）、收藏分区、Workspace 名与路径、目录树，一起滚动，两个分区都可折叠。文件夹展开 / 收起用不同图标；打开在某个标签页里的笔记左边有点；行尾悬停出现 ☆；右键加了「在新标签页打开」「收藏 / 取消收藏」；⌘ 点击、中键在新标签页打开。收藏随改名、移动走，移进废纸篓时移除，外部删掉的显示删除线。
- **三栏与分割线**：两侧宽度固定，窗口变化只改编辑区；放不下时先压右侧面板再压左侧栏，编辑区至少 360 px，窗口放大后原样回来。拖动时整窗保持调整光标、编辑区不响应悬停；拖多少宽多少；往里拖过最小宽度 60 px 收起、同一次拖回来展开，收起状态松手后下次展开回到拖之前的宽度；双击复位。宽度与折叠状态记在 `state.toml`。
- **顺带修掉**：左栏收起后拖右侧分割线，面板直接跳到 480 上限（原来的比例分配把收起的那栏宽度也算进去）；窗口缩放时两侧按比例变宽；状态栏一直被挤出窗口看不到；「新建笔记」「新建 Workspace」两个图标没打进资源包、画成空白；定位高亮在外部重载后落到别的块上。

## 自动化

新增 11 项回归，并按标签页语义改写 2 项旧用例。全量 **564 项通过**（app 328、链接绘制集成 17、core 162、往返 5、index 51、反链计数集成 1）。

- `workspace::layout_tests`（9 项）：每篇文档一页、已打开就切回、空白页复用、⌘9 与循环切换；搜索预览页复用直到 ⏎ 或编辑；关闭停在右边、重开、关其他、最后一页留空白页；切走时落盘且保留编辑器；重启恢复标签页、当前页与收藏且不加载没切到的页；收藏跟着改名、进废纸篓时移除；窗口 1400 / 1100 / 800 / 1400 下两侧宽度与状态栏；分割线拖动、左栏收起时拖右线、拖过最小宽度收起再展开、双击复位并写入 `state.toml`；路径里点文件夹在树里展开并选中。
- `file_tree::tests::favorites_opened_markers_and_star_buttons`：收藏行、打开标记、⌘ 点击发新标签页打开、☆ 只切换收藏不打开、两个分区可收起。
- `branding::tests::every_icon_in_the_source_is_bundled`：源码里每个 `IconName::X` 都能从资源包读到。
- 改写：`failed_save_keeps_its_tab_and_blocks_rename_and_workspace_switching`（保存失败的那页不被丢掉）、`backlinks_refresh_navigate_and_reject_stale_positions`（关掉两页后停在空白页）。

```sh
cargo test -p aero-app --bin aero layout_tests
cargo test -p aero-app -p aero-core -p aero-index
```

## 真实窗口核对

用 `.agents/skills/aero-ui-test`（默认停放窗口，1280×820）逐项点过：从文件树打开第二篇在右边新开一页、两篇都带打开标记；悬停出现 ☆，点它进收藏分区（带计数）；新建子文件夹后展开两层，图标换成打开的文件夹，路径显示 `Workspace › 项目 › 进行中 › 周计划.md`；全部收起后点路径里的「项目」，树展开并选中它；标题栏搜索按钮切到搜索并聚焦，输入后 ↓ 预览；⌘T 空白页、⌘W、⌘⇧T、⌘1；左分割线 260 → 360；左栏收起时右分割线拖 80 pt 面板正好宽 80 pt；拖过最小宽度收起、拖回展开、收起松手后 ⌘\ 回到 260；拖到 420 后双击回到 260。

## 已知限制

- 标签条放不下时各页先压到 84 px，再横向滚动；没有下拉的标签列表。
- 恢复会话不记滚动位置和光标，切到那页时从顶部开始。
- 收藏只收笔记，不收文件夹；收藏分区不能拖动排序。
- 拖分割线时指针离开窗口，宽度停在离开前的位置，回到窗口里继续跟随。

## 导航壳层（Workspace 切换器 / 专注模式 / 浏览历史）

2026-12-22 接入。三项都只有无头回归，真实窗口未核对；下列限制按实现如实写。

**Workspace 切换器**：侧栏底部一行显示当前 Workspace，点开列出最近打开且仍存在的 Workspace（当前项打勾，已删除的目录不列），另有「打开 Workspace…」「新建 Workspace…」。菜单点外面或按 `Esc` 收起。

**专注模式**（`⌘⌥\`）：隐藏两侧面板、标签页条、状态栏与路径行，正文上方留一条 2 px 指示——保存失败 / 磁盘冲突 / 笔记被删用警示色，有未保存改动用淡色，其余透明。再按一次或浏览态下 `Esc` 退出；专注期间 `⌘\` / `⌘⇧\` 不生效，记住的布局不变。标题栏保留系统交通灯与拖窗区域。

**浏览历史**（`⌘[` / `⌘]`）：按标签页记录「笔记 + 块」。块用 `aero_core::index::indexable_leaves` 的序号（与搜索命中同一套编号）；离开时记下所在块，后退回到那一块。点链接、搜索结果、反链入栈；搜索里 `↑↓` 的预览不入栈；后退后再走新路会作废前进方向的旧条目。新开的标签页继承当前页的历史，后退 / 前进落到哪一页，那一页就接着这条历史走。文本控件里 `⌘[` / `⌘]` 仍是缩进 / 取消缩进。

**已知限制**：历史只记块，不记纯滚动位置；同一篇笔记内的定位只更新当前条目，不新增条目；历史不落盘，重启后清空。

**自动化**（`workspace::layout_tests` + `actions::tests`）：

- Workspace 切换器 4 项：列出最近且仍存在的 Workspace 并标出当前项；点一项即切换会话；点外面关闭；`Esc` 关闭。
- 专注模式 3 项：面板 / 标签页条 / 状态栏都不画且有 2 px 指示；同一快捷键与浏览态 `Esc` 退出；专注期间两侧开关不折叠面板。
- 浏览历史 3 项：后退回到离开时的笔记与块、前进回到目的地；预览不入栈；新导航作废前进条目。
- `editor::tests::attention_flag_reports_conflict_deletion_and_failed_save`：专注指示用的 `Editor::needs_attention` 覆盖冲突、被删与保存失败。
- `actions::tests`：`focus-mode`、`history-back`、`history-forward` 都能从命令面板找到。

```sh
cargo test -p aero-app workspace_switcher focus_mode browsing_history
```

## 文档内查找（`⌘F` / `⌘⌥F`）

2026-12-22 接入。只有无头回归，真实窗口未核对。

**行为**：`⌘F` 在编辑区顶部弹出查找条，焦点交给查询框；`⏎` / `⇧⏎` 在命中之间跳转（到头绕回），并把所在块滚到视口上 1/3 处高亮；`⌘⌥F` 展开替换行，「替换」改当前命中（还没跳过时改第一条），「全部替换」改剩下的全部，两者都是可撤销的文档编辑；`Esc` 或关闭按钮收起，焦点回到编辑器。匹配基于源码文本、忽略大小写，所以 `[[` 这类语法也搜得到。文档改动后命中跟着重算。

**已知限制**：高亮是块级的——命中的块给一层底色，块内不做字符级高亮；替换会退出当前块的编辑态（控件区间已失效）；不记查找历史，也不支持正则。

**自动化**（`editor::tests` + `workspace::layout_tests`）：

- `find_matches_source_text_across_blocks_ignoring_case`：跨块计数、忽略大小写、`[[` 也搜得到、无匹配时为 0。
- `find_next_and_previous_walk_matches_and_reveal_their_blocks`：⏎ / ⇧⏎ 逐条定位到所在块，到头绕回。
- `replace_current_and_replace_all_edit_the_document_and_can_be_undone`：替换一条、替换全部，再撤销回原文。
- `find_bar_opens_with_cmd_f_adds_replace_row_and_closes_with_escape`：`⌘F` 弹出、敲字直接参与匹配、`⌘⌥F` 展开替换行、`Esc` 收起。
- `find_bar_buttons_replace_one_and_all_matches`：点进替换框敲替换文本，「替换」「全部替换」按源码改文档。

```sh
cargo test -p aero-app find_
```

## 标题跳转（`⌘⇧O`）

2026-12-22 接入。只有无头回归，真实窗口未核对。

**行为**：`⌘⇧O` 弹出浮层，列出当前笔记的标题（文档顺序，按级别缩进），焦点交给查询框；查询框里的字按子序列模糊匹配，与快速打开同一套打分，分高的在前、同分保持文档顺序；`↑` / `↓` 选行（到头绕回），`⏎` 或点行定位到那个标题并收起，`Esc` 或点浮层外面收起，焦点都还给编辑器；没有匹配时 `⏎` 什么都不动。标题文字取渲染后的行内内容（`**`、`[[ ]]` 这类标记已去掉）；没有标题的笔记显示「这篇笔记没有标题」，过滤后为空显示「没有匹配的标题」。定位与 `[[笔记#标题]]` 片段跳转同一套：滚到视口上 1/3 处并短暂高亮，不进编辑态。

**已知限制**：只列当前笔记，不跨笔记，也不支持 `^块ID`；浮层最多画 80 行；不记上次选中的行，过滤后总从第一行选起。

**自动化**（`editor::tests` + `workspace::layout_tests`）：

- `heading_jump_lists_headings_filters_fuzzily_and_reveals_the_selected_one`：列出全部标题、模糊过滤、`⏎` 定位到选中的标题并收起。
- `heading_jump_without_a_match_confirms_nothing`：没有匹配时 `⏎` 什么都不动，浮层不收起。
- `heading_jump_opens_with_cmd_shift_o_moves_selection_and_closes`：`⌘⇧O` 打开、`↓` 选下一个、`⏎` 定位并收起、重开后 `Esc` 收起。

```sh
cargo test -p aero-app heading_jump
```

## 个性化（主题 / 正文字体与字号 / 正文列宽 / 自定义快捷键）

2026-12-22 接入。全部只有无头回归，真实窗口未核对；字体名是否落到用户选的那款字体尤其要在真实窗口里看。

**主题**（设置 → 外观）：「跟随系统 / 浅色 / 深色」三个按钮，即时生效并写入 `state.toml` 的 `theme`；启动时按偏好应用，跟随系统时系统外观一变就跟着换。

**正文字体 / 字号 / 正文列宽**（设置 → 外观）：

- 字体：输入框 + 「应用」「默认」，下方列出系统已安装的字体名（`TextSystem::all_font_names`，按输入的字过滤，最多 6 条），点一条即应用；写入 `state.toml` 的 `body_font_family`，空串按「没写」处理。
- 字号：步进器，12–28 px，步进 1 px，默认 16 px；越界夹到边界。
- 正文列宽：步进器，480–1200 px，步进 40 px，默认 720 px；窗口比列宽窄时按窗口宽度收窄。
- 字号与列宽改完后正文列的宽度、空段落高度、标题倍数、行内公式与表格列宽跟着换算；代码块仍用等宽字体，不跟正文字体走。

**自定义快捷键**（设置 → 快捷键）：19 项动作逐行列出当前键位，「录制」后按下新键位即改键，`Esc` 取消录制，「默认」恢复出厂键位。

- 键位必须带 ⌘、⌃ 或 ⌥，否则拒绝（会和输入正文抢键）；与另一项快捷键（默认或已改的）撞键时拒绝并给出行内原因，状态与 keymap 都不动。
- 录制期间按键被设置面板截住，不会触发动作；录制时按到的修饰键顺序即落盘顺序（`⌘⌥P` 存成 `alt-cmd-p`，比较时按规范化键位，顺序不同不算冲突）。
- 改键会撤掉该项动作的全部默认键位，只留新键位；恢复默认时重新注册出厂键位。
- 只存与默认不同的项（`state.toml` 的 `keybindings`），启动时应用；改键后命令面板与快捷键提示显示新键位。

**已知限制**：编辑器内部的键位（方向键、`⏎`、`⇥`、块菜单、`⌘F` / `⌘⌥F`、`⌘⇧O` 等）不能改；输入的本机没有的字体名由文本系统回退，不给提示；字号与列宽只有步进器，没有直接输入。

**自动化**（`workspace::tests` + `editor::tests` + `actions::tests` + `paths::tests`）：

- `theme_setting_switches_the_app_theme_and_persists`：点「深色 / 浅色 / 跟随系统」，主题跟着切，`state.toml` 跟着写。
- `appearance_steppers_and_font_input_persist_body_size_width_and_family`：字号与列宽步进、字体输入与「默认」都落盘。
- `body_font_size_and_column_width_follow_the_appearance_preference`：改偏好后正文列宽度与空段落高度跟着变，改回默认后复原。
- `recording_a_shortcut_rebinds_it_and_persists`：录制 `⌘⌥P` 给快速打开，落盘后 `⌘P` 不再打开、`⌘⌥P` 打开。
- `resetting_a_shortcut_restores_its_default_keystroke`：「默认」恢复 `⌘P`。
- `recording_a_conflicting_shortcut_is_rejected`：给命令面板录 `⌘P` 被拒，行内报错，状态不写，`⌘P` 仍是快速打开。
- `startup_applies_persisted_keybindings`：`state.toml` 里的改键在启动时生效。
- `rebindable_shortcut_defaults_match_the_registered_bindings`：19 项默认键位都能在 `actions::init` 注册的绑定里找到。
- `custom_keystrokes_override_defaults_and_conflicts_are_detected`、`keybindings_need_a_command_modifier_and_must_not_collide`：有效键位、冲突判定与修饰键要求。
- `theme_preference_roundtrips_and_defaults_to_system`、`body_appearance_roundtrips_and_defaults_when_missing`、`custom_keybindings_roundtrip_and_default_to_empty`：三项偏好读写与缺省。
- `appearance_clamps_font_size_and_column_width_and_keeps_defaults`：越界夹到边界，没写过用默认值。

```sh
cargo test -p aero-app -- theme_setting theme_preference appearance_ shortcut keybinding custom_keystrokes body_font_size
```

## 左右分栏（2026-12-23）

本节为当前进展；开头 2026-09-23 的「还没做」与测试数字保留为历史。

- 标题条「分栏」并排当前笔记与另一篇已打开笔记，没有另一页时创建空白页；「另一栏」切换活动栏，「合并视图」不关闭笔记。命令面板提供分栏 / 合并及切换另一栏，未占用已有快捷键。
- 每个路径仍只有一个 Tab / Editor，已在另一栏的笔记只激活那一栏，不复制文档。每篇独立滚动、撤销与自动保存；点击正文切活动栏，标签页、文件打开、导航与状态栏跟随活动编辑器，来源编辑器 / 引用事件先恢复来源栏。
- 拖动分割线调整比例，窄窗口限制最小栏宽，双击回到等分；两栏索引、当前标签页与比例按 Workspace 保存，恢复时安全重映射被删除的笔记。关闭可见笔记后收回分栏，原保存失败和退出屏障仍作用于全部编辑器。
- 分栏引用视图独立，继承当前图谱页；单栏使用原共享视图，保留分页刷新和图谱导航连续性，合并视图后恢复共享引用。不会把同一个引用实体绘制在两处。
- 当前仅左右两栏、不同笔记；同篇双视图、任意多栏 / 上下布局、拖动标签分配栏、完整 IME / 焦点及长文性能矩阵仍开放。

新增 8 项布局回归，覆盖实体唯一性、独立输入 / 撤销、关闭保护、独立引用、来源导航、拖宽持久化、缺失页恢复、按钮 / 命令面板及图谱页继承。完整门禁 1,224 项通过、4 项忽略，严格 Clippy、core 文档检查和 `git diff --check` 通过。完整回归曾发现独立引用影响单栏刷新 / 图谱连续性，现限定独立视图于分栏并保留共享单栏；相关原回归与完整门禁均通过。

```sh
cargo test -p aero-app -- editor_split_
cargo test -p aero-app -- backlinks_refresh_navigate
cargo test -p aero-app -- local_graph_tab_opens
bash scripts/check-m1.sh
```

真实窗口使用隔离样本，核对左右不同笔记、两栏输入、只撤销右栏、拖宽、重启恢复宽度 / 活动页、按钮切栏、合并与重新分栏，以及双主题。系统剪贴板与个人 Workspace 未操作；完整 IME 与复杂多窗口未验收。临时证据：

- [深色双栏](file:///tmp/aero-ui/shots/view/split-dark~103.png)
- [两栏独立输入](file:///tmp/aero-ui/shots/view/split-edit-dark~107.png)
- [只撤销右栏](file:///tmp/aero-ui/shots/view/split-undo-right-dark~108.png)
- [浅色拖宽](file:///tmp/aero-ui/shots/view/split-resized-light~109.png)
- [重启恢复宽度](file:///tmp/aero-ui/shots/view/split-restored-light~111.png)
- [合并视图](file:///tmp/aero-ui/shots/view/split-merged-light~114.png)
- [重新分栏](file:///tmp/aero-ui/shots/view/split-final-light~117.png)

## 同篇与上下分栏（2026-12-23）

标题条与命令面板增加「同篇」和「上下」。没有另一篇笔记时，普通分栏也使用当前笔记；方向可切换，方向、比例及活动栏随 Workspace 会话恢复。

同篇只有一个可写 Editor / Document 和撤销历史，不把同一实体渲染两次，也不创建第二个可写缓冲。非活动栏为实时只读 Markdown 镜像，点击目标块后接管编辑；每栏保留自己的滚动句柄和光标，光标按块身份、控件部件与局部文本修改重映射，避免前面的编辑导致错位。镜像暂不等同全部富内容的编辑态渲染，例如 callout 保留通用引用预览。这里只支持两栏的左右 / 上下布局，不是任意数量的布局树。2026-12-24 已接入把标签拖放到目标编辑栏：按稳定标签 id 分配、不创建第二缓冲、不关闭其他文档，非法 / 过期拖动无副作用；真实鼠标拖放回归已先失败后通过。任意多栏布局仍未实现。

新增 4 项回归，覆盖单缓冲共享修改 / 撤销、上下几何及恢复、镜像点击输入、编辑前文后的光标恢复；原 8 项不同笔记分栏回归保留。镜像点击用真实帧回调交接输入客户端，不把无头 `draw` 当成 `on_next_frame` 已执行。本机双主题、同篇输入同步 / 共享撤销、上下布局与重启恢复已核对；完整 IME、复杂控件、多窗口和长文性能仍开放。

- [同篇输入同步](file:///tmp/aero-ui/shots/view/same-note-edit-latest~154.png)
- [共享撤销与浅色](file:///tmp/aero-ui/shots/view/same-note-undo-light~155.png)
- [上下布局恢复](file:///tmp/aero-ui/shots/view/same-new~152.png)

## 递归多栏代码核对（2026-12-24）

当前源码已超出上节 12 月 23 日的两栏范围：`EditorLayout` 用递归布局树保存方向、比例、栏身份与标签分配；命令面板支持按横向 / 纵向继续拆分活动栏和关闭活动栏，最多 32 栏。关闭栏只移除视图，不关闭笔记；标签可以拖到目标栏。会话恢复重映射标签并移除已删除笔记的叶节点，同篇仍复用唯一 Editor / Document 与撤销历史。

代码证据见 [布局树与拆分](../../crates/aero-app/src/workspace/tabs.rs#L34)、[活动栏拆分与关闭](../../crates/aero-app/src/workspace/tabs.rs#L415)和 [递归渲染](../../crates/aero-app/src/workspace.rs#L2293)。现有回归用例覆盖三栏递归拆分、仅关闭视图、嵌套方向恢复与缺失标签重映射，见 [布局回归](../../crates/aero-app/src/workspace/layout_tests.rs#L177)；本次文档核对未运行这些用例，不能据此新增「通过」结论。递归多栏的真实窗口、窄窗口、全部富内容、焦点 / IME 和长文性能矩阵仍待验收；上节双栏的历史证据不外推到这些场景。
