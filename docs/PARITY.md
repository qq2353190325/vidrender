# 与 Node 版的 parity 清单

> 以 `hyperframes-main`（Node/TypeScript 版）为基准，逐能力核对 Rust 版。
> 这是核对清单，不是承诺：每行写清 Node 的证据、Rust 的现状、目标里程碑、验收方式。
> 关闭一行时必须同时留下可跑的测试名，否则这一行不算完成。

**方法与限度**：能力簇来自 `packages/core`、`engine`、`producer`、`parsers` 的源码目录与
服务清单，加上 `renderOrchestrator.ts`（266KB）的关键词分布。没有逐行通读 orchestrator，
所以这张表的粒度是"能力簇"，不是逐语句语义对照。

**判定**：✅ 已对齐 ｜ ⚠️ 部分对齐（能跑但有明确缺口）｜ ❌ 缺失 ｜ ⛔ 明确不做（产品层）

**Rust 侧现状**：`hf-core`（335 行，只读 5 个 `data-*`）、`hf-server`（238 行）、
`hf-encode`（138 行，PNG → libx264）、`hf-webview`（1652 行，Chromium 后端）、
`hf-cli`（362 行，4 个命令）。合计约 2.7k 行。

**Node 侧参照**：`core` 71k + `engine` 41k + `producer` 47k + `parsers` 19k ≈ 177k 行
（不含测试）。

---

## 汇总

| 判定 | 能力簇数量 |
| --- | --- |
| ✅ 已对齐 | 6 |
| ⚠️ 部分对齐 | 7 |
| ❌ 缺失 | 52 |
| ⛔ 明确不做（产品层） | 12 |
| 合计 | 77 |

按 Node 内核口径，当前完成度是"最小可行抓帧切片"：同引擎、同截图 API、同 `.time(t)`
契约、H.264 编码。**不支持的输入会静默出片**，见 §M 的 P0 项。

---

## A. 编译期（Node：`core/src/compiler` 25 个文件）

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 子合成挂载与内联 | `inlineSubCompositions.ts`、`rewriteSubCompPaths.ts`、`subCompositionValidity.ts`、`compositionAssembly.ts` | 无；含 `data-composition-src/file` 的合成解析失败（registry 中 148 个缺 `data-width`） | ❌ | M3 | 挂载 2 层子合成的用例逐帧正确 |
| 外部脚本 / import maps 内联 | `externalScripts.ts`、`importMaps.ts`、`standaloneEntry.ts` | 无；页面仍引用 CDN | ❌ | M3 | 断网渲染一个原本用 CDN GSAP 的组件 |
| 字体本地化 | `core/src/fonts`（10 个文件）、`cli/src/fontLocalize.ts` | 无（只等 `document.fonts.ready`） | ❌ | M3 | 同一合成在停用网络字体后逐帧一致 |
| 变量绑定 | `applyVariableBindings.ts`、`variables.ts`、`variablesCheck.ts` | 无 | ❌ | M3 | 模板占位（如 `__VIDEO_DURATION__`）被替换后渲染 |
| 时间编译 | `timingCompiler.ts`、`timingResolver.ts`、`distributedFps.ts` | 仅 `FramePlan` 的均匀采样 | ⚠️ | M4 | 非均匀/变速时间线帧时间戳与 Node 一致 |
| SVG id 命名空间 | `svgIdNamespacing.ts`、`svgSelectorAliases.ts` | 无 | ❌ | 以后 | 两个同 id SVG 子合成不互相污染 |
| 资源路径 / srcset / 色彩标签 | `assetPaths.ts`、`srcset.ts`、`pngColourTags.ts` | 无（依赖目录服务） | ❌ | 以后 | 含 srcset 的合成抓到正确分辨率 |
| 静态门禁 | `staticGuard.ts`、`compositionScoping.ts` | 无 | ❌ | 以后 | 越界/非法组合在编译期报错 |
| HTML 编译总入口 | `htmlCompiler.ts`（122KB）、`htmlBundler.ts` | 无 | ❌ | M3 | 见上各项 |

## B. 页面内运行时（Node：`core/src/runtime` 121 个文件）

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| `window.__timelines` + `.time(t)` | `entry.ts` | `seek_script()`，已在 `hello` 与真实组件上验证 | ✅ | — | `cargo test -p hf-webview seek_script_*` |
| GSAP 注入 | `gsapCdn.ts`、`adapters/`、`build:hyperframes-runtime` | 无 | ❌ | M3 | registry 中依赖 GSAP 的组件渲染出运动 |
| 非 GSAP frame adapter | `core/src/adapters`（3 个文件） | 无（只认 `.time()`） | ❌ | M3 | 一个自定义适配器组件被驱动 |
| 字体就绪 | `afterFonts.ts` | `document.fonts.ready` | ⚠️ | M3 | 无本地字体安装，回退字体仍会变形 |
| clip 窗口/可见性 | `clipWindow.ts`、`clipTree.ts`、`clipReveal.ts`、`flattenedRoot.ts` | 无（完全靠合成自己处理） | ❌ | M4 | `class="clip"` + `data-start/end` 生效 |
| 媒体元素时间控制 | `media.ts`、`mediaTiming.ts`、`playbackRateBounds.ts` | 无 | ❌ | M4 | `<video>` 逐帧定位准确 |
| 确定性时钟 | `clock.ts`、`authoredTiming.ts` | 无（不拦截 `Date.now()`） | ❌ | M4 | 用了 `Date.now()` 的合成两次渲染一致 |
| 页面内诊断/桥接 | `diagnostics.ts`、`bridge.ts`、`inspection.ts` | 无（只有 CDP 的 `exceptionDetails`） | ❌ | M4 | 运行时异常能定位到合成行号 |
| 字幕/文本工具 | `captionOverrides.ts`、`core/src/text`、`terminalText.ts` | 无 | ⛔ | — | 产品层 |
| WebGL 资源释放 | `engine/services/webglRelease.ts` | 无 | ❌ | 以后 | 多帧连续截图不 OOM |

## C. 静态服务

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 静态 HTTP 服务 | `producer/src/services/fileServer.ts`（39KB）、`servedPath.ts` | `hf-server`（238 行） | ⚠️ | M4 | 未逐项核对 range / 缓存头 / 错误页 |

## D. 浏览器管理（Node：`engine/src/services`）

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 浏览器发现 | `core/src/chromeEnv.ts`、`cli/warmCheck*.ts` | `find_browser()`，四级回退，单测 + 真机 | ✅ | — | `cargo test -p hf-webview -- --ignored` |
| 启动参数 | `chromeStartup.ts`、`sandboxLaunch.ts` | `launch_args()`（PLAN §4.2 的 7 个参数） | ⚠️ | M2 | 无沙箱策略、无 WSL、无窗口尺寸参数 |
| 浏览器池 / 租约 | `browserLeasePool.ts`、`browserManager.ts`、`parallelCoordinator.ts` | 单进程，一次一页 | ❌ | P4 | 并发 N 路渲染不出串扰 |
| 内存采样 / 上限 | `chromeMemorySampler.ts`、`chromeHostCeiling.ts`、`systemMemory.ts` | 无 | ❌ | P4 | 长渲染不因内存被系统杀掉 |
| WSL 宿主 | `wslHost.ts` | 无 | ❌ | 以后 | 在 WSL 里跑 Windows 浏览器 |

## E. 载入与等待

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| navigate + `loadEventFired` | `screenshotService.ts` 等 | `ChromiumSurface::load`，事件队列防丢 | ✅ | — | `a_page_is_seeked_and_captured_at_the_requested_size` |
| 导航/协议超时 | `pageNavigationTimeoutErrorHint.ts`、`protocolTimeoutErrorHint.ts` | 无（PLAN §7 已记为已知缺口） | ❌ | **P0** | 页面永不 load 时能在 N 秒内报错 |
| 风险帧检测 | `riskFrames.ts` | 无 | ❌ | P0 | 首帧空白/未绘制能被识别 |
| 首帧揭示 | `firstRenderReveal.ts`、`frozenPicture.ts` | 无 | ❌ | P1 | 首帧与后续帧一致 |
| 引用解析 | `referenceResolver.ts` | 无 | ❌ | M3 | 跨文件引用被正确重写 |
| 就绪判定 | `compositionReadiness.ts`、`lottieReadiness.ts` | 只管字体 | ❌ | M3 | Lottie/图片就绪后再抓首帧 |

## F. 逐帧驱动

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 截图路径（seek → 2×rAF → capture） | `renderOrchestrator.ts`（`captureScreenshot` 3 处） | `seek_script()` + `capture_png()` | ✅ | — | `hello` 90 帧端到端 |
| `HeadlessExperimental.beginFrame`（Linux 专用） | `cdp-headless-experimental.d.ts`、`beginFrame` 5 处 | 无 | ⛔ | — | Windows 不需要；本机也走截图路径 |
| `<video>` 保持帧 | `renderFrameVideoHold.ts`、`videoFrameInjector.ts` | 无 | ❌ | M4 | 视频帧与时间线对齐 |
| 运动模糊指纹 | `motionBlurFingerprint.ts`、`pageMotionBlur.ts` | 无 | ❌ | P4 | 有运动模糊的合成与 Node 逐帧一致 |
| 视口 / DPI | `Orchestrator` + `Emulation` | `Emulation.setDeviceMetricsOverride`（`deviceScaleFactor: 1`） | ✅ | — | PNG `IHDR` == 声明尺寸 |

## G. 抓帧

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| `Page.captureScreenshot` | `engine/services/screenshotService.ts` | `capture_png()` | ✅ | — | 同上 |
| 元素级抓取 | `drawElementService.ts`、`drawElementCaptureError.ts` | 无 | ❌ | 以后 | 单元素导出 PNG |
| HDR 抓帧 | `hdrCapture.ts`、`hdrImageTransferCache.ts` | 无 | ❌ | P4 | HDR 合成不丢高光 |

## H. 编码与输出

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| PNG → H.264 | `chunkEncoder.ts`、`hf-encode` | `ffmpeg` 管道（crf / preset） | ⚠️ | — | ffprobe 断言已通过 |
| 流式 / 分块编码 | `streamingEncoder.ts`、`chunkEncoder.ts`、`chunkStreamingEncoder.ts` | 无（整段写完后编码） | ❌ | P4 | 长渲染内存不随时间增长 |
| 页面内编码 | `inPageEncodeEligibility.ts` | 无 | ❌ | P4 | 大分辨率下吞吐提升 |
| 软件编码线程 | `softwareEncoderThreads.ts` | 无 | ❌ | P4 | 无硬件编码时的吞吐 |
| VP9 | `vp9Options.ts` | 无（只 h264） | ❌ | 以后 | `--codec vp9` 可出片 |
| AAC | `aacEncode.ts` | 无 | ❌ | M4 | 输出带音轨 |

## I. 音频（Node：`core/src/audio` + 约 20 个 `audio*.ts` + `engine/services/audio*`）

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 混流与对齐 | `audioMixer.ts`（engine + core）、`wavChunks.ts` | 无 | ❌ | M4 | 音轨时长与视频一致 |
| 音量/包络/自动化 | `audioVolumeEnvelope.ts`、`audioAutomation.ts`、`audioAutomationVolume.ts`、`audioGain.ts`、`audioLeveller.ts` | 无 | ❌ | M4 | 包络曲线按时间生效 |
| FX（EQ/压缩等） | `audioFx.ts`、`audioFxEq.ts`、`audioFxPresets.ts`、`audioFxProfiles.ts`、`audioFxRender.ts` | 无 | ❌ | M4 | FX 参数生效且可复现 |
| 分析 / 节拍 / 分段 | `audioAnalysis.ts`、`audioAnalysisLadder.ts`、`audioSections.ts`、`audioRhythm.ts`、`audioSnap.ts`、`core/src/beats` | 无 | ❌ | M4 | 节拍点与时间线对齐 |
| 剪辑类处理 | `audioCarve.ts`、`audioFade.ts`、`audioPitch.ts`、`audioResample.ts`、`audioGroups.ts`、`audioSteps.ts` | 无 | ❌ | M4 | 各处理器的 golden 输出 |
| 失败诊断 | `audioFailureDiagnostic.ts`、`audibleVideo.ts` | 无 | ❌ | M4 | 静音/不可解码音频有明确报错 |

## J. 视频与媒体准备（Node：`core/src/media`、`engine/services/video*`）

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 视频帧抽取 | `videoFrameExtractor.ts` | 无 | ❌ | M4 | 抽帧数与时间线一致 |
| 视频帧注入 | `videoFrameInjector.ts`、`videoFrameTransport.ts` | 无 | ❌ | M4 | 注入帧与 seek 精确对应 |
| 视频直通 | `videoLayerPassthrough.ts` | 无 | ❌ | M4 | 直通不重编码，画质无损 |
| 动图 / HEIF 准备 | `animatedGifPrep.ts`、`heifImagePrep.ts`、`heifRotation.ts` | 无 | ❌ | 以后 | 动图按帧推进 |

## K. 后处理与视觉

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 调色 / 曲线 / LUT | `colorGrading*.ts`（6 个）、`core/src/vfx`（10 个） | 无 | ❌ | 以后 | 调色 golden 帧 |
| HDR tone map / 合成 | `hdrToneMap.ts`、`hdrCompositor.ts`、`hdrFrameWindows.ts` | 无 | ❌ | P4 | HDR 合成正确映射到 SDR |
| 3D 投影 | `threeDProjection.ts` | 无 | ❌ | 以后 | 3D 组件逐帧一致 |
| 着色器转场 | `shaderTransitionWorkerPool.ts`、`shaderTransitionWorker.ts`、`shader-transitions` 包 | 无 | ❌ | 以后 | 转场中段帧一致 |
| 页面运动模糊 | `pageMotionBlur.ts`、`motionBlurSettings.ts` | 无 | ❌ | P4 | 快门参数生效 |

## L. 并行与缓存

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 并行协调 | `parallelCoordinator.ts`（engine + producer） | 单线程顺序 | ❌ | P4 | 多 worker 渲染结果与串行逐帧一致 |
| 帧目录缓存 | `frameDirCache.ts`、`extractionCache.ts`、`extractedFrameIndex.ts` | 无（每帧直接落盘） | ❌ | P4 | 重跑未变部分命中缓存 |
| 缓存目录约定 | `core/src/cacheDir.ts`、`removeScratch.ts` | 只用临时用户目录 | ⚠️ | M3 | 与上游共用 `~/.cache/hyperframes` |
| 原子写入 | `atomicFile.ts`、`renameWithRetry.ts` | 直接写文件 | ❌ | P1 | 中途失败不留半个文件 |

## M. 校验与诊断

| 能力 | Node 证据 | Rust 现状 | 判定 | 目标 | 验收 |
| --- | --- | --- | --- | --- | --- |
| 帧级自检（非空、首≠末） | 自带 | `verify_frames` | ⚠️ | **P0** | 目前只**告警**，静止/空白会静默出片 |
| 静态 lint | `packages/lint`、`hyperframeLint.ts` | 无 | ⛔ | — | 产品层（计划明确不做） |
| 浏览器门禁 `check`（运行时错误/布局/运动/对比度） | `layout-audit.*`、`contrast-*`、`motion-signature.*`、`snapshot.*` | 无 | ⛔ | — | 产品层 |
| 健康检查 / 看门狗 | `healthWorker.ts`、`healthWorkerThread.ts`、`canary.ts` | 无 | ❌ | P4 | 渲染挂起能被终止并报错 |
| 错误码 | `safeRenderErrorCode.ts`、`captureFailure.ts` | `anyhow` 文本 | ❌ | P1 | 失败可被脚本稳定判定 |

## N. 产品层（计划明确不做，列在此仅为界定"功能一致"的口径）

| 能力 | Node 证据 | 判定 |
| --- | --- | --- |
| Studio 编辑器 | `packages/studio`（723 文件 / 113k 行）、`studio-server` | ⛔ |
| Registry 450+ 块与安装器 | `registry/`（721 个 HTML）、`cli/src/registry`、`add.ts`、`catalog.ts` | ⛔ |
| Skills | `skills/`（9 个） | ⛔ |
| 云渲染 | `aws-lambda`、`gcp-cloud-run`、`cloudrun.ts`、`lambda.ts` | ⛔ |
| 预览 / 播放器 | `preview.ts`、`player` 包 | ⛔ |
| 分享 / 发布 | `share.ts`、`publish.ts` | ⛔ |
| 素材生成（TTS/转写/抠像/换脸） | `tts.ts`、`transcribe.ts`、`whisper`、`background-removal`、`heygen` | ⛔ |
| Figma / slideshow / storyboard | `core/src/figma`（20 文件）、`slideshow`、`storyboard` | ⛔ |

---

## 优先级（按"防止交付错东西"到"能力对齐"排序）

| 级别 | 内容 | 理由 |
| --- | --- | --- |
| **P0** | 静默失败可见化（缺运行时 → 报错；静止/空白 → 失败或显式 `--allow-static`）、导航超时、错误码 | 现在会把渲染失败当"静止合成"交付，比缺功能更危险 |
| **P1** | M2 WebView2 可行性（可见性/rAF 节流实测） | 整个项目成立与否的关键变量 |
| **P2** | M3 编译期 + 运行时本地化（子合成、字体、外部脚本、GSAP 注入） | 解锁 596/721 依赖 CDN 的示例；当前只有 42 个自包含且可解析的示例（未逐个跑过） |
| **P3** | M4 音频与 `<video>` | 从"动效片段"变成"成片" |
| **P4** | 并行/缓存/池、HDR、调色、运动模糊、3D、转场、流式编码 | 对齐画质与性能，工作量最大、收益最晚 |

## 维护规则

1. 关闭一行 = 代码 + 测试 + 把判定改成 ✅ 并在"验收"列写测试名。
2. 新增能力先在这张表里加行，再写实现。
3. 任何"明确不做"的决定如果要改，先改 PLAN 的范围声明，再改这张表。
