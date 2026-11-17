# hyperframes-rs

HyperFrames 渲染内核的 Rust 实现：**用系统 WebView 取代下载来的 Chromium**。

上游 [hyperframes](https://github.com/heygen-com/hyperframes) 的渲染链路是
`Puppeteer 驱动 Chrome → 逐帧 seek → 截图 → FFmpeg 编码`。本项目保留这条链路的
形状，把前两段换成 Rust + 操作系统自带的 WebView。

> 状态：**M1a 小内核 + M1b 大内核 + M2 音频已跑通**。系统 WebView2（Windows）
> 逐帧渲染 + FFmpeg 编码已端到端验证（90 帧 → H.264），BGM 循环 mux 出带 aac 音轨 MP4；
> macOS WKWebView 分支已写但未在本机验证。路线图已把音频提前为 M2（见工作区根 `全架构.MD`）。

## 为什么可行

上游自己在 Windows 上就没用 `HeadlessExperimental.beginFrame`——那个协议只在
`chrome-headless-shell`（Linux）里存在，Windows/macOS 一直退回
`Page.captureScreenshot`。而 WebView2 通过 `CallDevToolsProtocolMethod` 暴露同一套
CDP，所以**系统 WebView + 截图抓帧并不是降级方案，它和上游在 Windows 上的现有行为
是同一条路径**。

## 结构（三层内核，Cargo workspace）

按主架构 `全架构.MD` §2 组织，依赖严格单向（`vidrender → vidrender-core`）：

| crate | 层 | 职责 |
| --- | --- | --- |
| `vidrender-core` | 小内核 | 帧字节 → FFmpeg → MP4，**无渲染依赖**；交付 `vidrender-encode`（stdin 帧、stderr JSON 进度） |
| `vidrender` | 大内核 | 系统 WebView 逐帧 seek + 截图 → 交给小内核编码；交付独立 CLI `vid` |
| `hf-core` | 复用 | 解析合成契约，算出确定性帧计划（大内核据此确定画布/时长/帧数） |
| `hf-server` | 复用 | 回环静态服务器，让合成走 `http://` 而不是 `file://` |
| `hf-encode` | 遗留 | 早期编码实现，已被 `vidrender-core` 取代 |
| `hf-webview` | 遗留 | 早期 Chromium 抓帧后端（`webview2` feature 有编译错误，未启用） |

## 快速开始

```bash
cargo build --release
cargo test --workspace

# 渲染一个 composition（自动读 data-width/height/duration）
vid render examples/hello/index.html --output out/hello.mp4

# 只渲第 0~29 帧（调试用，帧号区间含端点）
vid render examples/hello/index.html --frames 0-29 --output out/part.mp4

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

当前还**没有**：黄金帧回归、静态帧复用、并行池（M3/M4）、chrome 后端（M5）；
以及 `<video>` 逐帧定位、registry 块、studio 编辑器等产品层能力。
**已有**：BGM 音频 mux（M2，单 ffmpeg 双输入 + 循环填充，见 `--audio`）。

已知偏离：Windows 的 WebView2 CDP 只产出 PNG，走小内核 `image2pipe` 路径，
**不是**主架构 §1 设想的「原始 BGRA 直输」（那是 macOS takeSnapshot 专属）。
macOS capture 分支已写好但未在本机编译/运行验证。
