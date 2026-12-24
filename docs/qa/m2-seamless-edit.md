# M2 浏览与编辑一致验收

> 2026-09-26 现状补充：长文已经接入按视口管理的块行、长列表拆行、可见控件维护与普通段落局部解析。文末「每次按键重排全部块、约 0.25 s」是 2026-09-23 的旧观察，不再作为当前性能结论；近期回归和仍未测量的指标见 [性能续作验收](performance-followup-2026-09-26.md)。

更新日期：2026-09-23。对应 [方案 9.1](../project_plan.md) 与 [UI 设计 5.2](../ui_design.md)。

已交付：文字类块浏览与编辑是同一个文本控件，点进去不跳、不露语法；表格按格编辑、可拖列宽；任务方框可点。
还没做：表格增删行列；正文含列表 / 代码的引用与 callout、含 `<br>` 的段落与表格仍是「预览 + 源码编辑」。

## 范围

- **同一个控件**：段落、标题、列表项与任务、只含段落的引用、callout 的标题与正文、表格单元格、围栏代码块里的代码。没聚焦时就是没有光标的同一个控件，点进去字的位置、字重、折行、块高都不变。
- **不露语法**：成对标记、`[[ ]]`、`](地址)`、`{.red}`、`\` 转义、行首 `# ` / `> `、代码围栏始终藏着，光标贴着也不露。⌘K 改链接时光标落进 `(地址)`，那段地址才显示。
- **光标与删除**：`←` `→` 跳过藏起来的字节；`⌫` / `⌦` 删看得见的字，删空一对标记时连标记一起删；光标不停在藏起来的 `# ` / `> ` 前面（⌘← 落在标题文字开头）。
- **折行**：按整行字形排版测宽（逐字测宽时孤立的 `，` 只算半个字宽，行尾的字会被挤出去裁掉）；中日文避头尾，`。` `，` `」` 不落到行首。
- **拖选**：在任何一段按下鼠标就放光标，直接拖动即可选字，不必先点进去。
- **↑↓**：按视觉行走，长段落里 ↓ 先在折行间移动；跨块时保持横向位置；表格里到上 / 下一行同一列；callout 标题与正文互通。
- **表格**：列宽来自分隔行 `-` 的个数（各列一样多时按内容估算），编辑中冻结，点击和打字都不改列宽；长文字格内折行；拖列边界调宽，比例写回分隔行。单元格里输入 `|` 写成 `\|`，换行写成空格；⏎ 下一行，Tab 下一格。列太多放不下时表格横向滚动。
- **任务**：方框点一下在 `[ ]` 与 `[x]` 间切换，不进编辑态；勾上的任务淡色加删除线。
- **callout**：浏览与编辑同一个外框；折叠按钮在两种状态下都在，Tab 可以够到；标题为空时显示默认标题；标题里 ⏎ 到正文，正文最后一个空行再 ⏎ 离开。定位到折叠着的 callout 会展开。Lightbulb 等图标补进资源包（此前画成空白）。
- **反链面板**：来源片段里的 `==高亮==` 与 `{.red}` 按预览渲染，不再露出标记。

## 自动化

新增 8 项回归（`editor::layout_tests` 7 项、`presenter::tests` 1 项），并改写与旧双渲染器绑定的用例。全量 **553 项通过**（app 317、链接绘制集成 17、core 162、往返 5、index 51、反链计数集成 1）。

- `clicking_into_any_text_moves_nothing`：示例笔记里的每一段文字（标题、段落、列表、任务、单元格、引用、callout 标题与正文）逐个点进去，所有块的外框都与浏览时相等。
- `dragging_in_another_block_selects_text_right_away`：编辑第一段时在第二段按下并拖动，直接选中第二段的文字。
- `task_boxes_toggle_in_place`：点方框写入 `[x]`，不进编辑态，块不挪动。
- `typing_in_a_cell_stays_in_the_cell`：单元格里输入 `a|b` 得到 `a\|b`，控件仍属于那张表。
- `focused_text_never_shows_markdown`：光标放在 `[[`、`|`、`]]`、`](url)`、`{.red}`、`**` 上，这些字节都不占宽度。
- `every_visible_glyph_is_drawn_inside_the_text_area`：一段混排粗体、代码、链接、颜色的中文，在 560–860 宽度下每个字都画在控件里面。
- `arrow_keys_follow_visual_rows_and_table_columns`：↓ 在折行段落里先换行；表格里 ↓ 到下一行同一列。
- `fence_body_is_the_code_between_the_fences`：代码块只编辑围栏之间的代码。

```sh
cargo test -p aero-app --bin aero layout_tests
cargo test -p aero-app -p aero-core -p aero-index
```

## 真实窗口核对

用 `.agents/skills/aero-ui-test`（样例库就是这次验收用的笔记）重跑：

```sh
S=.agents/skills/aero-ui-test/scripts/aero-ui
$S start && $S shot full && $S grid full   # 从网格图读出各块坐标
$S probe para 450 272                      # 每块一次：点击前后、退出后都应为「相同」
$S stop
```

在真实窗口里逐块点击，截图前后逐像素比对：标题、两段正文、列表、任务、每个单元格（含内边距处）、引用、callout 标题与正文、代码块，前后除光标外完全一致（修改前：点标题下方所有块下移 1 个物理像素，点第一段下移 2 pt 且行尾「还」字被裁掉，点单元格整张表换成等宽列，点 callout 正文时标题并进正文）。另核对了列宽拖动写回分隔行、方框勾选、跨块拖选与反链面板渲染。

## 性能修复（2026-09-23）

打开 `~/code/wLog`（`wLog.md` 146 KB、约 1000 块）后界面卡死约 3 分钟，系统留下了 hang 报告。两个原因叠在一起：

- **每块一个文本控件，每个都在闪光标**：gpui-base 的 `BlinkCursor::pause()` 不看焦点，300 ms 后就开始每 500 ms 通知一次重绘；编辑器给控件设值时会 pause。一块一个控件之后，1000 个计时器错开相位地触发，整窗每秒重绘 6–8 次、每次重排所有块，空闲时 CPU 90–100%。修法：光标只在 `start`（聚焦）之后闪、排计时器；没聚焦时 pause 只置标记。修后同一篇空闲 CPU 1.5%。
- **文件监听每批都同步重扫整个库**：包括我们自己的自动保存。重扫在界面线程上遍历三遍目录，本机的安全软件（EndpointSecurity 客户端 CloudShell）逐个审计文件访问，一遍要一秒以上。修法：只改已有笔记的内容不重扫；增删、目录、附件变化才重扫，而且放到后台线程，扫描中再来的请求合并成一次补扫。

回归：`blink_cursor::tests::unfocused_cursor_never_schedules_blinks`（fork）、`workspace::layout_tests::saving_a_note_leaves_the_tree_alone_and_new_files_rescan_in_the_background`。

## 表格行列编辑（2026-12-22）

本节为当前进展；上方 2026-09-23 的测试数字与「还没做」保留为历史记录。

- 单元格右键直接打开行列子菜单，也可点进单元格后用 `⌘/` →「表格行列」。上 / 下插行、左 / 右插列、删除当前行 / 列都直接写回 Markdown，每次操作独立撤销。
- 表头固定在第一行，不允许上方插行或删除；至少保留一列，禁用项显示原因。仅选中整张表时提供末尾添加行 / 列，删除需先选择单元格。
- 行操作保留其他行源码；列操作保留单元格内容、转义竖线、行内标记、分隔行冒号与原有横线个数，规范化两侧空格并补齐隐式空格。块属性、未知属性和 `^id` 不进入替换区间；引用与列表续行前缀写回，外层容器不拆开。
- 新格为空，焦点落到新格；删除后落到剩余相邻格。菜单版本过期不执行，输入法预编辑期间不做结构改写。合并单元格、callout 内只读表格、专用行列快捷键与超大表格性能不在本次验收内。
- 解析回归发现 comrak 的嵌套表格终点漏算外层前缀，列表项还会截短末尾竖线；现按原行终点修正表格及以表格结束的列表项，保持父区间约束。仅第二行是分隔行，全是横线的正文行仍为数据。

新增 2 项 core、10 项 app 回归，覆盖源码、单元格菜单真实事件、六种操作、末行 / 末列、表头 / 唯一列、属性身份、独立撤销、过期菜单、引用与列表。定向 `table_` 26 项通过；完整门禁 1,201 项通过、4 项忽略，严格 Clippy 与 core 文档检查通过。第一次完整门禁命中已有诊断 `detail_expiry_and_anonymous_identity_are_session_local` 的间歇失败（详细阶段缺失），隔离及完整复跑通过；没有跳过该用例，也没有把复跑当成根因修复。

```sh
cargo test -p aero-core -- table_range
cargo test -p aero-app -- table_
bash scripts/check-m1.sh
```

真实窗口使用隔离样本，核对双主题、`⌘/` → 子菜单、插行 / 插列 / 删除、输入、独立撤销、表头与唯一列置灰，以及引用 / 列表内插行后的源码和属性保留。右键分发由无头真实事件覆盖，原生右键与长表横向滚动菜单矩阵未单独实测。临时截图：

- [深色行列菜单](file:///tmp/aero-ui/shots/view/table-actions-dark~72.png)
- [深色插行与输入](file:///tmp/aero-ui/shots/view/table-row-added-dark~74.png)
- [浅色插列与输入](file:///tmp/aero-ui/shots/view/table-column-added-light~76.png)
- [删除行](file:///tmp/aero-ui/shots/view/table-row-deleted-light~79.png)
- [表头保护](file:///tmp/aero-ui/shots/view/table-header-protected-light~80.png)
- [唯一列保护](file:///tmp/aero-ui/shots/view/table-only-column-light~81.png)
- [引用内插行](file:///tmp/aero-ui/shots/view/table-quote-added-light~83.png)
- [列表内插行](file:///tmp/aero-ui/shots/view/table-list-added-light~84.png)

## 字符级跨块选区（2026-12-22）

- 段落、标题与列表正文之间可以双向字符拖选，`⇧↑↓` 按可见行位置跨块扩展；起止点保留原始 Markdown 字节坐标，只高亮选中的字符。gutter 选择仍为整块；跨表格单元格、callout 标题 / 正文、围栏代码及只读富内容不走这条路径。
- `⌘C` 导出选中的平衡 Markdown 片段，`⌘X` 为普通字符剪切，不借用整块身份移动令牌。删除、输入、纯文本粘贴、Enter 替换各为一步撤销；箭头收束到前 / 后端，Esc 在活动端恢复文字光标。
- 两端用行内格式切片保留未选中文字、空格、转义、行内代码标记与格式；完全选空的正文按整块删除处理，不能把其 `^id` 挂到上一块。同父同样式才沿用原合并逻辑；不同样式、引用 / 列表外壳与未选中身份保留。结构化块剪贴板提示先取消字符选区，不静默丢掉剪切事务或复制身份校验。
- IME 预编辑只改首端原生控件，文档保留原选区；提交才替换整个选区。原生输入客户端报告 UTF-16 选区、文本与候选窗锚点；焦点转移、文档重载和本地文档变更会清理旧字节坐标。
- 新增 15 项 app 回归，覆盖双向拖选、复制 / 字符剪切、输入 / 粘贴、键盘扩展 / 收束、Enter、IME、重载、空格 / 代码标记、容器和完全选空的身份。原两项「拖选 / Shift 升级为整块」测试按新的字符端点契约重写，原容器保护断言保留。完整门禁 1,216 项通过、4 项忽略；严格 Clippy 与 core 文档检查通过。

原生窗口核对浅色 / 深色高亮、双向替换和删除、Unicode / 不同样式保留、单步撤销、键盘扩展、Enter 与箭头收束。未操作系统剪贴板，复制 / 剪切由无头真实事件覆盖；完整系统 IME、长文跨屏 / 滚动自动扩展、跨控件选区、选区格式工具条与复杂多段 HTML 替换未做专项验收。

完整回归再次暴露诊断详细阶段共享调用点的间歇丢记录；已让 DEBUG / TRACE 调用点返回 `Interest::sometimes`，按当前订阅重新判断，信息级与正文过滤保持不变。隔离诊断和完整复跑通过，仍需后续并发压力观察，不把一次通过扩展为所有运行时的根因关闭。

```sh
cargo test -p aero-app -- cross_character_
cargo test -p aero-app -- cross_text_
cargo test -p aero-core -- inline_format::tests
bash scripts/check-m1.sh
```

临时原生证据：

- [深色字符高亮](file:///tmp/aero-ui/shots/view/char-selection-dark~87.png)
- [替换后的两端正文](file:///tmp/aero-ui/shots/view/char-replace-dark~88.png)
- [浅色撤销](file:///tmp/aero-ui/shots/view/char-undo-light~89.png)
- [不同样式的部分选区](file:///tmp/aero-ui/shots/view/char-partial-styles-light~95.png)
- [保留两端样式](file:///tmp/aero-ui/shots/view/char-partial-replace-light~96.png)
- [键盘字符扩展](file:///tmp/aero-ui/shots/view/char-keyboard-selection-light~92.png)
- [Enter 替换](file:///tmp/aero-ui/shots/view/char-enter-light~97.png)
- [箭头收束](file:///tmp/aero-ui/shots/view/char-left-light~98.png)
- [反向选区删除](file:///tmp/aero-ui/shots/view/char-reverse-delete-light~100.png)

## 普通代码正文跨块选区（2026-12-23）

在上节文字单位的选区基础上，普通围栏代码的正文现可与段落 / 标题 / 列表正文双向字符拖选，`⇧↑↓` 按实际控件位置扩展。端点使用代码正文的 presenter 区间，不把围栏或语言行误当成输入偏移；Mermaid 图表、表格和 callout 等仍保留原块选区路径。

- 复制代码片段按字面输出，保留 `**` 等代码字符，移除隐藏的引用 / 列表前缀，不补行内格式标记。字符剪切不建立整块身份事务。
- 替换只改两端选中的正文，保留未选中的围栏、语言、属性和块身份；代码与段落不合并，选空代码正文保留空围栏。中间完全选中的代码块按整块删除，撤销恢复原文。
- 首端为代码时 Enter 插入代码换行，不拆成段落；引用 / 列表中的新行重新附着前缀。IME 预编辑使用实际代码正文区间，提交才改文档，Unicode 端点与单步撤销有回归。
- 新增 8 项 app 回归（4 项源码计划、4 项真实事件），先复现整块复制、偏移错误、未替换选区和容器前缀丢失，再实现。代码与比例字体正文之间键盘扩展保留视觉位置，不强制保持相同字符列。

本机停放窗口核对浅色段落到代码替换、深色反向拖选、引用前缀、列表代码 Enter 与撤销，并读取隔离笔记确认保存内容。未操作系统剪贴板；复制 / 字符剪切由无头真实事件覆盖。居中窗口被遮挡时截图停止刷新，改用停放窗口后重新取证；停放窗口不画活动选区，不能把这些截图计为原生活动高亮或完整系统 IME 验收。长文跨屏、表格 / callout 跨控件和复杂格式替换仍开放。

临时原生证据：

- [浅色段落到代码替换](file:///tmp/aero-ui/shots/view/code-char-replace-light~136.png)
- [深色反向替换](file:///tmp/aero-ui/shots/view/code-char-reverse-dark~137.png)
- [引用前缀保留](file:///tmp/aero-ui/shots/view/code-char-quote-dark~138.png)
- [列表代码 Enter](file:///tmp/aero-ui/shots/view/code-char-list-enter-dark~139.png)
- [撤销恢复](file:///tmp/aero-ui/shots/view/code-char-undo-dark~140.png)

```sh
cargo test --locked -p aero-app -- cross_character_code
cargo test --locked -p aero-app -- cross_text_
bash scripts/check-m1.sh
```

## 表格与简单 callout 跨控件选区（2026-12-23）

表格单元格和简单 callout 标题 / 正文已加入字符选区；指针使用实际 presenter 区间，同一控件内保留原生选区，跨控件后同步高亮，`⇧↑↓` 按控件的视觉位置扩展。复制同表格的格子以 Tab / 换行分隔，同 callout 部件以换行分隔；不复制隐藏的容器前缀。

替换、删除、字符剪切和纯文本输入只改可编辑正文，保留表格分隔行、格子边界和 callout 标记；输入的竖线转义，换行在单元格内规范化为空格。选空的格子 / callout 部件保留外壳，未选中属性与块身份不改；操作独立撤销。IME 预编辑仍保留原 Document，提交才替换。新增 5 项真实事件回归，覆盖双向格子拖选、callout 标题 / 正文、跨表格到段落、竖线、键盘跨行与 Unicode 预编辑；同时复跑原字符选区并修正 EOF 的 Shift 箭头退化。

本机停放窗口核对浅色跨单元格替换、深色 callout 两端保留和撤销，未操作系统剪贴板。停放窗口不显示活动选区，因此完整原生高亮 / IME、复杂 callout、只读富内容、跨屏自动滚动和跨控件格式工具条仍未完成专项验收。

- [浅色跨单元格替换](file:///tmp/aero-ui/shots/view/cross-control-native-light~145.png)
- [深色 callout 替换](file:///tmp/aero-ui/shots/view/callout-control-native-dark~146.png)

```sh
cargo test --locked -p aero-app -- cross_control_
cargo test --locked -p aero-app -- cross_character
cargo test --locked -p aero-app -- shift_arrows_preserve_character_endpoints_at_block_edges
```

## 长文选区与复杂 callout 续作（2026-12-24）

- 字符拖选增加 32 pt 边缘带，按 16 ms 周期持续滚动，单步最多 24 pt；不改文档正文，松手（含编辑区外）、重载与新拖选停止任务。视口仍按需挂载，新 presenter 恢复文档级选区，不为高亮挂载整篇。复制与替换读取完整 Document 的部件，未挂载的中间块不遗漏。
- 跨控件工具条提供粗体 / 斜体 / 删除线 / 行内代码，保留键盘入口；各正文独立格式化，一次撤销，不包裹块间标记，围栏代码正文不套行内格式。跨控件链接、颜色及块转换仍未覆盖。
- 复杂 callout 按真实子块区间挂载列表文字、围栏代码、表格单元格和嵌套标题，替换保留列表 / 围栏 / 表格外壳及原块身份；代码按字面复制。嵌套折叠独立，搜索展开在高亮褪去后保留。点击嵌套标题改为仅编辑该标题，不再编辑父 callout 的整段源码；旧回归保留折叠、撤销、磁盘和单位数量断言，按新控件契约核对焦点。
- 新增 5 项回归覆盖滚入视口的高亮、未挂载中间块复制、持续滚动及释放、复杂容器替换、跨控件格式和已有格式保护；原 callout 21 项定向回归通过。首轮发现嵌套折叠 / 搜索展开的退化，已修正并复跑。

本机停放窗口核对跨屏持续滚动与释放后停止，前后隔离笔记 SHA-256 相同；复杂 callout 的代码到表格替换及撤销、跨段落格式与工具条核对双主题。停放窗口不画活动高亮，不计为原生高亮 / 系统 IME 矩阵。只读富内容、超大单块、任意复杂结构组合、跨控件链接 / 颜色 / 转换仍需专项收尾。

- [复杂 callout 替换](file:///tmp/aero-ui/shots/view/complex-callout-replace-light~158.png)
- [跨段落工具条与加粗](file:///tmp/aero-ui/shots/view/cross-format-two-blocks-dark~162.png)
- [跨屏持续滚动](file:///tmp/aero-ui/shots/view/long-drag-scrolled~165.png)
- [释放后停止](file:///tmp/aero-ui/shots/view/long-drag-released~166.png)

```sh
cargo test --locked -p aero-app -- long_character_
cargo test --locked -p aero-app -- complex_callout_selection
cargo test --locked -p aero-app -- cross_character_toolbar
cargo test --locked -p aero-app -- callout
```

## 已知限制

- 行内代码与正文同字号（等宽字体），不再像旧预览那样缩小到 0.875。
- 文本控件右侧给光标留 10 px，正文比旧预览窄 10 px 折行。
- 大笔记里每次按键都重排全部块：`wLog.md`（约 1000 块）在 debug 构建下每个字约 0.25 s。只渲染可见的块（虚拟化）或缓存块视图之后才能降下来。
- 表格增删行列、合并单元格还没做；正文含列表、代码、嵌套引用的 callout 与引用，含 `<br>` 的段落与表格，仍是预览 + 源码编辑。
