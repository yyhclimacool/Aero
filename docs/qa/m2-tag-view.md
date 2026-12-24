# M2 标签视图验收

更新日期：2026-12-22。对应 [UI 设计 4.3](../ui_design.md) 与搜索语法 [4.2](../ui_design.md)。标签补全见 [标签补全验收](m2-tags.md)。

已交付：左侧栏「标签」页的分级树、每项计数、点击后到搜索视图执行 `tag:#…`；正文里的 `#tag` 点击跳搜索（2026-12-22，见文末）；右键重命名标签（2026-12-22，见文末）。
还没做：标签树里的键盘走位与真实窗口核对。

## 范围

- 左侧栏分段控件现在是「文件 / 搜索 / 标签」。命令面板「显示标签」、视图菜单「标签」切到这一页。
- 树按 `/` 分级：`rust/cli` 显示为 `rust` 下的 `cli`。只出现在子标签里的祖先也会占一个节点，方便展开。默认全部展开，点左侧三角折叠。
- 每项右边是篇数。计数按「点这项会搜到多少篇」算：父标签含子标签，与搜索里的 `tag:#rust` 同一条规则。
- 点标签名（或整行）切到搜索视图，立刻执行 `tag:#rust/cli`（不等 150 ms 防抖），焦点落到搜索框。父标签 `rust` 会命中带 `rust/cli` 的笔记。
- 目录来自索引的 `note_tags`；索引还在同步或不可用时扫磁盘。保存 / 外部改动后索引更新，树跟着刷新。
- 同级按篇数降序、同频按名字。空库显示「还没有标签」。

## 自动化

新增 4 项回归（树 3、工作区 1），全量 **500 项通过**（app 271、链接绘制集成 17、core 156、往返 5、index 50、反链计数集成 1）。

- `nested_paths_become_a_tree_with_inclusive_counts`：父子嵌套、父计数含子、顶层同名标签不混进子树、中文路径。
- `missing_ancestors_are_synthesized_and_empty_input_is_empty`：只有 `a/b/c` 时补出 `a`、`a/b`。
- `siblings_sort_by_count_then_name`：同级先按篇数再按名字。
- `tag_sidebar_nests_and_clicks_through_to_search`：三篇笔记（`#rust`、`#rust/cli`、`#中文`）进树；点 `rust/cli` 搜到 b.md；点 `rust` 搜到 a.md 与 b.md。

```sh
cargo fmt -p aero-core -p aero-index -p aero-app -- --check
cargo test --locked --offline -p aero-app -- tag_tree tag_sidebar
cargo test --locked -p aero-core -p aero-index -p aero-app
```

## 尚未实现 / 已知限制

- 属性条 chips 点击跳搜索已实现（2026-12-22，见文末）；属性条里改 `tags` 的值仍要回源码，标签 chips 只读可点。
- 一篇笔记同时写了 `#rust` 和 `#rust/cli` 时，父节点篇数会把这篇算两次（目录不自动生成祖先，这种情况少）。
- 未保存的新标签要等落盘进索引后才出现在树上。
- 原生窗口视觉、大库滚动与键盘在树里走位尚未人工验收。

## 正文标签点击搜索（2026-12-22，无头回归）

行为：

- 浏览态（那一段没在编辑）里点正文 `#tag`：按下记下标签，松开时指针还在同一枚标签上才发出 `EditorEvent::TagClicked { tag }`，工作区切到搜索视图并立刻执行 `tag:#标签`。点标签不进编辑、不放光标。
- 正在编辑那一段时点标签只是放光标，不发事件；同一处先命中公式、再命中链接、最后才是标签。
- 认标签的规则与索引完全一致（`aero_core::index::tag_spans`，与 `note_tags` 共用同一个遍历器）：标题、代码、图片 alt、链接地址、`[[…]]` 锚点、`{…}` 属性、URL 里的 `#`、转义的 `\#`、数字开头都不算；标签名归一成小写。
- 正文标签在预览里按链接色显示（不加下划线）；代码块里的内容不认标签。

已知限制：只有无头回归，真实窗口未核对。

自动化（新增 3 项回归）：

- `tag_spans_report_inline_tag_ranges_with_normalized_names`（`crates/aero-core/src/index.rs`）：给出源码区间与归一后的名字，只认正文里的 `#rust/cli`、`#RUST`，其余上下文全部排除。
- `clicking_an_inline_tag_emits_tag_clicked_only_while_browsing`（`crates/aero-app/src/editor/tests.rs`）：真实点击发出一次 `TagClicked`、不进编辑；聚焦后再点不发事件。
- `body_tag_click_in_the_editor_searches_that_tag`（`crates/aero-app/src/workspace.rs`）：编辑器发出事件后侧栏切到搜索、查询为 `tag:#rust`、命中两篇。

```sh
cargo test -p aero-core -- tag_spans
cargo test -p aero-app -- clicking_an_inline_tag body_tag_click_in_the_editor
```

## 属性条标签 chips（2026-12-22，无头回归）

行为：

- 属性条把 front matter 的 `tags` / `tag` 展开成 `#标签` chips，规则与索引收录属性标签一致（`aero_core::index::tags_from_text`：按 `,` 与空白切分、去掉前导 `#`、规范化后去重、数字开头的丢掉）。
- 点 chip 发出 `EditorEvent::TagClicked { tag }`，走与正文标签同一条路：工作区切到搜索视图并执行 `tag:#标签`。点 chip 不改文档、不进编辑。
- 其余属性显示成 `键：值` chip；单行标量可点开就地改值，列表与映射只读。

已知限制：只有无头回归，真实窗口未核对；属性条里的标签值本身不能在界面里增删（`tags` 是列表形状，只读）。

自动化（新增 4 项回归）：

- `tags_from_text_matches_the_front_matter_tag_rules`（`crates/aero-core/src/index.rs`）：属性值里的标签与索引同一套规则。
- `property_bar_edits_a_value_in_place_and_tag_chips_emit_tag_clicked`（`crates/aero-app/src/editor/tests.rs`）：标签 chip 发出一次 `TagClicked`、文档不变；点标量 chip 改值只动那一处，提交后收起输入框，`⌘Z` 一次还原。
- `property_bar_adds_and_removes_properties_and_keeps_complex_shapes_read_only`：新增 / 删除属性；列表与映射点不出输入框。
- `property_bar_is_hidden_without_front_matter`：没有 front matter 时不显示属性条。

```sh
cargo test -p aero-core -- tags_from_text
cargo test -p aero-app -- property_bar
```

## 标签重命名（2026-12-22，无头回归）

行为：

- 标签树里右键一行 →「重命名标签」：那一行换成输入框，预填整条标签路径并全选，焦点在输入框里。`⏎` 提交，`Esc` 或失焦收起且什么都不写。
- 新名字按索引的规则校验（`aero_core::tag_rename::normalize`）：去掉首尾空白与前导 `#`，只允许字母、数字与 `- _ /`，不能以数字开头，统一写成小写。不合法时弹出「重命名标签」错误提示、不写任何文件；规范化后与旧名相同则什么都不做。
- 改写范围是**精确匹配**那个标签：`rust` 不会动 `rust/cli`。行内 `#tag` 走与索引同一个遍历器（`tag_spans`，标题、代码、链接地址、属性、URL 里的 `#`、转义与数字开头都不算）；front matter 只改顶层的 `tags` / `tag`，按 YAML 读：注释（行首或空白后的 `#`）、其他键、引号与原样排版都留在原处，`"rust cli"` 这种值按索引的规则拆成两个标签。编辑只替换命中标签的那几个字节，BOM 与 CRLF 原样保留。
- 读不懂的形状不猜：映射、重复键、跨行的流式列表、带转义的引号都整条属性不动，并在提交后用 warning 提示哪些笔记的 `tags` 需要回源码整理；同一篇里读得懂的部分（行内标签）照改。
- 改写走文件操作队列：先让各标签页落盘，再用一个带日志的多文件事务提交；命中的笔记在打开的编辑器里重新载入，并记进工作区历史（`workspace/history.rs`），按那次操作的 token 撤销可以一次还原全部笔记。
- 没有任何笔记能改写时报错（`没有笔记使用 #…`，或只有读不懂的属性时列出那些笔记）。

已知限制：

- 只有无头回归，真实窗口未核对；回归里用 `window.dispatch_action(RenameTag)` 触发重命名，右键菜单项本身的点击没有被自动化覆盖。
- 改名后标签树随索引刷新，这一点没有在回归里断言树内容；在编辑器里按 `⌘Z` 能否直接回到这次改名没有核对（回归里走的是按 token 撤销）。
- 只改顶层 `tags` / `tag`；嵌套结构里的标签要回源码改。

自动化（新增 9 项回归：core 7、app 2）：

- `crates/aero-core/src/tag_rename.rs`：`renames_front_matter_and_inline_tags_without_touching_anything_else`、`keeps_quotes_and_splits_values_the_way_the_index_does`、`front_matter_comments_and_other_keys_are_not_tags`、`inline_rules_follow_the_index`、`renames_case_insensitively_and_writes_the_normalized_name`、`refuses_invalid_names_and_reports_shapes_it_cannot_rewrite`、`edits_round_trip_through_bom_and_crlf`。
- `tag_rename_rewrites_front_matter_and_inline_tags_and_undoes`（`crates/aero-app/src/workspace.rs`）：a.md 的 `tags` 列表与行内 `#rust` 一起改成 `systems`；`#rust/cli` 不动；c.md 读不懂的 `tags` 原样留着、行内标签照改；随后按 token 撤销，两篇都回到原样。
- `tag_row_rename_rewrites_the_workspace`（`crates/aero-app/src/workspace.rs`）：从标签树发起重命名，输入框画出来，输入 `systems` 并 `⏎` 后 a.md 落盘。

```sh
cargo test -p aero-core -- tag_rename
cargo test -p aero-app -- tag_rename tag_row_rename
```

## 列表与映射属性编辑及首次新建（2026-12-24）

本节为当前进展；上方 12 月 22 日的只读限制与测试名保留为历史。

- 属性 chip 可编辑文本、块式 / 流式列表与映射，嵌套集合递归展开，逐项增删；`tags` / `tag` 的编辑入口与标签点击搜索并存。
- 无 front matter 时显示不占正文高度的「+ 属性」浮置按钮，查找条打开期间暂时隐藏以避免拦截查询输入；新属性可选文本 / 列表 / 映射，提交第一项才创建 YAML。输入、类型切换与条目增删都只改草稿，`⏎` /「保存」提交，`Esc` /「取消」不写文档，一次提交一步撤销。
- 通过 core 的递归值和源码区间局部写回，保留未改值的引号 / 数字拼写、无关注释、BOM / CRLF、其它属性与正文身份。文本输入中的 null / 布尔 / 数字字面量需要引用，避免隐式改变文本类型。集合结构增删可能规范化目标集合，不能安全保留内部注释时明确拒绝；重复键、锚点 / 别名、多行块与 `aero` 身份字段不自动改写。目标属性在另一视图或外部变化时拒绝过期草稿。
- 回归覆盖核心解析 / 写回、嵌套与空集合、原文保护、首次创建 / 取消、增删条目、重复键、标签点击与过期草稿。初次完整回归发现无属性时的条带改变正文高度和视口锚点，改为浮置入口后原 24 项编辑器布局回归与 9 项属性交互回归通过，未放宽断言。随后补齐查找框不被浮置入口拦截的失败回归并修正，属性专项 10 项通过。最终四个正式 crate 默认并行完整回归 1,311 项通过、4 项忽略、无失败，全 targets / features 严格 Clippy、core / embedding 文档检查、构建与差异格式检查通过；不代替完整原生 IME、长文性能或其他平台验收。
- 本机隔离窗口核对浅色嵌套映射、深色列表新增 / 嵌套字段删除、首次创建映射 / 取消、落盘与单步撤销；引用 / 无关注释与正文 `^id` 原样。没有操作个人 Workspace。完整系统 IME、长文、多窗口、复杂内部注释的全部结构调整仍待验收。

临时窗口证据：[浅色嵌套映射](file:///tmp/aero-ui-properties/shots/view/mapping-editor-light~3.png)、[深色列表](file:///tmp/aero-ui-properties/shots/view/list-editor-dark~7.png)、[首次映射保存](file:///tmp/aero-ui-properties/shots/view/first-mapping-saved-dark~18.png)、[不占正文高度的新建入口](file:///tmp/aero-ui-properties/shots/view/first-floating-light~19.png)、[查找输入不被遮挡](file:///tmp/aero-ui-properties/shots/view/find-without-property-overlay-light~25.png)、[关闭查找后恢复入口](file:///tmp/aero-ui-properties/shots/view/property-entry-restored-light~26.png)。

```sh
cargo test --locked --offline -p aero-core -- front_matter::tests
cargo test --locked --offline -p aero-core -- tag_rename::tests
cargo test --locked --offline -p aero-app -- property_bar_
cargo test --locked --offline -p aero-app -- editor::layout_tests
```
