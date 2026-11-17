# 架构

## 目标

用 Rust + 操作系统自带 WebView 复刻 HyperFrames 的渲染内核：

```
合成 HTML → 本地 HTTP → WebView 载入 → 逐帧 seek → 逐帧截图 → FFmpeg 编码 → MP4
```

上游把前半段交给 Puppeteer + Chrome。本项目把这块换成平台 WebView，其余保持不变。

## 关键事实：上游自己也不总是用 BeginFrame

| 平台 | 上游实际抓帧方式 |
| --- | --- |
| Linux（`chrome-headless-shell`） | `HeadlessExperimental.beginFrame` — 确定性合成器步进 |
| Linux（普通 Chrome） | 退化为 `Page.captureScreenshot` |
| **Windows** | **`Page.captureScreenshot`** |
| **macOS** | **`Page.captureScreenshot`** |

源码里写得很直白：`BeginFrame is Linux-only`（`packages/producer/src/services/renderOrchestrator.ts`），
`beginFrameCapture` 与 `screenshotCapture` 是两条并行路径，后者注释为
"Fallback for environments where BeginFrame is unavailable (macOS, Windows)"。

这条事实决定了可行性的量级：**在 Windows 上，我们要替代的不是那个高性能
BeginFrame 路径，而是截图路径本身。** WebView2 恰好提供同一套 CDP
（`CallDevToolsProtocolMethod`），因此 `Page.captureScreenshot` 可以直接照搬。

## 平台抓帧矩阵（本项目）

| 平台 | 后端 | 抓帧 API | 状态 |
| --- | --- | --- | --- |
| Windows | Chromium（M1 基线，`chrome-headless-shell` 152.0.7977.30） | CDP `Page.captureScreenshot` | ✅ 已验证：`examples/hello` → 90 帧 → MP4 |
| Windows | WebView2 | CDP `Page.captureScreenshot`（经 `CallDevToolsProtocolMethod`） | 下一步 |
| macOS | WKWebView | `takeSnapshot(with:completionHandler:)` | 未开始 |
| Linux | WebKitGTK | `webkit_web_view_get_snapshot` | 未开始 |

三者都需要「先 seek，再等这一帧画完，再抓」。这是本项目的核心难点，见下节。

## seek 契约

上游的合成约定：一个暂停的 GSAP 根时间线注册在 `window.__timelines`
（`packages/core/src/runtime/entry.ts` 保证该注册表在脚本执行期就存在）。宿主驱动
单帧的方式是：

```js
const tls = window.__timelines || {};
for (const key in tls) {
  const tl = tls[key];
  if (tl && typeof tl.time === "function") tl.time(t);
}
```

渲染器只依赖 `.time(t)` 这一个方法——GSAP 时间线、手写对象、其他运行时适配器都满足
它。`examples/hello` 用一个手写桩验证了这点。

## 每帧的时序（难点所在）

截图路径没有 BeginFrame 那样的「合成器步进」语义，必须自己保证「seek 已生效」。

```
1. eval(seekjs(t))          // 同步改 DOM
2. await 两帧 rAF            // 让样式/布局/动画真正落地
3. capture → PNG
4. PNG 交给编码器
```

第 2 步是正确性关键，也是性能上限：每帧一次 `requestAnimationFrame` 等待 + 一次
PNG 编码，1080p 大致 60–150 ms/帧。上游在 Windows 上同样受这个限制，所以不是本
项目引入的退化。

**已知风险**：WebView2 的 `CallDevToolsProtocolMethod` 是异步的，回调通过消息循环
派发，因此抓帧循环不能写成阻塞 for 循环，必须是事件循环里的状态机
（Seek → WaitPaint → CaptureRequested → Captured → Next）。这是 `hf-webview`
的主要复杂度。

## 确定性

上游硬性要求（`AGENTS.md`）：禁止 `Date.now()`、无种子 `Math.random()`、渲染期网络
请求。本项目同样：

- 帧时间戳由 `FramePlan` 一次算定，不在渲染中调整；
- 本地回环服务器替代 `file://`，同时避免外网依赖；
- 示例合成不加载 CDN 资源（注意：`registry/` 里的示例加载 jsdelivr 的 GSAP 和
  Google Fonts，直接渲染会引入网络不确定性——需要把运行时本地化）。

## 里程碑

顺序是有意的：**先证明宿主，再换引擎**。两个变量（宿主语言、浏览器运行时）不能同时改，
否则渲染结果不一致时无法归因。

1. **M0（已完成）** 帧计划、静态服务、FFmpeg 编码管道 + 单元测试。
2. **M1（已完成，2026-11-17）Chromium 后端** — 用 CDP 驱动 `chrome-headless-shell`
   （本机缓存 152.0.7977.30，与上游同一个版本），实现了 `Surface`：
   发现浏览器 → 启动进程 → 读 `DevToolsActivePort` → ws 握手 → 建 `Target` 会话 →
   载入（等 `loadEventFired` + `document.fonts.ready`）→ 逐帧 `seek` + `captureScreenshot`。
   `hf render examples\hello\index.html` 产出 90 帧、`out/main.mp4`
   （h264 / 1280×720 / 30fps / 90 帧 / 3.00s），两次渲染逐字节一致。
   这一阶段的产物是与上游同引擎的**基线**。
3. **M2 WebView2 后端** — 把同一个 `Surface` 换成系统 WebView2，与 M1 的输出
   逐帧比对；差异只能来自引擎，归因清晰。这一步才回答"能不能接系统 WebView"。
4. **M3 运行时本地化** — 把 GSAP / hyperframes-runtime 打进资产目录，让 `registry/`
   的示例脱离 CDN 离线渲染。
5. **M4 媒体** — `<video>` 逐帧定位、音频混流（上游在 BeginFrame 模式下都不支持
   `<video>`，截图模式可以）。
6. **M5 跨平台** — WKWebView / WebKitGTK 后端，用同一 trait 接入。

## 为什么 Chromium 在前

| | Chromium（M1） | WebView2（M2） |
| --- | --- | --- |
| CDP 能力 | 完整（`Page.*`、`Emulation.*`、`Target.*`、`HeadlessExperimental`） | 子集，取决于内嵌 Edge 支持的域 |
| 部署 | 真 headless，无需桌面会话（上游 Lambda / Cloud Run 靠这个） | 需要窗口 + 桌面会话 |
| 版本 | 可 pin，渲染可复现 | 随系统更新，不可复现 |
| 作为基线 | 与上游同引擎，可判定"完美代替" | 差异需对照基线才能解释 |

代价是 WebView2 那条路的验证要晚一步；但它在 `Surface` 之后，改动只落在
`open()` 的选择上。

## 明确不做

studio 编辑器 UI、registry 的 450+ 块、skills、云渲染。这些是产品层，不是渲染内核。

与 Node 版（`hyperframes-main`）的逐能力对照见 [PARITY.md](PARITY.md)：不只列"计划不做"的
产品层，也列出 Node 内核里尚未实现的能力（编译期、运行时注入、音频、视频、HDR、并行等）。
