# M1 性能验收

2026-09-16，Apple M5 Pro / 48 GiB / macOS 26.6.2 / Rust 1.98.1，release profile。
这不是计划的 M2 / 16 GB 参考机器；结果不能直接宣称参考机验收通过。

## 方法

运行 `cargo run --locked --release -p aero-index --example m1_bench -- 10000` 或 `100000`。
基准生成独立临时 Workspace 和索引，平均每篇约 2.87 KB、13 个可索引块，含中英文、Markdown、链接、标签；退出后清理。内容刻意可重复，不能替代真实个人 Workspace 的语料与查询质量验收。

- 全量重建：新建 Indexer → 全库扫描/读取 → Document 解析 → SQLite 元数据 → zvec FTS → flush + optimize。生成测试文件的时间不计入。
- 搜索：7 类查询，先各预热一次，再做 210 次；取最近秩 p95。包含中文、英文多词、标签和无命中短语，非空查询同时校验确实有结果。
- 增量：30 篇不同笔记；从原子保存完成开始，经过解析/SQLite/FTS 写入，再搜索新增关键词并确认命中对应笔记。记录最大值。
- 文档：约 1/10 MiB 的有效 UTF-8 Markdown，记录 Document 构造；分别做 20 次单字节编辑和整篇重解析，p99 在这个小样本下等于最大值。这是定位同步解析成本的诊断，不是实际 GUI 的输入 p99。
- 内存：`/usr/bin/time -l` 的最大 RSS 是整个基准进程的峰值，包含索引、文档解析等阶段。不能据此当作“打开 10 个文档时的 GUI 常驻内存”。

100k 模式内置三个索引绝对预算，任一个不满足即非零退出；没有 `continue-on-error` 或放宽阈值。GUI、内存、相对 20% 回归门禁尚未实现。

## 首轮记录

首轮与其他构建/验收任务有部分并行，因此 100k 的临界结果安排了单独复测。

| 指标 | 10k | 100k 首轮 | 计划预算 |
| --- | ---: | ---: | --- |
| 全量重建（含 optimize） | 21.973 s | 189.058 s | 100k < 180 s |
| 全文搜索 p95 | 4.915 ms | 54.091 ms | 100k < 50 ms |
| 保存后到可搜索，30 次最大值 | 2.391 ms | 3.187 ms | < 300 ms |
| 1 MiB Document 构造 | 10.530 ms | 14.783 ms | GUI 首帧 < 100 ms，不能等同 |
| 10 MiB Document 构造 | 128.989 ms | 128.564 ms | GUI 首帧 < 1 s，不能等同 |
| 1 MiB 编辑＋重解析，20 次 p99 | 9.367 ms | 11.308 ms | GUI 输入到绘制 p99 < 16 ms |
| 10 MiB 编辑＋重解析，20 次 p99 | 105.343 ms | 107.394 ms | 同上；仅 CPU 阶段已超预算 |

原始数据：[10k JSONL](results/2026-09-16-bench-10k.jsonl)、[100k 首轮 JSONL](results/2026-09-16-bench-100k-first.jsonl)。

## wikilink 索引接入后的复测（2026-09-16 晚）

wikilink 让每篇多了 `links` 表写入（基准语料每篇 12 条、全部可解析）与保存后的入链重判。同机同时段把 M1 基线二进制与当前代码背靠背各跑一次 100k 作对照（此时机器明显比上午慢：基线自己的全量重建从 169.7 s 变成 193.2 s，纯 CPU 的 1 MiB Document 构造也从 9.3 ms 变成 13.5 ms）。

| 指标 | 基线二进制（同时段） | 当前 | 备注 |
| --- | ---: | ---: | --- |
| 全量重建（含 optimize） | 193.160 s | 199.362 s | +3%；1.2M 行 `links` 写入。两者都超 180 s 预算，预算需在参考机复核 |
| 全文搜索 p95 | 49.674 ms | 78.424 ms | 搜索代码未变；同一二进制前一轮 49.464 ms，视为噪声 |
| 保存后到可搜索，30 次最大值 | 2.605 ms | 7.079 ms | 修正前 19.155 ms：被引用 1200 次的笔记每次保存都重判全部入链；现只在新建 / 改标题 / 重命名 / 删除时重判 |
| 10k 全量重建 / 搜索 p95 / 保存 | 17.997 s / 5.565 ms / 2.830 ms | 17.280 s / 5.247 ms / 3.510 ms | 沙箱内背靠背 |

优化项：标签抽取与 wikilink 扫描共用一次 comrak 解析；全量同步给新文件预分配 `note_id`，链接入库即解析，行按 256 篇一个事务攒批；同步结束只重判"未解析 + 名字有竞争"的行。

原始数据：[基线复跑](results/2026-09-16-bench-100k-baseline-rerun.jsonl)、[当前](results/2026-09-16-bench-100k-links.jsonl)。

## 尚未验收的 GUI 指标

- 冷启动到可交互 < 500 ms：需要实际应用的启动/首帧时间点；不能用 Indexer 打开或 Document 构造代替。
- 1/10 MiB 文件首帧：需包含读取、解析、视图构造、布局与实际 GPU 绘制。
- 输入到绘制 p99 < 16 ms、长文档 60 fps：需真实窗口事件与呈现时序；当前同步整篇解析的 10 MiB 成本已经提示架构缺口。
- 10k Workspace 打开 10 文档的常驻内存 < 300 MB：当前产品仅持有一个活动编辑器，需要先明确该验收场景；此次未冒充通过。
- 固定参考机器、真实笔记语料、nightly 历史基线及 20% 回归门禁仍待补齐。

## P1 release 真实窗口首轮验收（2026-11-29）

**首轮未通过。** 两轮的输入到字形呈现 p95 超过 50 ms，p99 和滚动帧间隔均达到本轮门槛。本轮采集输入和持续滚动。悬停、菜单、拖动、同步引用传播、事务反馈，以及对发布二进制的 RSS 对照仍待验收。[P1 性能门槛](../edit_experience/edit_experience_request.md#151-性能验收口径)

| 场景 | 输入样本 | 输入 p95 ≤ 50 ms | 输入 p99 ≤ 100 ms | 滚动帧间隔 p95 ≤ 20 ms | 最长滚动间隔 < 100 ms | 约 30 秒内正文变化帧 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 浅色（原样 release） | 200 | 59.84 | 60.46 | 17.46 | 37.98 | 1,785 |
| 深色（隔离 release 构建） | 200 | 59.71 | 60.44 | 17.81 | 45.89 | 1,748 |

- 测试机为 Apple M5 Pro／48 GiB，macOS 27.2.1（26B131）。窗口 1440×900 逻辑点，内屏临时设为固定 60 Hz、Retina 2×。两次采样均确认应用进程 nice 为 0。Aero 基线为 `31fdfb9`，子模块为 `e6f3263`。[环境与构建指纹](results/2026-11-29-p1-release/evidence.json)
- Aero release CLI 解析夹具得到 1,000 块、1,055,678 字节，包含中英混排、10 条同步引用与三层嵌套。两种主题的初始窗口均显示 10 条引用。独立临时库与应用状态目录用于各轮测试。输入样本复位后，笔记逐字节一致。[夹具生成器](results/2026-11-29-p1-release/fixture.py) · [浅色截屏](results/2026-11-29-p1-release/light-reference-proof.png) · [深色截屏](results/2026-11-29-p1-release/dark-reference-proof.png)
- 浅色用原样 release。当前构建启动为浅色，系统切到深色后的正文仍显示浅色。深色样本来自隔离副本中只增加一行主题初始化的 release 构建，采样前校验正文背景像素。这组深色数据可作诊断，产品原样构建的深色验收仍开放。[深色构建补丁](results/2026-11-29-p1-release/dark-theme.patch)
- 输入从原生按键发出时刻计到第一帧出现已校准的 `M` 字形。15 次预热后，各主题保留 200 次有效样本。滚动先预热 1 秒，随后按每秒约 60 次发送原生滚轮事件，连续采样 30 秒。使用 ScreenCaptureKit 的 WindowServer `displayTime` 计时，按正文像素区分变化帧，最近秩计算分位数。[浅色原始样本](results/2026-11-29-p1-release/light.json) · [深色原始样本](results/2026-11-29-p1-release/dark.json)
- RSS 每秒采样。浅色和深色的采样峰值分别为 337.8 MiB 和 334.7 MiB，末 10 个样本的中位数分别为 306.6 MiB 和 298.1 MiB。[浅色 RSS](results/2026-11-29-p1-release/light-rss.csv) · [深色 RSS](results/2026-11-29-p1-release/dark-rss.csv)

从仓库根目录复跑原样浅色构建。采样依赖 macOS 的屏幕录制、辅助功能和键盘事件权限，执行时使用独立前台窗口并自动恢复原显示模式。

```sh
cargo build --locked --offline --release -p aero-app
zsh -f docs/qa/results/2026-11-29-p1-release/run.zsh \
  /private/tmp/aero-p1-rerun target/release/aero light light-rerun \
  .agents/skills/aero-ui-test/scripts/window.js
```

本轮深色诊断使用相同基线的隔离检出，应用随附补丁后构建 release。11 月 30 日起，应用从窗口的系统外观初始化主题，并监听系统外观变化。后续复测可在深色系统外观下使用同一份 release 二进制，给采样脚本传入 `dark`。[采样实现](results/2026-11-29-p1-release/window-perf.swift)

### P1 输入延迟定位

同一原样 release 在 1440×900 窗口中测得以下对照。每组短文档保留 120 次有效输入，Aero 写回文档的诊断计时 `edit_input` 在 1,000 块验收场景中最高为 1.095 ms，范围为编辑器的 Change 处理函数。[定位样本](results/2026-11-29-p1-release/latency-controls.json)

| 夹具 | 固定刷新率 | 输入 p95 |
| --- | ---: | ---: |
| P1 首轮浅色 | 60 Hz | 59.84 ms |
| 1,010 字节，10 条可见引用 | 60 Hz | 61.64 ms |
| 230 字节，零引用 | 60 Hz | 59.18 ms |
| 230 字节，零引用 | 50 Hz | 70.22 ms |

短文档的 60 Hz 结果仍接近 60 ms，同一短文档在 50 Hz 时 p95 增加约 11 ms。这些结果把后续定位重点放在输入到帧呈现的时序。

### Metal 渲染提前量对照

同一个隔离 release 二进制，仅在创建 `CAMetalDisplayLink` 时切换 `preferredFrameLatency`。本机读出的默认值为 2，实验组读回值为 1。两组使用浅色的完整 P1 夹具，在固定 60 Hz 下各测 200 次输入和 30 秒滚动。[Apple API 说明](https://developer.apple.com/documentation/quartzcore/cametaldisplaylink/preferredframelatency) · [实验补丁](results/2026-11-29-p1-release/metal-latency-experiment.patch)

| 设定 | 输入 p95 | 输入 p99 | 滚动帧间隔 p95 | 最长滚动间隔 |
| --- | ---: | ---: | ---: | ---: |
| 默认两帧 | 58.23 ms | 59.01 ms | 17.38 ms | 33.35 ms |
| 优先一帧 | 58.84 ms | 60.06 ms | 17.36 ms | 25.01 ms |

缩短渲染提前量后，输入 p95 仍超过 50 ms，两组的滚动指标均达标。实验补丁和结果已归档。[构建与结果](results/2026-11-29-p1-release/metal-latency-evidence.json) · [两帧原始样本](results/2026-11-29-p1-release/metal-two-frames.json) · [一帧原始样本](results/2026-11-29-p1-release/metal-one-frame.json)

### 合成帧捕获路径对照

保持 60 Hz、原样 release、230 字节的无引用笔记，以及相同的字形判定条件。窗口独立流的输入 p95 为 59.18 ms，改用只包含 Aero 测试窗口的显示器流后为 68.96 ms。显示器流的帧回调在其 `displayTime` 之前收到符合条件的像素，两个采样口径应各自对照。后续可用原生输入到达、GPUI 绘制提交、Metal drawable 实际呈现的时间点定位各段开销。[显示器流样本](results/2026-11-29-p1-release/latency-display-stream.json)

### macOS 帧调度优化

在隔离 release 中对照帧调度路径。测试使用相同的 1,000 块夹具、浅色窗口和固定 60 Hz。单独一轮用 Shift+M 各采集 45 次有效输入，并配对原生按键、Metal 提交、drawable 呈现和窗口字形的时间戳。[对照数据](results/2026-11-29-p1-release/macos-frame-diagnostics.json)

| 路径 | 按键到窗口字形 p95 | 按键到 drawable 呈现 p95 | 提交到 drawable 呈现 p95 |
| --- | ---: | ---: | ---: |
| CAMetalDisplayLink | 57.80 ms | 68.16 ms | 47.15 ms |
| CVDisplayLink | 31.75 ms | 58.08 ms | 41.14 ms |

窗口捕获先于对应 drawable 的呈现时间。CVDisplayLink 在两种口径下均降低延迟，按 drawable 计时仍高于 50 ms。Aero 的 macOS 构建现优先使用 GPUI 已有的共享 CVDisplayLink，启动失败时回退到可用的 CAMetalDisplayLink。[Metal 呈现时间](https://developer.apple.com/documentation/metal/mtldrawable/presentedtime) · [窗口捕获时间](https://developer.apple.com/documentation/screencapturekit/scstreamframeinfo/displaytime) · [本地补丁](../../forks/gpui-kit/patches/gpui-pre-macos/README.md)

另在隔离构建中于原生文本回调后立即提交。80 次输入中有 79 次配对到实际呈现。文本变更到提交 p95 从 17.03 ms 降到 4.42 ms，按键到 drawable 呈现 p95 为 56.31 ms，p99 为 88.45 ms。提交等待缩短后，原生呈现 p95 仍高于 50 ms。[配对样本](results/2026-11-29-p1-release/macos-frame-diagnostics.json)

同机对照原版和优化版的正常 release 构建。各采集 200 次输入和 30 秒滚动，样本按窗口捕获的字形和正文像素变化计时。优化版输入 p95 降低约 38%，滚动间隔升高后仍在预算内。测试结束后两份笔记均与原始夹具逐字节一致。

| 构建 | 输入 p95 | 输入 p99 | 滚动帧间隔 p95 | 最长滚动间隔 | 正文变化帧 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 原版 | 59.88 ms | 63.25 ms | 17.32 ms | 33.39 ms | 1,797 |
| 优化版 | 37.06 ms | 39.72 ms | 18.42 ms | 41.48 ms | 1,736 |

原版与优化版窗口各空闲采样 8 秒，Aero 进程 CPU 中位数从 0.0% 升到 0.5%。macOS 原生权限下应用回归 690 项通过、2 项跳过。[原版样本](results/2026-11-29-p1-release/frame-scheduling-stock.json) · [优化版样本](results/2026-11-29-p1-release/frame-scheduling-optimized.json) · [构建指纹与结果](results/2026-11-29-p1-release/frame-scheduling-evidence.json)

引用预取复用首次嵌入扫描的结果，省去当前文档的一次全文 Markdown 解析。使用 P1 夹具交替测量重构前后的根文档引用发现，各保留 75 次。耗时中位数从 13.53 ms 降到 8.96 ms，p95 从 19.04 ms 降到 12.98 ms。该微基准覆盖引用发现，实际载入和解析引用来源使用真实窗口采样与应用回归验证。[引用扫描实现](../../crates/aero-app/src/editor/embeds_ui.rs)

## 当前构建的双主题与 P2 复测（2026-11-30）

实际 Aero 窗口在系统切换深浅色后，正文同一背景像素分别为 `#0A0A0A` 和 `#FFFFFF`。P1 夹具保持 1,000 块、1,055,678 字节，SHA-256 与 11 月 29 日一致。P2 夹具由 Aero CLI 确认为 10,000 块、10,617,388 字节，包含 100 个同步引用位置、八层容器、列表和代码块。复跑 P2 时给同一采样脚本追加 `200 30 P2`，并用 ABC 键盘布局发出 Shift+M。[夹具生成器](results/2026-11-29-p1-release/fixture.py) · [采样脚本](results/2026-11-29-p1-release/run.zsh)

同一台 Apple M5 Pro／48 GiB 的固定 60 Hz 内屏、1440×900 逻辑点窗口，以 ScreenCaptureKit 检测窗口字形出现和滚动时正文变化。每组 200 次输入和 30 秒滚动，结束后核对测试笔记逐字节一致。

P1 深色用 `⌘Z` 复位字形。P2 浅色用 Backspace 复位，复跑时设 `AERO_P1_RESET=backspace`。

| 场景 | 输入 p95／p99 | 滚动间隔 p95／最长 | 采样峰值 RSS | 结果 |
| --- | ---: | ---: | ---: | --- |
| P1 深色 | 39.36／49.51 ms | 18.30／39.44 ms | 377.31 MiB | 窗口字形与滚动达标 |
| P2 浅色 | 114.99／147.56 ms | 17.78／51.27 ms | 1,461.36 MiB | 输入超预算，滚动达标 |

P2 浅色应用日志记录了 432 次后台解析完成，其中 354 次因文档版本已变化而作废。解析操作耗时 p95 为 149.32 ms。该探针在段末编辑且段落含表情，当前段落快速路径会回退到整篇解析。日志中的解析时间与窗口输入延迟分别计时。

当前构建的 P1 浅色复测在预热字形复位时中止，沿用上节 11 月 29 日的成功对照。P2 深色在第 163 次试验未捕获预期的撤销帧，中止前的数据未计入交付验收。

P3 要求多个窗口同时呈现同一来源的更新。当前 GUI 创建一个工作区窗口，可在其中打开多个标签。多窗口共享来源的验证仍开放。悬停、菜单、拖动、引用更新、事务反馈和发布基线 RSS 对照也仍待采样。

## 长文输入与前缀读取优化（2026-12-25）

同一 Apple M5 Pro／48 GiB、macOS 27.2.1（26B131）、固定 60 Hz 与 1440×900 逻辑点窗口，使用原 P2 的 10,000 块、10,617,388 字节夹具。每轮保留 200 次有效字形输入和 30 秒滚动；最终另关闭并重新打开 P2 标签 10 次，从原生文件树点击计到首个匹配正文的合成帧。文件系统缓存已预热，不是冷启动或 Metal drawable 的实际呈现时间。每轮独立 Workspace／应用状态，结束时笔记逐字节与原件一致。

| 构建 | 输入 p95／p99 | 滚动间隔 p95／最长 | 重开正文首帧 p95 |
| --- | ---: | ---: | ---: |
| 本轮优化前 | 108.11／198.97 ms | 17.73／33.74 ms | 未采集 |
| 本轮最终优化后 | 39.31／43.49 ms | 17.92／62.30 ms | 223.18 ms（10 次） |

**P1 追加复测未通过**：1,000 块、1,055,678 字节，200 次有效输入、30 秒滚动与 10 次重开。输入 p95／p99 为 59.11／71.01 ms，滚动 p95 为 35.16 ms、最长 46.47 ms，暖缓存重开首帧 p95 为 109.49 ms；输入与滚动没有通过专项门禁，首帧也超过 1 MiB 的 100 ms 预算。输入回调记录的最长耗时为 0.189 ms，无后台整篇解析；这些不能替代字形呈现指标，后续仍需定位绘制／呈现路径。[P1 原始样本](results/2026-12-25-long-document/after-p1.json) · [P1 RSS](results/2026-12-25-long-document/after-p1-rss.csv)

- Unicode 组合字符／emoji 与无属性段末普通输入可走有界局部解析；前缀、属性、链接和结构变化仍保留全量回退、版本校验与后台管线。
- 文档主解析同时缓存 Wikilink 元数据，引用预取复用当前版本结果，不再重复解析根文档或物化根全文；编辑漂移、重解析与撤销同步更新链接区间。
- 容器前缀通过 Rope 的 LF 行索引读取块所在行的前缀，避免每次输入、展示嵌入与样式同步时复制整篇文档。范围读取与原实现逐字符一致，覆盖嵌套引用／列表，回归断言不物化全文。
- 最终输入与滚动满足 [P1–P3 基线](../edit_experience/edit_experience_request.md#15-验收标准)：输入 p95 ≤ 50 ms、p99 ≤ 100 ms，滚动 p95 ≤ 20 ms 且没有 100 ms 无反馈。此前一轮曾出现 106.76 ms 的单次滚动长帧，最终复测为 62.30 ms；不把成功复测外推为 nightly 稳定性或完整交互矩阵通过。

**内存仍未收口**：最终采样峰值 RSS 为 1,792.83 MiB，末 10 次中位数为 1,732.37 MiB，包含新增十次重开场景；优化前没有该场景，不能直接据此计算内存改善比例。`vmmap` 显示物理占用约 1.2G、峰值约 1.4G，malloc 活跃分配约 480.8M、分配区碎片约 555.1M；RSS 不能全部视为活跃 Rust 对象，也不能因此宣布内存预算达标。完整内存基线、冷启动、P3、悬停／菜单／拖动／引用传播与 nightly 20% 门禁继续开放。

一万篇独立笔记库（平均 2,867 字节）实测重建 32.35 秒、搜索 p95 9.77 ms、保存到可检索最大 11.75 ms；该 core/index 管线结果不替代 GUI 呈现。真实 debug 窗口已核对双主题长文点击、Unicode 输入／撤销与结构换行回退，正文无跳变；状态栏保存时间变化不记为正文位移。

[构建与范围](results/2026-12-25-long-document/evidence.json) · [优化前原始样本](results/2026-12-25-long-document/before-p2.json) · [最终原始样本](results/2026-12-25-long-document/after-p2.json) · [最终 RSS](results/2026-12-25-long-document/after-p2-rss.csv) · [内存映射](results/2026-12-25-long-document/after-p2-memory.txt)

采样器会临时切到 ABC 输入源并恢复；原生权限／焦点或字形验证失败则停止，不算通过。输入／滚动完成后先保存样本，后续首帧失败不会丢掉已完成数据，但缺少首帧记录不能通过门禁。可复跑：

```sh
cargo build --locked --offline --release -p aero-app
AERO_P1_RESET=backspace zsh -f docs/qa/results/2026-11-29-p1-release/run.zsh \
  /private/tmp/aero-p2-rerun target/release/aero light p2-rerun \
  .agents/skills/aero-ui-test/scripts/window.js 200 30 P2
swift -O docs/qa/results/2026-11-29-p1-release/window-perf.swift \
  check /private/tmp/aero-p2-rerun/p2-rerun.json
```

四个正式 crate 默认并行完整回归共 **1,366 项通过、4 项忽略、无失败**，严格 Clippy、core／embedding 文档、应用 debug／release 构建与差异检查通过。此前并发 release 构建期间，索引关闭用例曾触发原 20 秒等待上限；隔离复跑和无并发构建的完整复跑通过，未放宽断言或增加超时。

P2 的字形复位需给采样命令设置 `AERO_P1_RESET=backspace`；输出目录／轮次名应使用未存在的组合。该门禁只覆盖上述输入、滚动与重开首帧，不把内存及其他 GUI 指标伪装成已通过。

## 帧节奏、共享解析与重复入库（2026-12-25）

继续优化 `cb152b3`，未修改依赖、底座或系统节能设置。活动窗口不再安装额外的低电量帧间隔，非活动与热状态限制保持默认；磁盘解析按完整指纹共享，缓存按 128 项／32 MiB 估计持有存储淘汰，活跃读取者另计。目录、编辑器、标签回退与保存索引复用同一不可变解析；编辑器仍有独立文档和撤销历史。引用扫描仅捕获 Rope 快照与名称／身份元数据，实际引用的来源才物化，保留未保存来源、循环、歧义、删除恢复与冲突行为。

**主要重复工作来自关闭未改动文档后的入库**：此前十次重开仍提交十份长文索引，产生后台积压。现在在有序队列内核对已索引的内容 hash 与大小；未变只更新元数据指纹，不解析、不 FTS upsert，也不增加 optimize 计数。关闭的磁盘版本校验与保存屏障未移除。最终 P2 浅色日志有 2 次真实索引写入、11 次空操作；其中空操作仍可能等待之前的 flush，不把队列等待时间误记为重新索引耗时。

所有最终样本均为同一参考机、固定 60 Hz、1440×900 窗口，200 次有效输入、30 秒滚动、10 次暖缓存重开，结束时笔记逐字节恢复。**最终与本轮配对基线均为 `low_power_mode=false`、`thermal_state=0`**；早期约 30 FPS 的 P1 采样处于低电量模式，不能用它计算本轮代码收益。额外限速的配置回归通过，但真实低电量模式仍须补测。首帧仍是窗口合成字形，不是冷启动或 Metal drawable 呈现。

| 最终场景 | 输入 p95／p99 | 滚动 p95／最长 | 重开首帧 p95 | RSS 采样峰值／末 10 次中位数 |
| --- | ---: | ---: | ---: | ---: |
| P1 浅色 | 36.68／40.15 ms | 17.34／81.85 ms | 57.71 ms | 382.39／380.60 MiB |
| P1 深色 | 40.22／40.71 ms | 17.34／21.51 ms | 63.25 ms | 350.14／349.75 MiB |
| P2 浅色 | 40.32／48.86 ms | 17.31／34.00 ms | 56.50 ms | 1,439.61／1,244.19 MiB |
| P2 深色 | 41.14／50.94 ms | 17.24／34.01 ms | 70.98 ms | 1,658.19／1,314.98 MiB |

四组输入、滚动和重开预算通过，P1 首帧另按 100 ms 校验。同状态浅色基线的 P1 输入／滚动 p95 为 32.15／17.24 ms、首帧 73.01 ms、RSS 峰值／末段为 638.30／501.97 MiB；P2 对应为 34.35／17.30 ms、162.93 ms、1,548.72／1,382.53 MiB。本轮输入没有较该基线下降，不将绝对预算通过说成输入加速。P1 峰值降低约 40%，P2 浅色峰值降低约 7%、末段降低约 10%；未达到完整内存收口，也不外推深色或 nightly 的 20% 对照门禁。

最终 P2 浅色 `vmmap` 的 malloc 活跃分配为 162.6M，配对基线为 539.3M；最终仍有约 382.3M 分配区碎片，物理占用 933.5M、峰值约 1.4G。单位沿用 `vmmap`，不与 RSS 或全部 Rust 对象混同。P2 深色峰值仍约 1.62 GiB；冷启动、真实低电量、P3、完整 GUI／大库矩阵及 nightly 继续开放。此前共享解析但未跳过重复入库的 P2 浅色峰值仍为 1,776.23 MiB，该失败收口过程保留在证据中。

真实 debug P2 窗口核对双主题点击，屏蔽状态栏保存时间后正文像素一致；Unicode 输入／保存／撤销、结构换行／撤销逐字节恢复，外部来源从 S0 改为 S1 后所有可见引用更新，随后还原夹具并停止测试应用。系统 IME 候选窗不在本轮范围。四个正式 crate 完整回归 **1,379 项通过、4 项忽略**，严格 Clippy、core／index／embedding 文档与 debug／release 构建通过；未放宽超时或断言，旧 optimize 用例改为使用对应文本的真实保存指纹。

[本轮范围与构建](results/2026-12-25-long-document/evidence.json) · [P1 浅色](results/2026-12-25-long-document/noop-p1-light.json) · [P1 深色](results/2026-12-25-long-document/noop-p1-dark.json) · [P2 浅色](results/2026-12-25-long-document/noop-p2-light.json) · [P2 深色](results/2026-12-25-long-document/noop-p2-dark.json) · [同状态 P2 基线](results/2026-12-25-long-document/current-before-p2-light.json) · [最终 P2 内存](results/2026-12-25-long-document/noop-p2-light-memory.txt)
