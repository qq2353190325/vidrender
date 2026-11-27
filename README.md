# vidrender

> Language: [English](README.md) | [中文](README.zh-CN.md)

Render HTML compositions to MP4: **two capture paths (system WebView / Chrome headless-shell)
share one orchestration layer and encoder**. No Node.js runtime, millisecond startup, built for
individual developers and local agent integration.

[See a 10-second rendered demo](examples/clip/sample.mp4) · [Jump to Quick Start](#quick-start)

A common way to turn HTML animation into video is to capture frames along a timeline and let an
encoder assemble them. vidrender implements the orchestration layer (producer layer) in Rust and
splits capture into two swappable kernels: system WebView (WebView2 / WKWebView) and Chrome
headless-shell; encoding is handled uniformly by FFmpeg. HyperFrames is a mature tool in the
same space, and vidrender keeps interoperable page conventions so existing HTML assets can be
reused.

> Status: **M1a small kernel + M1b WebView kernel + M2 audio + M5 Chrome kernel are working**.
> Both WebView2 and headless-shell paths are verified end to end (H.264); looped BGM muxes into
> an MP4 with an aac track; the macOS WKWebView branch builds in CI but has not been run on
> real macOS hardware yet.
> The source of truth for progress is git log and the design docs.

## Who is it for

- Individual developers who need reproducible HTML-to-video output without a Node.js stack or a cloud render service.
- Local agents that need to render video on the host with a single binary and a JSON/stdio contract.
- Anyone who wants system WebView capture instead of shipping a browser with their tool.

## Download prebuilt binaries (recommended)

No Node.js and no Rust toolchain needed: download from
[GitHub Releases](https://github.com/qq2353190325/vidrender/releases). Windows x64:
`vidrender.exe` (CLI: HTML -> MP4) and `vidrender-http.exe` (HTTP service: `POST /render`).
macOS (experimental, built in CI but not run on real hardware): `vidrender-macos-aarch64` /
`vidrender-macos-x86_64` and `vidrender-http-macos-aarch64` / `vidrender-http-macos-x86_64`.
Put them in any directory and run (Windows example):

```bash
vidrender.exe render path/to/index.html --output out/hello.mp4
```

Local requirements: FFmpeg on PATH. Two release shapes:

- **Standard** (the bare binaries above): no browser bundled. The CLI defaults to the system
  WebView on Windows/macOS (Chrome on Linux) and can switch with `--backend chrome`.
- **Chrome-bundled zip** (`vidrender-*-chrome.zip`): the same CLI plus a `chrome-headless-shell`
  under `bin/`. When that browser is detected, the CLI defaults to Chrome; `--backend webview`
  still switches back. Keep `bin/` intact — Chrome needs its sibling ICU/data files.

Browser lookup for the Chrome backend: `VIDRENDER_BROWSER_PATH`, a browser bundled beside the
executable, `~/.cache/vidrender/chrome/chrome-headless-shell/<version>/`, then a system
Chrome/Edge (Windows install locations, macOS Applications, Linux PATH). If none is found,
the CLI prints a hint and then downloads the pinned build with `npx` (first run needs Node and
network). System browsers are unpinned and may render differently from the pinned build.
The macOS binaries are experimental: compiled by
[CI](https://github.com/qq2353190325/vidrender/actions/runs/45871328092) but never run on a
Mac. For Linux, build from source (see Quick Start below).

## Quick Start

```bash
cargo build --release
cargo test --workspace

# Render a composition (reads data-width/height/duration; backend chosen by platform)
vidrender render examples/hello/index.html --output out/hello.mp4

# Render only frames 0 to 29 (debugging; range is inclusive)
vidrender render examples/hello/index.html --frames 0-29 --output out/part.mp4

# Choose the backend and Chrome capture mode explicitly
vidrender render examples/hello/index.html --backend chrome --chrome-mode beginframe

# HTTP render service (Chrome only; falls back to CDP screenshots on Windows)
vidrender-http --port 8080 --max-concurrent 2
curl -X POST http://127.0.0.1:8080/render -H 'Content-Type: application/json' \
  -d '{"input":"/abs/path/to/composition/index.html","frames":"0-29"}'

# Write PNGs before encoding (A/B comparison; pipe leaves no frame files)
vidrender render examples/hello/index.html --encoder dir --output out/dir.mp4

# BGM: `render` has no --audio flag; put the track in the composition and let the
# host mix it offline, looping to fill the film:
#   <audio src="assets/bgm.mp3" data-start="0" data-end="10" loop></audio>
vidrender render examples/hello/index.html --output out/with-audio.mp4

# Small kernel standalone: external producers write BGRA frames to stdin
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw --output out/raw.mp4

# The small kernel also supports audio (only encode has --audio)
vidrender-encode --width 1280 --height 720 --fps 30 --input-format raw \
  --audio path/to/bgm.mp3 --output out/with-audio.mp4
```

## Why it works

`HeadlessExperimental.beginFrame` only exists in `chrome-headless-shell` (Linux); on
Windows/macOS the common approach is `Page.captureScreenshot`. WebView2 exposes the same CDP
surface via `CallDevToolsProtocolMethod`, so **system WebView plus screenshot capture follows
the same technical route as desktop Chrome, not a degraded path**.

## Structure (kernel + orchestration layer + two shells, Cargo workspace)

The backend-agnostic producer layer is `vidrender-common`; the two backends implement
`CaptureBackend`, and the two shells call the same pipeline via `RenderOptions` and a backend
factory:

```
   vidrender-cli              vidrender-http
   (CLI: vidrender)           (HTTP: POST /render)
            \                    /
             \                  /
              vidrender-common / producer layer
              (CaptureBackend / render / RenderOptions / parsing / seek / frame extraction)
                        ↑              ↑
              vidrender-webview   vidrender-chrome
                        \              /
                         vidrender-core (encoding only)
```

| crate | layer | responsibility |
| --- | --- | --- |
| `vidrender-core` | small kernel | frame bytes -> FFmpeg -> MP4, **no rendering dependencies**; ships `vidrender-encode` (frames on stdin, JSON progress on stderr) |
| `vidrender-common` | producer layer | backend-independent: `CaptureBackend` trait, `render()`/`render_with()`, `RenderOptions`, composition parsing, seek bridge, video frame extraction, loopback server |
| `vidrender-webview` | WebView backend | system WebView capture (WebView2 on Windows / WKWebView on macOS), `render_webview(RenderOptions)` |
| `vidrender-chrome` | Chrome backend | CDP client + headless-shell + beginFrame/screenshot backends, `render_chrome(RenderOptions, kind)` |
| `vidrender-cli` | CLI shell | binary `vidrender`, `--backend webview\|chrome` (platform default) |
| `vidrender-http` | HTTP shell | binary `vidrender-http`, `POST /render`, Chrome backend only |

## AI agent integration

The repo ships `CLAUDE.md` / `AGENTS.md` and `.claude/skills/vidrender/SKILL.md`: Claude Code,
Codex CLI and other tools load these automatically when the repo is opened, and read the skill
before writing or editing a composition. No `npx skills add` or extra install is needed.
The skill is the source of truth for the contract and the work loop; this document keeps only
commands and architecture. A quick acceptance test: rewrite `examples/hello` from scratch and
render a 3-second 1280x720 MP4.

## Composition contract

The renderer depends on only two things:

1. **Metadata** on the root element:

   ```html
   <div data-composition-id="main" data-start="0"
        data-duration="3" data-width="1280" data-height="720"></div>
   ```

2. **Animation** on `window.__timelines`: after the host calls `.time(t)` on every entry,
   the DOM must be in the complete state for second t (a common implementation is a paused
   GSAP timeline).

`examples/hello` is a zero-dependency composition: a hand-written `.time()` stub replaces GSAP,
so no CDN or bundled runtime is needed and it works as a smoke test.

## Build notes

This machine reaches GitHub at about 40 KB/s and crates.io keeps dropping connections, so
`.cargo/config.toml` points dependency sources at the rsproxy mirror (~500 KB/s measured here).
Delete it on a machine with normal connectivity.

## Parallel rendering (M4)

Whole-film renders (without `--frames`) enable process-level parallelism by default: frame
ranges go to worker subprocesses, each renders its segment, then the pieces are concatenated
losslessly (`-c copy`):

```bash
vidrender render input.html --jobs 4      # 4 workers explicitly (max 8)
vidrender render input.html --jobs 1      # disable parallelism
vidrender render input.html               # automatic (0, default)
```

- Automatic jobs = `min(floor(logical_cpus/6), floor(total_frames/250), 6)`, minimum 1;
  the log prints `parallel: N workers (bound by cpu|frames)`.
- **At least 250 frames per segment** (150 frames/worker showed no benefit in testing) —
  even an explicit `--jobs 8` is reduced to 1–2 workers on short films.
- **Only useful for long films**: 1350 frames measured 1.90x faster; below 600 frames the
  per-process startup cost eats the gain.
- With `--audio`, segments render silently and audio is muxed once at the end, avoiding
  duplicated tracks and splice noise.
- `--frames` disables parallelism automatically (the flag already selects a segment).
- The HTTP shell does not parallelize (request-level concurrency is handled by `RenderGate`).

## Screenshot format and performance

Screenshots default to **JPEG (q80)**: at 1920x1080, PNG encoding takes about 362 ms/frame
versus about 60 ms/frame for JPEG, reducing a 1350-frame composition from ~10 minutes to
~90 seconds. ffmpeg is given an explicit `-vcodec mjpeg` (`image2pipe` auto-detection cannot
recognize tiny solid-color JPEGs and causes BrokenPipe).

- `VIDRENDER_SHOT_FORMAT=png` -> lossless PNG (HDR/alpha/quality-sensitive work)
- `VIDRENDER_PROFILE=1` -> print per-stage timings (seek / screenshot / encode) for diagnostics

JPEG is lossy (PSNR ~41.7 dB against PNG in testing); golden-frame baselines are generated
with JPEG.

## Differences from HyperFrames

HyperFrames is a mature tool in the same space and vidrender keeps interoperable page
conventions. The table below lists only objective differences, not judgments; in both tools
in-page animation seeking is still done by JS.

| Dimension | HyperFrames | vidrender |
| --- | --- | --- |
| Render kernel | Puppeteer-driven Chrome + FFmpeg | Rust orchestration + system WebView2/WKWebView or headless Chrome (CDP) + FFmpeg |
| Runtime dependencies | Node.js ecosystem (`npx hyperframes`) | No Node on the WebView path; prebuilt binary + FFmpeg. Chrome path needs a browser (bundled zip or system install); only the automatic first download uses `npx` |
| Timed elements | requires `class="clip"` | identified only by `data-start` + `data-duration`; no class needed |
| Root metadata | `data-duration` on the root, 1920x1080 default | root `data-width/height/duration`, also accepts `<html data-resolution>` + `data-composition-duration`; default 1080x1920 portrait, even dimensions required, fps only via CLI (default 30) |
| Timeline | one paused GSAP root timeline registered on `window.__timelines` | each `window.__timelines` entry provides `.time(t)`, GSAP or a hand-written stub; the renderer calls every entry |
| Audio | CLI / `media-use` chooses media and mixing | parsed from HTML `<audio>` / `<video data-has-audio="true">` `data-*` and mixed offline by FFmpeg; `render` has no `--audio`, only `vidrender-encode` does |
| Tooling | full CLI with `init/lint/check/snapshot/preview/render` | focused on `render`, the HTTP shell and encode; use `--frames S-E --encoder dir` to inspect PNGs |
| Ecosystem | registry blocks, Studio, cloud/lambda, installable skills | intentionally lean: `examples/{hello,video,clip,static}` and the repo-local `.claude/skills/vidrender/SKILL.md` (auto-loaded, no `npx skills add`) |

Implemented details: the Chrome backend ships its own CDP client and beginFrame backend on the
same seek bridge and encoder (Windows verified via CDP screenshot fallback, h264/1280x720/3
frames, ~0.7 s); looped BGM mux (M2, single ffmpeg dual input + loop fill); videos are extracted
to PNG frames before rendering and swapped into hidden `<img>` siblings instead of being seeked
per frame (see `examples/video` / `examples/clip`); `.clip` windows and media-local time
(`data-media-start`/`data-playback-rate`, see `examples/clip`); explicit static spans
(`data-static-start`/`data-static-end`, see `examples/static`); golden-frame regression (PNG
baseline + pixel diff, `cargo test -p vidrender-webview --test golden_frames`; generate a
baseline with `VIDRENDER_UPDATE_GOLDEN=1`, baselines cover Windows/WebView2 only).

Known deviations and missing work: Windows WebView2 CDP produces PNG only and goes through the
small kernel's `image2pipe` path, **not** the "raw BGRA direct feed" imagined in the original
architecture (that is macOS takeSnapshot only); the macOS capture branch compiles in CI after
fixing the `tao` trait import path and `SystemWebViewBackend::new` return type, but has never
been run on real hardware; audio layers 3/4 (data-automation, FX/true peak), registry/Studio/cloud, Linux
beginFrame on real hardware, concurrency-density benchmarks, long-film stability, and
distributed/container rendering are all not done.
