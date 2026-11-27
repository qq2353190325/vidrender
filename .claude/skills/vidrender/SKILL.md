---
name: vidrender
description: 写、改、动画化或渲染 HTML composition 成 MP4 时先读这份技能（Rust 渲染器，window.__timelines + data-* 计时 + 逐帧 seek）。当用户要求用 vidrender 生成视频、写 composition、把 HTML 转视频或排查渲染失败时使用。
---

# vidrender 合成与渲染

vidrender 把 HTML 当作可 seek 的"时间函数"逐帧截图，再用 FFmpeg 编成 MP4：
每个时间 t 调用页面里所有 `window.__timelines[*].time(t)`，等两帧绘制后截图，t 走遍
`0..N-1`（N = round(duration × fps)，帧时刻 (i+0.5)/fps）。同样的 HTML 必须产出同样的帧。

它不是 HyperFrames：没有 CLI 自检、没有 Studio、没有 registry、没有 `npx skills add`。
你写的 HTML 就是唯一真源，正确性由你负责。

## 1. 合成契约（必须逐条满足）

1. **根元素**：页面里必须有 `data-composition-id` 元素（有多个时优先 `main`），推荐写全：

   ```html
   <html lang="zh-CN">
     <body>
       <div id="root" data-composition-id="main"
            data-width="1280" data-height="720" data-start="0" data-duration="3">
         ...
       </div>
     </body>
   </html>
   ```

   - 缺省尺寸是 **1080×1920 竖屏**（不是 HyperFrames 的 1920×1080）；也可用
     `<html data-resolution="landscape|portrait">` + `data-composition-duration` 指定
     （兼容 ShadowMill），根元素上的真值优先。
   - 宽高必须是正偶数；`duration` 必须 > 0，`render` 报错时先查这两项。
   - **fps 没有 `data-*` 属性**：只能 CLI `--fps`，默认 30。

2. **时间线**：`window.__timelines` 的每个条目都要有 `.time(t)` 方法（暂停的 GSAP
   root timeline 或手写桩都行）。调用后 DOM 必须已是第 t 秒的完整状态；渲染器会调用
   **所有**条目，并自己注入双 rAF 绘制屏障——页面里不要自己等 rAF 或截图。
   手写桩可直接照抄 `examples/hello/index.html`。

3. **确定性**：一切可见内容只由 t 决定。禁用 `Date.now()`、未种子 `Math.random()`、
   网络请求、`setTimeout`/`setInterval`、`repeat:-1`；不要依赖字体/图片的异步加载顺序。

4. **定时元素**：元素同时有 `data-start` 和 `data-duration` 时，渲染器按
   `[start, start+duration)` 控制它的 `style.visibility`。因此：
   - 不要在页面里给这些元素做 `display`/`visibility` 动画（会被覆盖）；
   - 不要同时用 CSS `transform` 和 GSAP 操作同一元素；优先动画 transform/opacity，
     少动 left/top/width/height；
   - `data-static-start` + `data-static-end` 区间会跳过截图、复用前一帧，
     只用于画面确实静止的段。

5. **媒体**：所有素材用本地文件 + 相对路径（不要 `/` 开头、不要远程 URL、不要 `crossorigin`）。
   - 视频：`<video src="assets/a.mp4" data-start="1" data-duration="2" data-media-start="0.5" data-playback-rate="1" loop muted>`。
     渲染前 FFmpeg 按 fps 抽帧成 PNG，页面里换成隐藏 `<img>` 兄弟逐帧换图；
     **不要**用 JS `play()`/`pause()`/`currentTime` seek。
   - 音频：`<audio src="assets/bgm.mp3" data-start="0" data-end="10" loop data-volume="0.8" data-fade-in="0.3" data-fade-out="0.5"></audio>`；
     或给有声视频加 `id` + `data-has-audio="true"`。宿主用 FFmpeg 离线混流：
     `<audio>` 不需要 id，有声 `<video>` 需要 id。支持 `data-media-start` /
     `data-playback-rate`、以及 `data-end` 或 `data-duration`。

## 2. 工作循环

1. 明确输入 HTML、输出路径、尺寸与时长；不确定就问，不要默认改成 1920×1080。
2. 写 composition（单文件优先；需要视频/定时/静态段时对照 `examples/` 下四个例子）。
3. **短帧预览**：`vidrender render <file> --frames 0-29 --encoder dir --output out/preview.mp4`
   帧图落在 `out/preview_frames/frame_000001.png` 等；用图像查看工具看首/中/尾，
   确认布局、字体、画面确实随时间变化、媒体不卡在第一帧。
4. **全片**：`vidrender render <file> --output out/<name>.mp4`。整片默认进程级并行；
   短片（<600 帧）用 `--jobs 1` 反而更快。
5. **校验**：`ffprobe -v error -show_entries stream=codec_name,width,height,r_frame_rate -show_entries format=duration -of default=noprint_wrappers=1 out/<name>.mp4`；
   再抽几帧确认首中尾不同；同一输入渲两次确认确定性。没看图、没 ffprobe 不要报完成。
6. **后端与浏览器**：默认走系统 WebView（Windows/macOS；Chrome 自带包检测到随包浏览器时默认
   Chrome），可用 `--backend webview|chrome` 切换。Chrome 路径的浏览器查找顺序：
   `VIDRENDER_BROWSER_PATH` → exe 旁的随包浏览器 → `~/.cache/vidrender/chrome/chrome-headless-shell/<版本>/`
   → 系统 Chrome/Edge；都找不到会先提示，再用 `npx` 下载固定版本（首次需 Node）。
   不要使用旧的 `HF_BROWSER_PATH` / HF 缓存目录，它们已不再兼容。

## 3. 失败排查

- stdout 的 JSON `error.message` 和 stderr 的 `error:` 行是第一现场；
  退出码 1 = 渲染失败，2 = 用法错误。
- `no element with data-composition-id found` → 根元素缺属性；
  `composition has no data-duration` → 补 `data-duration` 或 `--duration`；
  `width/height must be positive even numbers` → 改成偶数。
- 页面迟迟不就绪（ready 检查等 `window.__timelines` 非空）→ 检查时间线是否注册、脚本是否报错。
- 媒体帧缺失 → 检查 FFmpeg 是否可用、素材路径是否相对 HTML 可解析。
- 截图默认 JPEG q80；需要无损时设 `VIDRENDER_SHOT_FORMAT=png`。

## 4. 边界（不要承诺）

没有 lint/check/snapshot/registry/Studio/cloud；音频第三/四层（data-automation、FX/真峰）
未做；macOS WKWebView 分支 CI 编译通过但未在真机验证，Linux beginFrame 未真机验证；
长片稳定性和并发密度未充分基准。
