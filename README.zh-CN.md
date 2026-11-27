# vidrender

> 语言：[中文](README.zh-CN.md) | [English](README.md)

把 HTML composition 渲染成 MP4：**两条截图路径（系统 WebView / Chrome headless-shell）
共用同一套编排层与编码器**。零运行时依赖、毫秒启动，面向个人开发者与 agent 本地集成。

协议参照 [HyperFrames](https://github.com/heygen-com/hyperframes)：它的渲染链路是
`Puppeteer 驱动 Chrome → 逐帧 seek → 截图 → FFmpeg 编码`。本项目保留这条链路的
形状，用 Rust 重写编排层（producer 层），并把抓帧做成两个可替换的内核。

> 状态：**M1a 小内核 + M1b WebView 内核 + M2 音频 + M5 Chrome 内核已跑通**。
> WebView2 与 headless-shell 两条路径都已端到端验证（H.264）；BGM 循环 mux 出带 aac
> 音轨 MP4；macOS WKWebView 分支已在 CI 编译通过，但尚未在真机运行验证。进度真源见 git log 与专项设计文档。

## 为什么可行

上游自己在 Windows 上就没用 `HeadlessExperimental.beginFrame`——那个协议只在
`chrome-headless-shell`（Linux）里存在，Windows/macOS 一直退回
`Page.captureScreenshot`。而 WebView2 通过 `CallDevToolsProtocolMethod` 暴露同一套
CDP，所以**系统 WebView + 截图抓帧并不是降级方案，它和上游在 Windows 上的现有行为
是同一条路径**。

## 结构（内核 + 编排层 + 两个壳，Cargo workspace）

后端无关的编排层（producer 层）是 `vidrender-common`；两个后端实现 `CaptureBackend`，
两个壳通过 `RenderOptions` + 后端工厂调用同一条管线：

```
   vidrender-cli              vidrender-http
   (CLI: vidrender)           (HTTP: POST /render)
            \                    /
             \                  /
              vidrender-common / producer 层
              (CaptureBackend / render / RenderOptions / 解析 / seek / 抽帧)
                        ↑              ↑
              vidrender-webview   vidrender-chrome
                        \              /
                         vidrender-core（纯编码）
```

| crate | 层 | 职责 |
| --- | --- | --- |
| `vidrender-core` | 小内核 | 帧字节 → FFmpeg → MP4，**无渲染依赖**；交付 `vidrender-encode`（stdin 帧、stderr JSON 进度） |
| `vidrender-common` | producer 编排层 | 后端无关：`CaptureBackend` trait、`render()`/`render_with()`、`RenderOptions`、composition 解析、seek 桥、视频抽帧、loopback 服务 |
| `vidrender-webview` | WebView 后端 | 系统 WebView 抓帧（Windows WebView2 / macOS WKWebView），`render_webview(RenderOptions)` |
| `vidrender-chrome` | Chrome 后端 | CDP 客户端 + headless-shell + beginFrame/截图后端，`render_chrome(RenderOptions, kind)` |
| `vidrender-cli` | CLI 壳 | 二进制 `vidrender`，`--backend webview\|chrome`（按平台默认） |
| `vidrender-http` | HTTP 壳 | 二进制 `vidrender-http`，`POST /render`，只走 Chrome 后端 |

## 下载预编译版（推荐）

不需要 Node.js，也不需要 Rust 工具链：从
[GitHub Releases](https://github.com/qq2353190325/vidrender/releases) 下载。Windows x64：
`vidrender.exe`（CLI：HTML → MP4）和 `vidrender-http.exe`（HTTP 服务：`POST /render`）。
macOS（实验性，CI 编译通过但未在真机运行）：`vidrender-macos-aarch64` /
`vidrender-macos-x86_64` 和 `vidrender-http-macos-aarch64` / `vidrender-http-macos-x86_64`。
下载后放到任意目录即可运行（下面是 Windows 示例）：

```bash
vidrender.exe render path/to/index.html --output out/hello.mp4
```

本机依赖：FFmpeg（需在 PATH）。发布包分两种：

- **标准包**（上面的裸二进制）：不带浏览器。CLI 在 Windows/macOS 默认系统 WebView
  （Linux 默认 Chrome），可用 `--backend chrome` 切换。
- **Chrome 自带包**（`vidrender-*-chrome.zip`）：同一个 CLI，`bin/` 里放了完整的
  `chrome-headless-shell` 构建。检测到随包浏览器时默认走 Chrome，仍可用 `--backend webview`
  切回；`bin/` 不要拆散，Chrome 依赖同目录的 ICU/数据文件。

Chrome 后端查找浏览器的顺序：`VIDRENDER_BROWSER_PATH` → 随包浏览器 →
`~/.cache/vidrender/chrome/chrome-headless-shell/<版本>/` → 系统 Chrome/Edge
（Windows 安装位置、macOS Applications、Linux PATH）。都找不到时会先打印提示，再用
`npx` 下载固定版本（首次需要 Node 和网络）。系统浏览器版本不受固定，渲染结果可能与
固定版本有差异。macOS 二进制是实验性的：由
[CI](https://github.com/qq2353190325/vidrender/actions/runs/45871328092) 编译产出，
但从未在 Mac 上运行验证。Linux 请从源码编译，方式见下方"快速开始"。

## 快速开始

```bash
cargo build --release
cargo test --workspace

# 渲染一个 composition（自动读 data-width/height/duration；默认按平台选后端）
vidrender render examples/hello/index.html --output out/hello.mp4

# 只渲第 0~29 帧（调试用，帧号区间含端点）
vidrender render examples/hello/index.html --frames 0-29 --output out/part.mp4

# 显式选后端与 Chrome 内部模式
vidrender render examples/hello/index.html --backend chrome --chrome-mode beginframe

# HTTP 渲染服务（只走 Chrome；Windows 自动 fallback 到 CDP 截图）
vidrender-http --port 8080 --max-concurrent 2
curl -X POST http://127.0.0.1:8080/render -H 'Content-Type: application/json' \
  -d '{"input":"/abs/path/to/composition/index.html","frames":"0-29"}'

# 先落盘 PNG 再编码（A/B 对比用；pipe 为零帧文件默认路径）
vidrender render examples/hello/index.html --encoder dir --output out/dir.mp4

# 带 BGM：`render` 没有 --audio；把音轨写进 composition，由宿主离线混流并循环填满全片
#   <audio src="assets/bgm.mp3" data-start="0" data-end="10" loop></audio>
vidrender render examples/hello/index.html --output out/with-audio.mp4

# 小内核独立使用：外部程序生成 BGRA 帧写到 stdin
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw --output out/raw.mp4

# 小内核也支持音频（只有 encode 有 --audio）
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw \
  --audio path/to/bgm.mp3 --output out/with-audio.mp4
```

## AI agent 集成

仓库自带 `CLAUDE.md` / `AGENTS.md` 与 `.claude/skills/vidrender/SKILL.md`：Claude Code、Codex CLI
等工具打开本仓库即自动加载规则，写或改 composition 前会先读 skill，无需
`npx skills add` 或额外安装。skill 是渲染契约与工作循环的真源，本文只保留命令与
架构说明。验收可直接用 `examples/hello`：从零重写它并渲染出 3 秒 1280×720 MP4。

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

## 并行渲染（M4）

整片渲染（不带 `--frames`）默认启用进程级并行，把帧段分给多个 worker 子进程，
各自渲染后无损拼接（`-c copy`）：

```bash
vidrender render input.html --jobs 4      # 显式 4 worker（上限 8）
vidrender render input.html --jobs 1      # 禁用并行
vidrender render input.html               # 自动（0，默认）
```

- 自动 jobs = `min(floor(逻辑核/6), floor(总帧/250), 6)`，下限 1；日志会打印
  `parallel: N workers (bound by cpu|frames)`。
- **每段至少 250 帧**（实测 150 帧/worker 无收益）——显式 `--jobs 8` 在短片上也会被
  压到 1–2 worker，避免开多进程反而更慢。
- **只对长片有效**：实测 1350 帧加速 1.90×；600 帧以下因每段启动开销收益被吃掉。
- 带 `--audio` 时各段静音、最后一次性 mux，避免音轨重复/拼接杂音。
- 带 `--frames` 时自动禁用并行（该参数本身就是切段用的）。
- HTTP 壳不加并行（请求级并发已由 `RenderGate` 处理）。

## 截图格式与性能

截图**默认 JPEG（q80）**——1920×1080 下 PNG 编码约 362ms/帧，JPEG 约 60ms/帧，
默认 JPEG 让 1350 帧合成从 ~10 分钟降到 ~90 秒。ffmpeg 侧显式 `-vcodec mjpeg`
（`image2pipe` 自动探测无法识别极小的纯色 JPEG，会导致 BrokenPipe）。

- `VIDRENDER_SHOT_FORMAT=png` → 切回无损 PNG（HDR/alpha/画质敏感场景）
- `VIDRENDER_PROFILE=1` → 打印各阶段耗时（seek / screenshot / encode 等），用于性能诊断

JPEG 有损（实测相对 PNG 的 PSNR ~41.7dB）；golden 帧基准按 JPEG 生成。

## 与 HyperFrames 的区别

协议层兼容（`window.__timelines`、逐帧 seek、抽帧换图、`data-*` 计时），但不是它的移植：
只重写编排层，页面内动画 seek 仍是 JS。关键差异：

| 维度 | HyperFrames | vidrender |
| --- | --- | --- |
| 渲染内核 | Puppeteer 驱动 Chrome + FFmpeg | Rust 编排层 + 系统 WebView2/WKWebView 或 headless Chrome（CDP）+ FFmpeg |
| 运行时依赖 | Node.js 22+、`npx hyperframes` | WebView 路径无 Node；二进制 + FFmpeg。Chrome 路径需自备浏览器（自带包或系统安装），只有首次自动下载才用到 `npx` |
| 定时元素 | 必须有 `class="clip"` | 只按 `data-start` + `data-duration` 识别，不要求 class |
| 根元数据 | 根元素 `data-duration`，默认 1920×1080 | 根元素 `data-width/height/duration`，也接受 `<html data-resolution>` + `data-composition-duration`；缺省 1080×1920 竖屏，宽高须偶数，fps 只能 CLI（默认 30） |
| 时间线 | 一个暂停的 GSAP root timeline 注册到 `window.__timelines` | 同一约定：`window.__timelines` 每个条目提供 `.time(t)`，GSAP 或手写桩都可；渲染器对所有条目调用 |
| 音频 | CLI / `media-use` 决定素材与混流 | 从 HTML 的 `<audio>` / `<video data-has-audio="true">` 的 `data-*` 解析后 FFmpeg 离线混流；`render` 无 `--audio`，只有 `vidrender-encode` 有 |
| 自检闭环 | `init/lint/check/snapshot/preview/render` 等完整 CLI | 只有 `render`、HTTP 壳、encode；用 `--frames S-E --encoder dir` 导 PNG 看图代替，没有 lint/check/snapshot |
| 生态 | ~450 registry blocks、Studio、cloud/lambda、9 个可安装 skill | 均无；只有 `examples/{hello,video,clip,static}` 和仓库内 `.claude/skills/vidrender/SKILL.md`（打开仓库自动加载，不需 `npx skills add`） |
| 并行 | 无同形态内置并行 | M4 进程级并行，`--jobs` 控制；每段至少 250 帧，短片自动降为单 worker |
| 截图 | 由 CLI 管理 | 默认 JPEG q80，`VIDRENDER_SHOT_FORMAT=png` 切无损 |

已实现细节：Chrome 后端自带 CDP 客户端与 beginFrame 后端，复用同一份 seek 桥与编码管线
（Windows 实测走 CDP 截图回退，h264/1280×720/3 帧，~0.7s）；BGM 循环 mux（M2，
单 ffmpeg 双输入 + 循环填充）；视频渲染前抽帧成 PNG，页面里换隐藏 `<img>` 兄弟逐帧换图，
不逐帧 seek `<video>`（见 `examples/video` / `examples/clip`）；`.clip` 定时窗口与媒体局部时间
（`data-media-start`/`data-playback-rate`，见 `examples/clip`）；显式静态区间复用
（`data-static-start`/`data-static-end`，见 `examples/static`）；黄金帧回归（PNG 基准 +
逐像素 diff，`cargo test -p vidrender-webview --test golden_frames`；首次生成基准用
`VIDRENDER_UPDATE_GOLDEN=1`，基准只覆盖 Windows/WebView2）。

已知偏离与未做：Windows WebView2 CDP 只产出 PNG，走小内核 `image2pipe` 路径，
**不是**主架构设想的「原始 BGRA 直输」（那是 macOS takeSnapshot 专属）；
macOS capture 分支修正 `tao` trait 导入路径和 `SystemWebViewBackend::new` 返回类型后已在 CI
编译通过，但尚未在真机运行验证；音频第三/四层（data-automation、
FX/真峰）、registry/Studio/cloud、Linux beginFrame 真机验证、并发密度基准、长片稳定性、
分布式/容器化均未做。
