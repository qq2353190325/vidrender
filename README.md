# hyperframes-rs

HyperFrames 渲染内核的 Rust 实现：**用系统 WebView 取代下载来的 Chromium**。

上游 [hyperframes](https://github.com/heygen-com/hyperframes) 的渲染链路是
`Puppeteer 驱动 Chrome → 逐帧 seek → 截图 → FFmpeg 编码`。本项目保留这条链路的
形状，把前两段换成 Rust + 操作系统自带的 WebView。

> 状态：**v0.1，渲染内核骨架**。帧计划、静态服务、FFmpeg 编码已经可用并通过测试；
> WebView2 抓帧后端是下一个里程碑（见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)）。

## 为什么可行

上游自己在 Windows 上就没用 `HeadlessExperimental.beginFrame`——那个协议只在
`chrome-headless-shell`（Linux）里存在，Windows/macOS 一直退回
`Page.captureScreenshot`。而 WebView2 通过 `CallDevToolsProtocolMethod` 暴露同一套
CDP，所以**系统 WebView + 截图抓帧并不是降级方案，它和上游在 Windows 上的现有行为
是同一条路径**。

## 结构

| crate | 职责 |
| --- | --- |
| `hf-core` | 解析合成契约（`data-composition-id/duration/width/height`），算出确定性帧计划 |
| `hf-server` | 极小的回环静态服务器，让合成走 `http://` 而不是 `file://` |
| `hf-encode` | 把 PNG 帧流式喂给 FFmpeg，输出 H.264 |
| `hf-cli` | `hf` 可执行文件 |
| `hf-webview` | （下一步）WebView2 抓帧后端 |

## 快速开始

```bash
cargo build --release
cargo test

# 看看这台机器能渲染什么
hf doctor

# 解析合成，打印帧计划
hf inspect examples/hello/index.html

# 已有 PNG 序列 → H.264
hf encode --frames out/frames --out out/hello.mp4 --fps 30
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

按 `docs/ARCHITECTURE.md` 的路线图，当前还**没有**：视频/音频合成、CSS 之外的
运行时（GSAP 之外的适配器）、预览、lint、registry 块、studio 编辑器。
这一版只解决一件事：**证明「Rust + 系统 WebView」能跑通逐帧渲染**。
