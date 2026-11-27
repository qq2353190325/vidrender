# vidrender

把 HTML composition 渲染成 MP4 的 Rust 项目：后端无关的编排层 + 可替换抓帧内核 +
FFmpeg 编码。协议参照 HyperFrames，但不是它的移植；零 Node 运行时依赖。

## 给 agent 的硬规则

- **写、改或排查任何 HTML composition 之前，先读 [`.claude/skills/vidrender/SKILL.md`](.claude/skills/vidrender/SKILL.md)**。
  它是渲染契约和工作循环的唯一真源；不要凭 HyperFrames 或通用 HTML 经验猜契约。
- 本文件与 `CLAUDE.md` / `AGENTS.md` 内容保持一致；改动规则时两份一起改。
- 没有 `check` / `lint` / `snapshot` 命令。预览靠 `--frames` + `--encoder dir` 导出的
  PNG，检查靠看图和 `ffprobe`；没做过就不要说"渲染通过"。

## 前置条件

- 已构建的 `vidrender` 二进制（`cargo build --release`，产物在 `target/release/`）；
- FFmpeg 在 PATH；
- 默认后端：Windows/macOS 走系统 WebView（WebView2 / WKWebView），其他平台走 Chrome
  （headless-shell + CDP）；Chrome 自带包检测到随包浏览器时默认 Chrome。
  可用 `--backend chrome|webview` 显式指定。浏览器查找用 `VIDRENDER_BROWSER_PATH`，
  缓存目录 `~/.cache/vidrender/chrome/chrome-headless-shell/`，旧 HF 名称不再兼容。

## CLI 速查（以 `crates/vidrender-cli/src/main.rs` 为准）

```
vidrender render <input> [--output out.mp4] [--frames S-E] [--encoder pipe|dir]
                 [--backend webview|chrome] [--chrome-mode beginframe|screenshot]
                 [--jobs N] [--crf 18] [--width W --height H --fps F --duration D]
vidrender-http --port 8080 --max-concurrent 2      # POST /render, JSON body
vidrender-encode --width W --height H --fps F --input-format raw --audio bgm.mp3 --output out.mp4
```

`render` stdout 是 JSON envelope、stderr 是消息；退出码 0 成功 / 1 渲染失败 / 2 用法错误。
**`render` 没有 `--audio` 参数**：音频来自 composition 里的
`<audio>` / `<video data-has-audio="true">`；`--audio` 只属于独立的 `vidrender-encode`。

## 示例

- `examples/hello/` — 零依赖合成，手写 `.time()` 桩，适合冒烟；
- `examples/video/` — 本地视频按 fps 抽帧换 `<img>`；
- `examples/clip/` — `data-start`/`data-duration` 定时窗口与媒体局部时间；
- `examples/static/` — `data-static-start/end` 静态帧复用。

详细命令、契约与限制见 `README.md`（英文）/ `README.zh-CN.md`（中文）。
