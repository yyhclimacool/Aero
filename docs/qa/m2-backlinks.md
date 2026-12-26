# M2 反链面板验收

> 2026-12-22 现状补充：反链位于文档底部，标题计数入口 /「视图 → 反链」滚动到引用区；完整分页与未链接提及已接入，见文末对应章节。未链接提及已核对本机浅色、深色真实窗口，其他历史验收范围不因此自动关闭。以下保留早期布局及验收记录。

更新日期：2026-09-21（计数 / 块筛选补充）。旧范围与测试记录的原日期为 2026-09-17，以下保留，不代表当日复跑结果。

## 原有范围（2026-09-17）

- 右侧「反链 / 大纲」切换；反链按来源笔记分组，显示标题、路径、正文摘要与链接文字高亮。
- 每次出现算一条引用，最多展示 200 条；不计同篇引用、未解析 / 歧义链接、代码与嵌入。
- 点击打开来源，并滚动、高亮引用所在编辑块；沿用保存失败阻止切换的保护。
- 初次索引完成、保存、重命名、删除、外部变化之后刷新；切换 / 关闭笔记丢弃过期查询。
- 查询时跳过已删除或指纹变化的来源；点击时再次检查来源版本和保存状态，避免使用过期位置。

## 自动化（2026-09-17 历史记录）

本机结果：格式检查通过；三个正式 crate 的测试报告共 **208 项通过**（app 89、core 76、往返 5、index 38），其中新增反链回归 4 项。完整日志位于 `target/m2-backlinks-tests.log`。首轮沙箱内的废纸篓 / FSEvents 集成用例受权限限制失败；在正常 macOS 权限下复跑全部通过。未设置 `AERO_CORPUS_DIR`，不代表真实个人语料已验收。

```sh
cargo test --locked --offline -p aero-index -p aero-app backlinks
cargo fmt -p aero-core -p aero-index -p aero-app -- --check
cargo test --locked --offline -p aero-core -p aero-index -p aero-app
```

新增回归：

- `backlinks_group_sources_preserve_occurrences_and_skip_non_links`：来源排序、多次出现、中文 / 别名、BOM / CRLF 归一化、条数限制及未同步的改动 / 删除。
- `backlinks_follow_source_edits_renames_and_target_resolution`：来源编辑 / 重命名 / 删除、目标晚创建 / 删除 / 重建。
- `backlinks_exclude_ambiguous_targets`：同名文件和标题歧义不算入链，精确路径仍有效。
- `backlinks_refresh_navigate_and_reject_stale_positions`：GPUI 面板实际鼠标事件 → 打开来源 → 高亮标题块、增量刷新、过期位置保护、连续切换与关闭。

## 2026-09-21 补充范围（已实现）

- 笔记标题栏新增反链计数入口，点击打开反链面板。标题入口与面板 total 来自独立 COUNT，不从展示列表长度推算，完整计数不受 200 条展示上限影响。
- 当前块有唯一显式 `^id` 时，可在「全部引用 / 此块的引用」之间切换；无 ID 或重复 ID 不提供该块筛选。fragment filter 在 LIMIT 前执行；total 始终是全篇总数，matched 是对应筛选的完整计数，不是在前 200 条中二次过滤。
- 仍按每次链接出现计数，而非按来源笔记去重；self、代码、嵌入、未解析和歧义链接不计。aliases 与 title 同级参与解析，别名冲突不计入已解析反链。
- 列表仍最多展示 200 条，按来源分组、纯文本摘要及链接文字高亮；未链接提及、富文本反链片段和完整分页列表未实现。
- 写任务 FIFO，查询等待调用前已排队的写入；保存 / 改名 / 删除 / aliases 变化后刷新反链，见 [重命名记录](m2-rename.md)。

### 新增回归

- `backlink_totals_and_block_filters_are_independent_of_the_page_limit`：209 条全篇引用、200 条展示上限、LIMIT 前筛选及更新 / 删除后的计数。
- `backlink_count_and_selected_block_filter_use_full_index`：207 条引用、标题入口、块筛选、重命名后的选区订阅与再次筛选。测试推进虚拟时间让重命名提示消失后点击，避免提示层遮挡按钮。
- `backlinks_connect_with_an_existing_selection` 与 `backlink_selection_notifies_when_the_caret_moves_between_nested_blocks`：连接时已有选区，以及同一引用容器中光标切换目标块。

```sh
cargo test --locked --offline -p aero-index --test backlink_counts
cargo test --locked --offline -p aero-app --bin aero backlink
cargo test --locked --offline -p aero-core -p aero-index -p aero-app
cargo fmt -p aero-core -p aero-index -p aero-app -- --check
git diff --check
```

2026-09-21 全量 395 项通过，包含上述反链计数与交互回归；日志与分项计数见 [补全记录](m2-completion.md)。原生人工验收未完成：macOS 辅助功能与录屏权限均未授予；无头交互不能代替原生视觉结论。未改已安装应用。

## 尚未覆盖

当前片段是去除 Markdown 标记后的文本摘要，不含完整富文本渲染。标题栏反链计数与块 `^id` 引用筛选已通过自动化回归；未链接提及与富文本片段仍未实现，超过 200 条的完整列表见下节分页。

2026-09-17 的 GPUI 回归为无头交互测试；原生窗口视觉人工验收仍待进行。M2 尚未整体完成，也不关闭 M1 原生 IME、GUI 性能、远端 CI 和正式签名公证待验项目，详见 [M1 验收记录](m1.md)。

## 完整分页（2026-12-22，无头回归）

行为：

- 索引层新增 `Indexer::backlinks_page(path, fragment, limit, offset)`；旧 `backlinks` 等于第一页，调用方不用改。排序固定为 `ORDER BY n.path, l.byte_start`，按偏移翻页不会重复或漏掉引用。
- 每一页的 `total` / `matched` 仍是整篇计数（`total` 不受 fragment 影响，`matched` 是筛选后的完整计数），翻页不改变这两个数。
- 面板按页取（默认每页 200 条），列表底部出现「加载更多（还有 N 条）」；点它追加下一页，按 `(path, range, source_hash)` 去重，来源已变化的旧条目不会重复进来。
- 一页不足 `page_size` 或已取满 `matched` 时不再显示入口；筛选后没有命中时 `matched` 为 0，同样不显示。
- 加载中、出错或来源已变化（`exhausted`）时不显示入口；状态行区分「共 N 条反向链接，显示 M 条」与「其余来源已变化」。

已知限制：只做了无头回归，真实窗口未核对；未链接提及仍未实现。

自动化（新增 2 项回归）：

- `backlink_pages_walk_every_hit_once_and_keep_the_same_totals`（`crates/aero-index/tests/backlink_counts.rs`）：205 条引用按 100 条一页翻三次加一次越界页，每页 `(total, matched)` 都是 `(205, 205)`，命中 100 / 100 / 5 / 0，205 个区间不重不漏；旧接口等于第一页；块筛选页保持 `total` 205、`matched` 0。
- `load_more_appends_the_next_page_until_every_backlink_is_listed`（`crates/aero-app/src/backlinks.rs`）：真实 Workspace 里 5 条引用、每页 2 条，点「加载更多」两次后 5 条齐全、区间不重复、入口消失。

```sh
cargo test --locked -p aero-index --test backlink_counts
cargo test -p aero-app -- backlink
```

## 未链接提及（2026-12-22）

- 文末引用区增加「未链接提及」页，打开时后台扫 Workspace 磁盘正文；不依赖全文索引可用。候选来自当前笔记的文件名（不含 `.md`）、front matter `title` 与 `aliases`，排除当前笔记自身。
- 忽略大小写，ASCII 字母、数字与 `_` 两端要求词边界；中文按子串匹配。相同起点只留最长名字，重叠命中不重复列出。标题算正文；front matter、代码、图片 alt、Wikilink 与 Markdown 链接（包括标签）、自动链接和属性值不算。
- 每条显示来源标题、路径、命中名字与正文片段。点行打开来源笔记并定位、高亮所在块，不改写笔记；来源指纹变化或编辑器有未保存修改时只打开笔记、不使用旧偏移。
- 保存、删除、重命名、外部修改触发刷新；切换笔记清空结果与旧任务，迟到结果不能填回新笔记。读取失败显示错误，不把无效 UTF-8 静默当成「没有提及」。
- 目前最多列 200 条，超限明确提示；没有自动补链、提及分页或专用键盘走位。名字跨 Markdown 节点（例如中间加了强调标记）不会合并匹配；只读落盘版本，未保存修改不会进入扫描。大库全量扫描的性能未验收。

自动化：core 5 项匹配回归，app 7 项扫描、超限、错误、按需加载、刷新、切换笔记、来源定位与工作区点击回归。来源定位保留原反链的版本保护。

```sh
cargo test -p aero-core -- mentions
cargo test -p aero-app -- mention
bash scripts/check-m1.sh
```

本机全量门禁通过：1149 项通过、4 项忽略，无失败；不等于原生 IME、性能与正式发布门禁通过。

真实窗口验收使用隔离样例库，新增「提及验收」笔记：纯文本一次提到「目标笔记」，同名行内代码、Wikilink 和 Markdown 链接不计入；浅色和深色均显示 1 条，点行切到来源并高亮正确段落；外部删除纯文本提及后自动刷新为空，原有入链 / 出链页仍可切换。截图为本次本机临时证据，后续运行会清理，不作为打包产物：

- [浅色列表](file:///tmp/aero-ui/shots/view/mentions-light~7.png)
- [来源定位](file:///tmp/aero-ui/shots/view/mentions-source~9.png)
- [深色列表](file:///tmp/aero-ui/shots/view/mentions-dark~10.png)
- [外部删除后的空状态](file:///tmp/aero-ui/shots/view/mentions-empty~11.png)

## 局部图谱（2026-12-22）

- 文末引用区第四页为「局部图谱」，按需后台扫描磁盘笔记，使用现有 Wikilink 扫描器与 Resolver 得到当前笔记的一跳关联；同一邻居按路径去重，标题 / 别名按既有解析优先级处理，歧义、未解析、自引用、代码和嵌入不计。
- 当前笔记位于中心，邻居按路径排序、环形排布，连线表示关联；节点文字区分入链、出链、双向。点击邻居沿用工作区打开笔记的保存保护，保持图谱页并以新笔记重新居中。
- 保存、重命名、删除和外部修改后刷新；切换笔记清空旧图谱，迟到任务不能覆盖新中心。读盘失败显示错误，孤立笔记仍显示中心节点和空状态。
- 当前只展示最多 8 篇邻居并明确提示截断；仅处理 Wikilink，不包含普通 Markdown 链接、未链接提及或邻居之间的关系。没有多跳、力导向、拖动 / 缩放或专用键盘走位；大库全量扫描性能未验收。

图谱接入后全量门禁 1152 项通过、4 项忽略，无失败；四个正式 crate 的 `cargo clippy --all-targets --all-features -- -D warnings` 通过。

自动化新增 3 项：`graph_keeps_resolved_one_hop_neighbors_and_merges_both_directions`、`graph_refuses_ambiguous_names_and_reports_its_display_limit`、`local_graph_tab_opens_a_neighbor_and_recenters_on_it`。前两项验证查询范围、方向、去重、歧义与显示上限；工作区回归实际点击图谱页和邻居节点，断言新中心与旧中心清除。

```sh
cargo test -p aero-app -- local_graph
```

本机真实窗口已核对浅色的两条入链、邻居点击后的重新居中和出链标签、深色显示，以及外部删除 Wikilink 后变为孤立节点；普通 Markdown 链接仍留在出链页，不进入图谱。截图为临时证据：

- [浅色图谱](file:///tmp/aero-ui/shots/view/graph-light~15.png)
- [点击后重新居中](file:///tmp/aero-ui/shots/view/graph-recentered~17.png)
- [深色图谱](file:///tmp/aero-ui/shots/view/graph-dark~18.png)
- [外部删链后的孤立节点](file:///tmp/aero-ui/shots/view/graph-empty~19.png)

## 局部图谱扩展（2026-12-24）

本节为当前实现，上方 12 月 22 日的一跳 / 8 邻居限制保留为历史。

- 取数覆盖 Wikilink、笔记指针与普通 Markdown 行内 / 引用式链接。普通链接用同一 comrak 选项提取真实 Link 节点，不使用改名时的逐链接重解析；图片及其 alt、代码、外部 URL、无效编码和越界不计。按来源目录解析普通路径，只匹配库中真实笔记，不猜同名根目录文件，也不把 `report.pdf` 补成 `report.pdf.md`。按原始 URI 判断外部 scheme，不误排除 `./note:name.md` 或 `%3A` 编码的合法文件名；指针显示名不作为目标，外部指针不猜成库内文件。
- 跳数为 1–3，默认 2；沿入链与出链广度优先展开，路径去重、循环不反复展开，保留节点之间的有向边。最多 64 个节点（含中心）与 256 条边，显示截断提示；边排序优先保留中心入链 / 出链。初始布局按跳数分层并错开角度，避免简单三跳链的节点互相遮挡。
- 节点可拖动，4 px 阈值区分拖动与点击，连线随位置更新，拖动不打开笔记；点击仍沿原保存保护打开目标并重新居中。按钮和 `⌘ + 滚轮` 缩放到 50%–300%，命令滚轮保持指针锚点，普通滚轮传给文档。「重置」恢复节点位置与 100% 缩放，跳数不变；中心变化清空位置和缩放，外部刷新保留仍存在的节点。状态只在当前引用视图内，不写 Markdown 或 Workspace 配置。
- 专项 14 项通过，包含真实事件驱动的拖动、跳数 / 缩放按钮、命令 / 普通滚轮、点击与重中心；核心另有普通链接路径 / 引用定义 / 保护上下文回归。滚轮测试初次因图谱在窗口可见区之外而未触发，先滚入视口后通过，未替换为直接调用处理函数。附件误判、密集边截断、简单三跳节点遮挡、相对冒号文件名和外部指针均有先失败后通过的回归。
- 最终四个正式 crate 默认并行完整回归 **1,324 项通过、4 项忽略、无失败**；全 targets / features 严格 Clippy、core / embedding 文档检查、构建和差异格式检查通过。该结果不关闭原生 IME、全面 GUI 性能、正式发布或其他平台门槛。
- 真实 Aero 窗口使用隔离样本，核对浅色 1 / 2 / 3 跳、双向箭头、拖动和连线、按钮 / 命令滚轮缩放、深色、重置与点击重中心；五篇样本在交互后逐字节未变。外部移除第二跳笔记的普通链接后，第三跳节点自动消失、节点 / 边计数刷新。没有操作个人 Workspace，验收应用已停止。

临时证据：[浅色两跳](file:///tmp/aero-ui-graph/shots/view/graph-two-hops-light~3.png)、[三跳](file:///tmp/aero-ui-graph/shots/view/graph-three-hops-light~6.png)、[拖动](file:///tmp/aero-ui-graph/shots/view/graph-drag-light~7.png)、[深色缩放](file:///tmp/aero-ui-graph/shots/view/graph-zoom-dark~9.png)、[重置](file:///tmp/aero-ui-graph/shots/view/graph-reset-dark~10.png)、[点击重中心](file:///tmp/aero-ui-graph/shots/view/graph-recentered-dark~11.png)、[外部删链刷新](file:///tmp/aero-ui-graph/shots/view/graph-external-refresh-dark~12.png)。

## 反链分页与标签真实操作（2026-12-25）

使用独立生成的 211 篇笔记，目标有 206 条引用。真实窗口第一页末尾显示来源 199 与「加载更多（还有6条）」；点击后继续滚动，来源 200–205 齐全且入口消失。点击来源 205 后 SRC-205 出现在编辑区，后退回目标、前进回来源。由原生截图和本机 OCR 定位控件，不以自动测试的每页两条夹具替代生产页大小 200 的验收。

首页正文及属性的 #qa 点击进入侧栏 `tag:#qa` 搜索，显示 4 条结果（含子标签）。原生右键菜单把 qa 改为 verified，首页、Alpha、目标的 front matter／行内标签正确改写；Alpha 的代码 #qa 和 Beta 的 #qa/tools 不变。Escape 取消保持全部原件，提交后在编辑器一次撤销恢复全部 211 篇的 SHA-256。未操作个人文件、系统剪贴板或个人 Workspace；只操作本轮生成的测试文件。

本轮完整回归为 1,382 项通过、4 项忽略，严格 Clippy／文档／构建通过。原图读取服务不可用，截图已保留；功能和几何证据不关闭完整人工视觉复核、候选窗或跨平台矩阵。范围与日志注意事项见 [壳层验收](m2-workspace-chrome.md)。

[第一页末尾](results/2026-12-25-workspace-chrome/backlinks-first-bottom.png) · [末页](results/2026-12-25-workspace-chrome/backlinks-final-bottom.png) · [标签改名](results/2026-12-25-workspace-chrome/tag-renamed.png) · [本轮范围](results/2026-12-25-workspace-chrome/evidence.json)


```sh
cargo test --locked --offline -p aero-core -- markdown_note_paths
cargo test --locked --offline -p aero-app -- local_graph
```

已知边界：取数仍按需扫描磁盘笔记，未保存正文不进入图谱，不改变现有反链索引与计数口径；大库扫描 / 内存 / 拖动帧率与复杂多窗口矩阵未验收。高密度节点仍可能重叠，可手动拖动和缩放，不提供力导向、专用键盘走位或全局图谱；此次不把局部能力扩展为全局交付。
