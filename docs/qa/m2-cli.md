# M2 CLI 验收

使用说明按 2026-09-26 源码更新。2026-09-22 的测试数字保留为历史记录，不代表本次复跑。对应 [方案 13.1](../project_plan.md)。

已交付：`search`、`read`、`backlinks`、`append`、`new`、`export`、`index`。无参数或 `aero <Workspace 目录>` 仍启动图形界面。开发时用 `cargo run -p aero-app -- <参数>`，打包后 CLI 与 GUI 共用应用包里的 `aero` 可执行文件。

## 用法

目录优先取 `--workspace` 指定的路径，其次取 `AERO_WORKSPACE`，最后取最近打开且仍存在的 Workspace。旧脚本仍可用 `--vault` 和 `AERO_VAULT`。索引与图形界面共用应用数据目录下的 `index/<workspace-id>/`。`--json` 将结果写到标准输出，错误写到标准错误。

```text
aero search "查询" [--tag rust] [--limit 20]
aero read <笔记> [--block ^id]
aero backlinks <笔记> [--block ^id] [--limit 50]
aero append <笔记> --text "..."
aero new <路径> [--template 名称]
aero export <笔记> --format md|html|json
aero index status
aero index rebuild
```

- `search` 的查询语法与搜索框相同（`#tag`、`tag:tag`、`-#tag`）。`--tag` 再追加一个必须命中的标签。结果是块，带路径、标题和正文摘要。
- `read` 接受 Workspace 内路径、唯一文件名、标题、别名，或索引里的 note id。`--block` 只输出那一块的源码。
- `backlinks` 只统计已经解析的入链。`--block` 再按 `^id` 筛选。
- `append` 在原文后空一行接上新段落，并更新索引。
- `new` 不带 `.md` 时补上。已存在则失败，不覆盖。`--template` 读取 `.aero/templates/<名称>.md`，模板名不能是路径。没有模板时写入一级标题。
- `export` 输出到标准输出：`md` 是 Markdown 源码，`html` 是渲染内容，`json` 包含路径、标题、源码与块列表。它不是附件打包器；`md` 输出会整理尾部空白，不用于字节级备份。可用 shell 重定向保存。
- `index status` 对比已索引笔记数和磁盘上的笔记数。`rebuild` 清空后按磁盘重建。
- `search` 目前只有全文检索，不调用图形界面的本地语义模型。

索引可用时，`new` / `append` 同步更新索引；GUI 正占用索引时先写文件，由 GUI 文件监听接续更新。应用未运行时，外部编辑不会由 CLI 持续监听，需要重开应用或 `index rebuild` 才能确保搜索与磁盘一致。

## 应用打开时使用 CLI

- `read`、`export`、`append` 指定实际存在的 Workspace 内路径时直接读写文件，`new` 也不要求先拿到索引锁；通过标题、别名或 note id 解析目标时仍可能需要索引。并发使用时优先传 `note.md` 这样的明确路径。
- `search`、`backlinks`、`index status` 遇到引擎锁冲突时，复制全文索引到临时目录后查询，并读取原元数据库。这不是与 GUI 写入一致的事务快照，可能缺少尚未刷盘的内容；复制或打开副本也可能失败，不能当作最新结果保证。
- `index rebuild` 不使用临时副本，需要先退出占用该 Workspace 索引的应用。
- CLI 写入不会修改 GUI 的未保存内存；GUI 按外部修改规则重载或提示冲突。

## 自动化（2026-09-22 历史记录）

新增 6 项回归，全量 **512 项通过**（app 283、链接绘制集成 17、core 156、往返 5、index 50、反链计数集成 1）。

- `gui_launch_is_not_a_subcommand`：无参数和库路径不进入命令行；子命令和 `--help` 进入。
- `help_lists_the_six_commands`：帮助里能看到六个子命令。
- `new_append_read_search_and_backlinks_share_one_index`：新建、追加 `[[链接]]`、重建后能读到、能搜到、反链能指回来；缺失块 id 报错。
- `new_refuses_to_overwrite_and_template_is_copied`：模板正文原样写入；再次新建失败；模板名不能带路径。
- `recent_workspace_is_used_when_no_flag_is_given` 验证未指定目录时会使用最近打开的 Workspace。
- `append_keeps_a_blank_line_and_rejects_empty_text`：追加前留一个空行；空文字拒绝。

```sh
cargo fmt -p aero-core -p aero-index -p aero-app -- --check
cargo test --locked --offline -p aero-app --bin aero cli::
cargo test --locked --offline -p aero-core -p aero-index -p aero-app
```

## 后续代码覆盖与限制（2026-09-26 历史）

当前源码另含 `export_writes_markdown_html_and_json` 与 `file_commands_work_while_the_index_lock_is_held`，分别覆盖三种导出和索引被占用时的文件操作 / 搜索回退。上面的 512 项仅为 2026-09-22 的结果；最近全工作区记录见 [2026-09-26 性能验收](performance-followup-2026-09-26.md)。

无参数启动仍是窗口，帮助用 `aero --help`；CLI 尚无语义搜索或 MCP 服务。索引副本不能保证与正在写入的 GUI 完全同步。

## GUI 导出与源码打印（2026-12-22）

- 文件菜单与命令面板增加「导出 Markdown…」「导出 HTML…」「导出 JSON…」，使用当前编辑器在打开对话框时的快照，包括未保存内容，不要求先保存。
- 系统保存对话框默认建议 `<笔记名>-导出.<后缀>`；用户确认后在后台用临时文件原子发布。取消不写文件；明确禁止覆盖当前笔记（包括指向它的现有路径），导出不改变原笔记或编辑器状态。
- Markdown 保留当前缓冲的文本与尾部换行；HTML 是带 UTF-8 声明的完整页面，标题转义，内容复用 core 渲染，颜色转为浅色样式；JSON 包含路径、标题、Markdown 和块列表。它们不是附件打包器，不复制附件或自动解决导出目录中的相对资源地址。
- macOS 增加「打印 Markdown 源码…」，用当前快照构建原生文本视图，必须先显示系统打印确认面板；取消不提交作业，未覆盖 `⌘P` 快速打开或 `⌘⇧E` 文件定位。当前是源码打印，尚不是编辑器富文本 / 图片 / 表格的同版式打印，也没有单独的 GUI PDF 导出格式。
- 打印视图解除初始 frame 的最小尺寸限制；162 字节短文的高度从 720 降为 104，原生预览由 2 页（后一页空白）变为 1 页。该项以本机尺寸诊断与原生面板复测验证，不计为新增无头测试。

自动化：`gui_export_uses_the_unsaved_snapshot_and_cancellation_writes_nothing` 验证三种导出都含未保存编辑、取消不写、原笔记不变、不能覆盖原笔记；`print_command_is_available_for_an_open_note` 验证打印命令范围，不模拟或提交真实打印作业。

```sh
cargo test -p aero-app -- gui_export
cargo test -p aero-app -- print_command_is_available
```

真实窗口已核对导出 / 打印命令、保存对话框的建议名字、打印确认面板和短文分页。保存路径选择与落盘、取消和覆盖保护由无头回归验证；本机没有点击系统面板的「保存」或「打印」，打印任务实际提交、长文分页、其他平台与完整打印排版仍未验收。测试结束停止隔离应用，不影响用户笔记或打印队列。

- [导出命令](file:///tmp/aero-ui/shots/view/export-command~48.png)
- [原生保存面板](file:///tmp/aero-ui/shots/export-panel-native-1.png)
- [打印命令](file:///tmp/aero-ui/shots/view/print-command~50.png)
- [修正后的单页打印预览](file:///tmp/aero-ui/shots/print-panel-native-fixed.png)

导出 / 打印入口接入阶段完整门禁 1170 项通过、4 项忽略；后续 O1 元数据缓存接入后全量为 1176 项通过，四个正式 crate 的 Clippy 和 core 文档检查通过。过程中一次诊断详细阶段记录断言失败，单项、8 线程诊断组、32 线程全应用及完整门禁复跑均通过，未改诊断生产逻辑；保留失败记录信息，不能称为已定位并修复该偶发问题。

## 离线富文本与分页打印（2026-12-23）

「打印笔记…」现在输出当前快照的标题、行内格式、列表、引用、代码、本地图片和原生表格。HTML 先经过标签 / 属性白名单，不保留脚本、样式导入、事件处理或网络资源；图片限定 Workspace 内路径并栅格化为嵌入 PNG，中文路径先解码，远程 / 缺失 / 超预算图片以替代文本显示。正文转换输入最多 2 MiB，本地图片读取共享 16 MiB 预算，不复制或上传笔记。

原生打印采用显式 NSTextStorage / NSLayoutManager / NSTextContainer，表格以 NSTextTableBlock 分配行列、宽度和边框，普通文本保持富格式。默认 NSTextView 的表格预览曾摊平为文字，明确 TextKit 容器后已在真实预览中修正。原始笔记与导出行为不变；系统打印面板先确认，可使用系统 PDF 功能，但没有新增独立 GUI PDF 导出格式。

新增 3 项 app 回归和 core 2 项 HTML 回归，覆盖未保存内容、本地与远程图片、中文路径、表格结构、格式与活跃内容过滤。原生单页、两列表格、本地图片两页及取消已核对；没有提交实际打印任务，也不把结果扩展到其他平台、全部数学 / Mermaid / PDF 内容或与编辑器完全同版式。

- [原生两列表格](file:///tmp/aero-ui/shots/view/print-textkit-table-native.png)
- [本地图片与两页分页](file:///tmp/aero-ui/shots/view/print-images-pages-native-fixed.png)

## 特殊内容打印续作（2026-12-24）

打印快照解析与渲染移到后台，主线程仅创建原生文本视图与确认面板。块公式、行内公式、Mermaid 和本地 PDF 的指定页复用既有离线渲染器并嵌入 PNG；正文最多 128 项富内容、共享 16 MiB PNG 预算，PDF 输入最多 16 MiB 且限定 Workspace 内。图表 / PDF / 普通图片的实际 PNG 宽度不超过 480，而非只写 HTML 宽度（原生导入可能忽略）；渲染失败返回错误，不静默丢失公式或页面。

新增真实内容回归覆盖两种公式、图表、两页合成 PDF 的第二页、源笔记不变与实际图片尺寸。原生预览已核对公式、表格和完整 Mermaid 图表；首次截图发现图表裁切，修正实际位图尺寸后重新取证。预览为独立原生窗口，命令通道在模态期间超时不能视为产品失败；曾出现正常保存关闭的日志，没有新的崩溃报告证据。当前打印队列查询为空，没有通过自动化点击「打印」。PDF 指定页原生预览、任意富内容同版式、实际作业仍未完成验收。

- [受限位图宽度后的特殊内容预览](file:///tmp/aero-ui/shots/view/print-special-bounded-immediate.png)

## 签名更新客户端（2026-12-23）

更新机制已接入，但当前没有正式端点、公钥或发布包，默认不联网、不下载和不安装。发布者须在构建时提供 `AERO_UPDATE_URL`（完整签名清单 HTTPS 地址）与 `AERO_UPDATE_PUBLIC_KEY`（Base64 的 32 字节 Ed25519 公钥）；公钥不是私钥，不能把签名私钥打进应用。自动安装仅支持可写目录里的 macOS Developer ID 签名应用，不请求提权。

清单顶层为 `payload` 字符串和 `signature` Base64 签名；签名覆盖 payload 的原始 UTF-8 字节。payload 是包含 `version`、`target`、`url`、`sha256`、`size`、`notes` 的 JSON，target 必须匹配构建 target，URL 是发布者提供的 DMG HTTPS 地址。只接受更新的稳定版本；清单最多 64 KiB、发布说明最多 8 KiB、包最多 512 MiB。HTTPS 地址禁止凭据 / 查询 / 片段，不跟随重定向，不将笔记或认证环境变量发送到更新服务器。

「下载并验证」检查包长度 / SHA-256，以只读方式挂载，校验新应用的签名、Developer ID 团队、Bundle ID 和版本，再暂存到应用所在文件系统。点击「保存并重启安装」后，原保存屏障先完成所有编辑器的保存与索引关闭；仅成功的 Quit 会写入专属保存确认。助手同时验证确认与父进程退出，保存失败、取消或强制结束不能直接安装。替换失败尝试恢复旧版本；成功后重启，旧应用保留在 `.aero-update-*/previous.app`，不改应用数据或 Workspace。2026-12-24 已接入初始化 / 主窗口两帧绘制的启动确认、超时 / 退出回滚和确认后清理；该确认不代表全库索引或长期运行健康，生产渠道与真实更新安装仍未验收。

9 项客户端 / 文件 / 保存确认回归通过：签名篡改、降级 / 跨平台、HTTPS / 指纹 / 大小、真实 loopback 合成下载与重定向、create-only 下载、备份 / 发布失败保护，以及取消 / 缺少保存确认。原生未配置渠道提示已核对。没有查询未经授权的商业服务、下载正式包、使用发布证书或安装到用户应用；不能把机制验证计为正式自动更新渠道已上线。

- [未配置渠道](file:///tmp/aero-ui/shots/view/update-unconfigured-native-dark~150.png)

```sh
cargo test --locked -p aero-app -- updates::tests
cargo test --locked -p aero-app -- print_markup_
cargo test --locked -p aero-core -- print_html
```
