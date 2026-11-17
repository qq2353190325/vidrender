# Rust 重构计划

> 本文是执行前的计划，不是已完成状态的描述。每个里程碑完成后回填验证结果。

## 1. 目标与边界

用 Rust 复刻 HyperFrames 的**渲染内核**：把 HTML/CSS/可 seek 的动画确定性地变成 MP4。

分两步走，顺序是刻意的：

| 阶段 | 引擎 | 目的 |
| --- | --- | --- |
| **M1** | Chromium（CDP 驱动 `chrome-headless-shell`） | 宿主换成 Rust，引擎与上游一致 → 得到可对比的基线 |
| **M2** | 系统 WebView2 | 引擎换成系统自带，与 M1 的输出逐帧比对 |

两个变量（宿主语言、浏览器运行时）不同时改，否则结果不一致时无法归因。

**明确不做**（产品层，不是渲染内核）：studio 编辑器、registry 的 450+ 块、skills、
TTS / whisper / HeyGen / 素材生成、云渲染、`preview`/`lint` 命令。

**保留（属渲染内核，不能去掉）**：页面内运行时（`core/src/runtime`，GSAP + `window.__hf`
seek 桥）。它是 JS 构建产物，Rust 侧只需注入与校验，不需要重写。

与 Node 版（`hyperframes-main`）的逐能力差异见 [PARITY.md](PARITY.md)：77 项能力簇中
当前 6 项已对齐、7 项部分对齐、52 项缺失、12 项属于明确不做的产品层。

## 2. 现状

| crate | 职责 | 状态 |
| --- | --- | --- |
| `hf-core` | 解析合成契约、算确定性帧计划 | ✅ 13 个测试 |
| `hf-server` | 回环静态服务（避开 `file://`） | ✅ 3 个测试 |
| `hf-encode` | PNG 帧流 → H.264 | ✅ 端到端验证过 |
| `hf-webview` | `Surface` trait；Chromium 后端（CDP 截图，M1）；WebView2 后端（feature，默认关） | ✅ Chromium 已验证 / ⚠️ WebView2 未验证 |
| `hf-cli` | `hf doctor/inspect/encode/render` | ✅ 全部可用 |

已验证的事实：

- `cargo build` 2.06s（默认 feature 不编译 `windows` crate）
- 缓存里已有上游同款 `chrome-headless-shell 152.0.7977.30`
- 该二进制可 `--headless --remote-debugging-port` 启动，`/json/version` 返回
  `Protocol-Version 1.3`，`DevToolsActivePort` 正确写出
- `hf render examples\hello\index.html` 产出 90 帧 PNG（1280×720）与
  `out/main.mp4`：h264 / 1280×720 / 30fps / 90 帧 / 3.00s
- 从启动进程到 `Browser.getVersion` 返回约 0.35s（含进程启动与 ws 握手）
- 两次独立渲染（各自新起浏览器进程）90/90 帧 SHA256 完全一致

## 3. 目标架构

```
hf-cli  ──► hf-core      合成契约、帧计划
   │    ──► hf-server    本地 HTTP
   │    ──► hf-encode    ffmpeg 管道
   └──► hf-webview   ──► Surface trait
                          ├── ChromiumSurface（M1，CDP over WebSocket）
                          └── WebView2Surface（M2，COM，feature 门控）
```

`Surface` 的四个方法不变，两个后端都只是实现：

```rust
fn load(&mut self, url: &str) -> Result<()>;       // 载入并等待可绘制
fn set_viewport(&mut self, w: u32, h: u32) -> Result<()>;
fn seek(&mut self, seconds: f64) -> Result<()>;    // 返回时该时间点的像素已就绪
fn capture_png(&mut self) -> Result<Vec<u8>>;
```

帧循环（`capture_frames`）、编码、帧校验全部在两个后端之上共享。

## 4. M1 详细设计

### 4.1 浏览器解析顺序（按你选的回退策略）

1. `HF_BROWSER_PATH` 环境变量（显式指定优先）
2. `~/.cache/hyperframes/chrome/chrome-headless-shell/win64-*/…/chrome-headless-shell.exe`
   —— 多版本时取版本号最大的
3. 系统 Chrome / Edge 的常见安装路径
4. 都没有 → 报错，并提示 `npx @puppeteer/browsers install chrome-headless-shell`

选中的路径与来源（cache / system / env）要打印出来，否则出问题时无法判断用的是哪个。

### 4.2 启动参数

```
--headless
--remote-debugging-port=0            # 让浏览器自己挑端口，避免冲突
--user-data-dir=<临时目录>            # 隔离，避免污染真实 profile
--no-first-run --no-default-browser-check
--hide-scrollbars
about:blank
```

**不确定**：是否需要 `--use-angle=swiftshader`（只有 WebGL/Canvas 合成才需要）；
`--disable-gpu` 我倾向**不加**（加了可能让依赖 GPU 的合成失真）。等真实报错再定。

### 4.3 端口发现

轮询 `<user-data-dir>/DevToolsActivePort`（两行：端口、ws 路径），超时 10s。
这个文件是浏览器自己写的，比解析 stderr 稳。拿到后拼 `ws://127.0.0.1:<port><path>`，
不额外发 HTTP 请求。

### 4.4 会话建立

```
Target.createTarget { url: "about:blank" }        → targetId
Target.attachToTarget { targetId, flatten: true } → sessionId
```

之后所有命令带 `sessionId`，响应按 `id` 匹配，事件消息一律跳过。

### 4.5 载入

`Page.enable` → `Page.navigate{url}` → 等 `Page.loadEventFired`。
**不确定且需处理**：`loadEventFired` 早于网络字体就绪，会导致首帧字号/布局抖动。
计划在载入后额外 `Runtime.evaluate` 等 `document.fonts.ready`。

### 4.6 视口

`Emulation.setDeviceMetricsOverride{ width, height, deviceScaleFactor: 1, mobile: false }`
—— `deviceScaleFactor: 1` 保证截图像素 = 合成声明尺寸。

### 4.7 每帧序列

```
1. Runtime.evaluate { expression: seek_script(t), awaitPromise: true }
2. Page.captureScreenshot { format: "png", captureBeyondViewport: false }
3. base64 解码 → 写 frame_NNNN.png
```

`awaitPromise` 是关键：`seek_script` 是个 promise，内部 seek 完再等两个
`requestAnimationFrame` 才 resolve，所以返回即代表该帧已绘制。不靠 sleep 猜。

### 4.8 清理

`Drop` 里关连接、kill 子进程、删临时 user-data-dir。异常路径也要走到。

### 4.9 改动清单

| 文件 | 改动 |
| --- | --- |
| `crates/hf-webview/Cargo.toml` | 新增 `serde_json`、`tungstenite` 依赖 |
| `crates/hf-webview/src/chromium.rs` | **新增**，约 350 行：浏览器发现、启动、ws、JSON-RPC、会话、四个 `Surface` 方法 |
| `crates/hf-webview/src/lib.rs` | 改 1 处：`Engine::Chromium` 分支从 `bail!` 换成 `chromium::ChromiumSurface::open(...)` |
| `crates/hf-cli/src/main.rs` | **不改**（已在传 `--engine`） |

顺带结果：现有 4 个 dead-code warning（`base64_decode` / `json_string` /
`extract_data_field` / `truncate`）会被 Chromium 后端用上，自然消失。

### 4.10 依赖版本（已查证，非记忆）

从 crates.io 源码包实读，不凭印象：

| 依赖 | 版本 | 已确认的事实 |
| --- | --- | --- |
| `tungstenite` | 0.30.0 | `pub fn connect<Req: IntoClientRequest>(request: Req) -> Result<(WebSocket<MaybeTlsStream<TcpStream>>, Response)>`；`default = ["handshake"]`，`connect` 默认可用，无需显式开 feature |
| `serde_json` | 1.0.154 | 用法稳定，风险低 |

`MaybeTlsStream` 在无 TLS feature 时仍是枚举（只有一个 `Plain` 变体），无需额外配置。

## 5. 验证方案

**单元测试**（不需要浏览器）：
- `DevToolsActivePort` 内容解析（正常两行 / 缺行 / 空文件）
- 浏览器候选排序（版本号比较，`152.0.7977.30` > `150.0.7871.124`）
- `seek_script` 生成（已有）

**端到端**：
```powershell
hf render examples\hello\index.html
```
断言：90 帧、`out/main.mp4` 存在、ffprobe 报 `h264 / 1280x720 / 30fps / nb_frames=90`。

**帧级**（已在 `render` 里内置）：
- 帧数 == 帧计划
- 无空帧
- 首帧 ≠ 末帧（证明动画真的在动）

### M1 实测结果（回填）

| 检查 | 实测 |
| --- | --- |
| 单元测试 | `cargo test --workspace`：47 passed（`hf-webview` 31 + `hf-core` 13 + `hf-server` 3），3 个真机测试另行 `--ignored` |
| 真机测试 | `cargo test -p hf-webview -- --ignored --nocapture`：3 passed（发现浏览器 / CDP 往返 / seek+截图） |
| 截图像素 = 声明尺寸 | 320×180 用例断言 PNG 的 `IHDR` 恰为 320×180，证明 `deviceScaleFactor: 1` 生效 |
| 端到端 | `hf render examples\hello\index.html` → 90 帧、`out/main.mp4` |
| ffprobe | `h264 / 1280x720 / 30fps / nb_frames=90 / duration=3.000` |
| 帧校验 | 无空帧；首帧 16334 B ≠ 末帧 26819 B；人工抽查第 1/45/90 帧，动画方向与进度条位置正确 |
| 确定性 | 重跑一次，90 帧逐字节相同 |

## 6. M2 预告

开 `--features webview2`，同一 `Surface` 契约换成 WebView2。
然后同一合成两遍渲染、逐帧比对，输出差异报告——差异只能来自引擎，归因清晰。

## 7. 风险与不确定项（诚实清单）

| 风险 | 影响 | 处理 |
| --- | --- | --- |
| ~~`tungstenite` API 与版本~~ | ~~编译失败~~ | ✅ 已查证 0.30.0 源码：`connect()` → `(WebSocket, Response)` |
| `loadEventFired` 早于字体就绪 | 首帧布局抖动 | ✅ 载入后额外等 `document.fonts.ready`；首帧布局正常 |
| 首帧可能空白 | MP4 开头黑帧 | ✅ `hello` 未复现；每帧第一次 seek 就是 t=0，未加额外预热 |
| WebGL/Canvas 合成在 headless-shell 下无输出 | 部分合成渲染失败 | ⚠️ 仍未验证（`hello` 不含 WebGL/Canvas）；需要时会加 `--use-angle=swiftshader` |
| CDP socket 没有读超时 | 浏览器挂死时 `call` 会一直阻塞 | 已知缺口。tungstenite 不支持安全的中途读超时（会破坏帧状态），留给 M2 的异步状态机 |
| 不支持的能力会静默出片 | 交付的是错误视频而不是报错 | 见 PARITY.md 的 P0 项：缺运行时 / 静止 / 空白必须变成硬失败（或显式 `--allow-static`） |
| 上游 0.9.57 的运行时（`hyperframes-runtime`）是构建产物 | registry 示例脱 CDN 后跑不了 | 属 M3，需要 bun 构建，不在 M1 范围 |

## 8. 执行顺序（每步可独立验证）

M1 五个步骤全部完成（2026-11-17），按顺序回填：

1. ✅ 依赖 + `DevToolsActivePort` 解析 + 浏览器发现（纯函数，带单元测试）
2. ✅ 启动进程 + ws 握手 + JSON-RPC 收发（真机 `Browser.getVersion` 通过）
3. ✅ `Target` 会话 + `Page.navigate` + 视口设置（事件队列保留 `loadEventFired`，避免丢事件）
4. ✅ `seek` + `capture_png`，接上 `Surface`（`Engine::Chromium` 不再 `bail!`）
5. ✅ 端到端跑 `examples/hello`，帧级校验，回填本文件

第 4 步之后对 §4.9 的偏离：`hf-cli` 确实一行未改；`hf-webview` 实际新增
`chromium.rs`（约 1094 行，含测试）并给 `Cargo.toml` 加了 `hf-server` 作为
dev-dependency（第 4 步的真机测试要一个本地页面）。`lib.rs` 里
`extract_data_field` / `json_string` 两个手写 helper 仍给 M2 的 `win32.rs` 用，
因此保留，默认构建里各有 1 条 dead-code 告警。

