# 语义搜索与模型隐私

本文说明 Aero 桌面的本地 / 可选远程语义检索与 MCP 的本地语义检索。较早的测试结果见 [性能续作验收](qa/performance-followup-2026-09-26.md)。

## 开启与使用

1. 打开一个 Workspace，按 `⌘,`，选择「搜索与隐私」。也可从「视图 → 搜索与隐私…」或搜索栏的「设置」进入。
2. 开启「允许模型下载」，再点击「下载模型」。下载与启用语义搜索是两个独立操作；仅打开语义搜索不会自动下载。
3. 开启「启用语义搜索」。模型就绪后，后台在输入空闲时为笔记建立索引；面板显示进度，可暂停或恢复。
4. 按 `⌘⇧F`，选择「混合」，输入自然语言查询。全文结果先显示，语义结果随后融合；选择「全文」只查关键词。

下载许可和语义搜索默认均关闭。模型缺失、加载中或出错时，全文搜索仍可使用；「混合」会显示相应提示。仅按标签查询时不需要语义推理。

## MCP 语义搜索

用 `aero --workspace <目录> mcp` 启动本地 stdio 服务。`semantic_search` 接受自然语言 `query`、可选的 `tags` 和 `exclude_tags`、精确的 Workspace 相对 `path`，以及 `limit`（1–200，默认 50）。查询文字也可包含 `#标签` 或 `-#标签`。结果给出笔记路径、标题、块序号、摘要和语义分数，分数越高越相似。

```json
{"query":"猫为什么经常睡觉？","tags":["动物"],"exclude_tags":["草稿"],"limit":10}
```

先在桌面打开同一个 Workspace、下载模型并开启「启用语义搜索」，等索引就绪后即可查询。已安装的模型能在关闭下载许可时离线使用。桌面与 MCP 可以同时运行。MCP 每次查询使用语义缓存的临时只读副本，并按磁盘笔记的当前版本和忽略规则过滤结果。暂停索引时仍可查询已经提交的片段。仅按标签检索时使用 `search_notes`。

## 模型与隐私

| 项目 | 当前实现 |
| --- | --- |
| 模型 | `Xenova/multilingual-e5-small`，固定修订 `761b726dd34fb83930e26aab4e9ac3899aa1fa78`，int8 ONNX |
| 下载 | 权重与 tokenizer 共 135,137,323 字节，约 135 MB；校验大小与 SHA-256 后安装 |
| 推理 | 本地 CPU 单线程，384 维；每批最多 4 段，每段最多 256 tokens（含特殊 token） |
| 网络 | 仅显式下载固定模型文件时访问 Hugging Face 及许可的分发域名；对方可见 IP 与模型请求，笔记、查询不上传 |
| 离线 | 模型下载后可离线使用；关闭下载许可不影响已有本地模型 |
| 后台调度 | 输入空闲至少 800 ms 后分批索引；查询优先，可手动暂停；模型空闲 60 秒后卸载 |

运行时模型需要数百 MB 内存；卸载模型并不表示整个进程的内存会归零。桌面已接入可选远程 Embedding 与模型名称 / 档位配置（见下节）；GPU 推理与本地其他模型档位仍未接入。

## 可选远程 Embedding（2026-12-23）

桌面「搜索与隐私」提供「本地（默认） / 远程（需授权）」。选择远程后填写服务方提供的完整 Embedding 端点、模型名称 / 档位、向量维度，以及 API 凭据的环境变量名称（可留空）；不要在界面或 URL 中填写密钥。向量维度默认 384，支持 1–4096 的整数，必须与服务方的模型输出一致，不自动猜测或截断响应。点击「应用配置」会撤回上传许可，须再次明确授权；非法输入保留已有配置。

- 下载许可、语义搜索和远程上传许可是独立开关，默认均关闭。上传授权绑定当前 Workspace；切换到其他 Workspace 不继承。撤回许可阻止后续请求，但不能收回已经发送的数据。
- 只支持 OpenAI 兼容 `POST` Embedding 接口，发送 `model`、`input`、配置的 `dimensions` 与浮点编码。服务方可见笔记片段、查询与 IP，可能保留内容并产生费用；请求不附加笔记路径。不猜造服务端点，也不自动选择商业模型。
- 仅接受 HTTPS，本机 loopback 可用 HTTP；拒绝 URL 凭据 / 查询参数 / 片段，不跟随重定向。凭据仅从指定环境变量读取，不写入 `search.toml`。每批最多 4 段、每段 32 KiB、请求最多 20 秒、响应最多 2 MiB。
- 校验响应数量、序号、配置维度和有限非零向量，按请求顺序重排并归一化。端点 / 模型 / 维度使用哈希缓存标识，切换后清理后台任务并重建语义缓存，不混用不同模型或维度的向量；全文索引不受影响。索引集合、提交、查询和只读快照使用同一维度校验，快照拒绝维度不匹配的缓存。维度纳入索引缓存身份后，旧缓存在下次启用时重建，不改写笔记。
- 模型名称可切换档位；非 384 维请求、后台索引和查询已接通，但本地其他模型与商业端点质量 / 价格 / 延迟比较没有实测。MCP 仍走本地 384 维模型，不因桌面配置而上传；远程失败保留全文搜索，不静默回退到其他模型。

已验证 5 项远程客户端回归，以及配置授权、缓存隔离、仅存环境变量名、合成笔记的真实后台索引、跨 Workspace 授权隔离与设置真实事件。HTTP 测试仅向 loopback 发送合成文本；没有向商业模型或第三方上传个人笔记。原生双主题、配置、未授权时启用语义搜索以及切回本地已核对，完整服务商连通性、性能和质量评估仍开放。

临时原生证据：[深色配置](file:///tmp/aero-ui/shots/view/remote-configured-dark~122.png)、[浅色配置](file:///tmp/aero-ui/shots/view/remote-configured-light~123.png)、[启用语义不等于上传许可](file:///tmp/aero-ui/shots/view/remote-enabled-without-upload~124.png)、[回到本地](file:///tmp/aero-ui/shots/view/remote-return-local~125.png)。最终全量串行回归通过 1,235 项、4 项忽略，严格 Clippy 与 core / embedding 文档检查通过；默认并行门禁仍有已有诊断详细日志间歇失败，不能将串行结果计为并发问题已关闭。设置落盘回归已改为等待后台关闭后检查，避免读取未完成的异步保存。随后已定位并修复诊断调用点首次注册及跨线程订阅者问题，最终默认并行完整门禁 1,247 项通过、4 项忽略，见 [最新 M1 记录](qa/m1.md#代码正文字符选区与诊断并行修复2026-12-23)；前述串行结果仍仅代表当时范围。

```sh
cargo test -p aero-embedding -- remote::tests
cargo test -p aero-app -- remote_
```

## 非 384 维接通与验收（2026-12-24）

客户端请求与响应、后台索引集合、提交与查询、缓存身份和设置已接通可配置维度；本地模型与 MCP 仍固定 384 维。旧配置缺少维度时默认 384；修改有效配置撤回上传许可，输入 0、4097、小数或空值不会覆盖已有配置。

回归覆盖 768 维请求 / 查询 / 重启 / 快照、768→1536 维后台重建与查询、错误维度和非有限 / 零向量、4096 维响应、缓存及 Workspace 授权隔离。原生浅色 / 深色窗口核对配置、非法输入、许可重置、1536 维重启恢复和返回本地；界面验收未启用语义搜索，HTTP 测试只向 loopback 发送合成文本，不上传个人笔记。

临时原生证据：[768 维配置](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-configured-768~5.png)、[零维错误](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-invalid-zero~6.png)、[深色越界错误](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-invalid-dark~7.png)、[1536 维撤回许可](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-configured-dark~8.png)、[重启恢复](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-restored~9.png)、[返回本地](file:///tmp/aero-ui/embedding-dimension/shots/view/dimension-return-local~10.png)。完整回归与门禁见 [M1 记录](qa/m1.md#非-384-维-embedding2026-12-24)；这些结果不代表商业服务商已完成连通性、质量或性能验收。

## 数据位置与结果边界

macOS 应用数据根目录是 `~/Library/Application Support/Aero/`：

- `models/<固定模型版本>/`：模型文件、校验清单与许可。
- `index/<workspace-id>/semantic/`：向量索引与 `metadata.sqlite`，和全文的 `fts/` 分开。
- `search.toml`：应用级下载许可、语义搜索与暂停偏好。

语义索引可在退出应用后删除重建；不要把 `search.toml` 或可编辑的 `demo-workspace/` 当缓存清掉。其他平台目录见 [方案 5.3](project_plan.md#53-索引与缓存放在应用数据目录)。

语义索引读取磁盘上的 Markdown 正文。保存、外部修改、删除及忽略规则变化会触发同步；未保存正文没有实时语义覆盖层。长块按预算切片并保留原块位置，结果按笔记路径和块去重；全文与语义在应用侧用 RRF 融合，语义回复迟到时保留用户当前选中的结果。

超过 2 MiB 的笔记、标题与标签总计超过 16 KiB、或片段数超过 8,192 的输入会被跳过或报告错误。只有标题 / 别名而没有正文的笔记不生成语义片段，仍可通过全文搜索查找。PDF 正文不进入索引。CLI 的 `search` 目前也只查全文。

## 开发验证

普通测试不需要下载语义模型；首次构建所需的 Cargo / ONNX Runtime 依赖需另行准备：

```sh
cargo test --locked -p aero-embedding
cargo test --locked -p aero-index semantic
cargo test --locked -p aero-app --bin aero semantic
cargo test --locked -p aero-app --bin aero search_view
```

真实模型测试默认 `ignore`。下列第一条会联网下载约 135 MB，测试目录必须在仓库的 `target/` 内；第二条复用该模型验证后台索引、查询、更新与退出，不能指向用户的正式模型缓存：

```sh
AERO_EMBEDDING_TEST_ROOT="$PWD/target/embedding-model-test" \
  cargo test --locked -p aero-embedding --test real_model download_and_rank_real_model -- --ignored --nocapture
AERO_EMBEDDING_TEST_ROOT="$PWD/target/embedding-model-test" \
  cargo test --locked -p aero-app --bin aero real_worker_indexes_queries_updates_and_stops_offline -- --ignored --nocapture
AERO_EMBEDDING_TEST_ROOT="$PWD/target/embedding-model-test" \
  cargo test --locked -p aero-app --test mcp_stdio semantic_search_with_installed_model_and_live_index -- --ignored
```

实现入口：[模型与下载](../crates/aero-embedding/src/lib.rs)、[后台服务](../crates/aero-app/src/semantic.rs)、[索引与融合](../crates/aero-index/src/semantic.rs)、[搜索视图](../crates/aero-app/src/search_view.rs)。
