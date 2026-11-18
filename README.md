# hyperframes-rs

HyperFrames 渲染内核的 Rust 实现：**两条截图路径（系统 WebView / Chrome headless-shell）
共用同一套编排层与编码器**。

上游 [hyperframes](https://github.com/heygen-com/hyperframes) 的渲染链路是
`Puppeteer 驱动 Chrome → 逐帧 seek → 截图 → FFmpeg 编码`。本项目保留这条链路的
形状，用 Rust 重写编排层，并把抓帧做成两个可替换的内核。

> 状态：**M1a 小内核 + M1b WebView 内核 + M2 音频 + M5 Chrome 内核已跑通**。
> WebView2 与 headless-shell 两条路径都已端到端验证（H.264）；BGM 循环 mux 出带 aac
> 音轨 MP4；macOS WKWebView 分支已写但未在本机验证。进度真源见工作区根 `全架构.MD` §10。

## 为什么可行

上游自己在 Windows 上就没用 `HeadlessExperimental.beginFrame`——那个协议只在
`chrome-headless-shell`（Linux）里存在，Windows/macOS 一直退回
`Page.captureScreenshot`。而 WebView2 通过 `CallDevToolsProtocolMethod` 暴露同一套
CDP，所以**系统 WebView + 截图抓帧并不是降级方案，它和上游在 Windows 上的现有行为
是同一条路径**。

## 结构（三个内核平级 + 一个共享库，Cargo workspace）

三个内核都站在 `vidrender-core` 上；后端无关的编排层抽到 `vidrender-common`：

```
        vidrender-core（纯编码，零渲染依赖）
                    ↑
    vidrender-common（CaptureBackend trait / render 管线 / composition 解析 /
                      seek 桥 / 视频抽帧 / loopback 服务）
            ↑                              ↑
   vidrender（WebView）           vidrender-server（Chrome）
```

| crate | 层 | 职责 |
| --- | --- | --- |
| `vidrender-core` | 小内核 | 帧字节 → FFmpeg → MP4，**无渲染依赖**；交付 `vidrender-encode`（stdin 帧、stderr JSON 进度） |
| `vidrender-common` | 共享库 | 后端无关的编排层：`CaptureBackend` trait、`render()` 管线（后端由调用方注入）、composition 解析、seek 桥、视频抽帧、loopback 服务（含 Range 206） |
| `vidrender` | WebView 内核 | 系统 WebView 抓帧（Windows WebView2 / macOS WKWebView）；交付独立 CLI `vid` |
| `vidrender-server` | Chrome 内核 | CDP 客户端 + headless-shell 获取 + beginFrame/截图后端 + HTTP `POST /render` 服务 |

## 快速开始

```bash
cargo build --release
cargo test --workspace

# 渲染一个 composition（自动读 data-width/height/duration）
vid render examples/hello/index.html --output out/hello.mp4

# 只渲第 0~29 帧（调试用，帧号区间含端点）
vid render examples/hello/index.html --frames 0-29 --output out/part.mp4

# 服务器内核（Chrome 截图）：HTTP 渲染服务
# Windows 自动 fallback 到 CDP 截图；Linux 走 beginFrame
vidrender-server --port 8080 --max-concurrent 2
curl -X POST http://127.0.0.1:8080/render -H 'Content-Type: application/json' \
  -d '{"input":"/abs/path/to/composition/index.html","frames":"0-29"}'

# 先落盘 PNG 再编码（A/B 对比用；pipe 为零帧文件默认路径）
vid render examples/hello/index.html --encoder dir --output out/dir.mp4

# 带 BGM：音轨循环填满全片（短 BGM 自动 loop）；--no-loop 则播完静音
vid render examples/hello/index.html --audio path/to/bgm.wav --output out/with-audio.mp4

# 小内核独立使用：外部程序生成 BGRA 帧写到 stdin
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw --output out/raw.mp4

# 小内核也支持音频
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw \
  --audio path/to/bgm.mp3 --output out/with-audio.mp4
```

## 合成契约

渲染器只依赖两点：

1. **元数据**在根元素上：

   ```html
   <div data-composition-id="main" data-start="0"
        data-duration="3" data-width="1280" data-height="720"></div>
   ```

2. **动画**挂在 `window.__timelines`，宿主对每个条目调用 `.time(t)` 后，DOM 必须
   已经是第 t 秒的完整状态（上游用暂停的 GSAP 时间线实现这一点）。

`examples/hello` 是一个零依赖的合成：它用一个手写的 `.time()` 桩代替 GSAP，
因此不需要 CDN、不需要打包运行时，可以直接用于冒烟测试。

## 构建说明

本机到 GitHub 约 40 KB/s、crates.io 会断流，所以仓库内 `.cargo/config.toml`
把依赖源指向了 rsproxy 镜像（实测 ~500 KB/s）。换到网络正常的机器上可以删掉。

## 与上游的差距

当前还**没有**：并行 WebView 池 / 增量重渲（M4）、Linux beginFrame 真机验证 /
并发密度基准（M5 剩余）；以及 registry 块、studio 编辑器等产品层能力。
**Chrome 内核已实现**：`vidrender-server` 自带 CDP 客户端与 beginFrame 后端，复用
同一份 seek 桥与编码管线；Windows 实测走 CDP 截图回退（h264/1280×720/3 帧，~0.7s）。
**已有**：BGM 音频 mux（M2，单 ffmpeg 双输入 + 循环填充，见 `--audio`）；
视频逐帧渲染按上游 render 模式处理：渲染前 FFmpeg 抽帧为 PNG，页面里换成隐藏
`<img>` 兄弟逐帧换图，不逐帧 seek `<video>`（见 `examples/video` / `examples/clip`）；
`.clip` 窗口可见性与媒体局部时间（`data-media-start`/`data-playback-rate`，见 `examples/clip`）；
显式静态区间复用（`data-static-start`/`data-static-end`，见 `examples/static`）；
黄金帧回归（PNG 基准 + 逐像素 diff，`cargo test -p vidrender --test golden_frames`；
首次生成基准用 `VIDRENDER_UPDATE_GOLDEN=1`，基准只覆盖 Windows/WebView2）。

已知偏离：Windows 的 WebView2 CDP 只产出 PNG，走小内核 `image2pipe` 路径，
**不是**主架构 §1 设想的「原始 BGRA 直输」（那是 macOS takeSnapshot 专属）。
macOS capture 分支已写好但未在本机编译/运行验证。
