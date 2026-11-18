//! The seek bridge (大内核.MD §4).
//!
//! The composition registers paused timelines on `window.__timelines`. To seek
//! to time t, set every timeline's `.time(t)`, then wait two animation frames
//! so style/layout/compositor work lands before the snapshot.
//!
//! Render-mode videos are NOT seeked through the browser media pipeline (that
//! stalls the page and produces stale frames). [`crate::video_frames`]
//! pre-extracts them with FFmpeg and injects hidden `<img>` siblings; this
//! bridge only swaps `img.src` and waits for `img.decode()`. This follows
//! HyperFrames' render path (videos become frame images; audio is mixed by
//! FFmpeg, not by the browser).

/// JS injected at document start: pauses GSAP and marks readiness.
pub fn bridge_js() -> &'static str {
    r#"
(function () {
  try { if (window.gsap) window.gsap.globalTimeline.pause(); } catch (e) {}
  window.__vidrender = { ready: false };
})();
"#
}

/// Apply `.clip` visibility and swap pre-extracted video frames, then call
/// `done()` once the new images decoded (or a short timeout elapsed).
/// Expects `t` (seconds) and `done` (callback) in the enclosing scope.
pub fn seek_media_js() -> &'static str {
    r#"
      var __vrTimed = function (el) {
        return el.hasAttribute && el.hasAttribute('data-start') && el.hasAttribute('data-duration');
      };
      var __vrWindow = function (el) {
        var start = Number(el.getAttribute('data-start')) || 0;
        var duration = Number(el.getAttribute('data-duration')) || 0;
        return { start: start, end: start + duration, duration: duration };
      };
      var __vrVisible = function (el) {
        var node = el;
        while (node && node.nodeType === 1) {
          if (__vrTimed(node)) {
            var w = __vrWindow(node);
            if (t < w.start || t >= w.end) return false;
          }
          node = node.parentElement;
        }
        return true;
      };
      var __vrClips = Array.prototype.slice.call(document.querySelectorAll('[data-start][data-duration]'));
      __vrClips.forEach(function (el) {
        if (el.hasAttribute && el.hasAttribute('data-vidrender-original-video')) return;
        el.style.visibility = __vrVisible(el) ? '' : 'hidden';
      });
      var __vrFrames = window.__vidrenderFrames || [];
      if (!__vrFrames.length) {
        done();
      } else {
        var __vrPending = [];
        __vrFrames.forEach(function (f) {
          var local = Math.min(Math.max(t - f.start, 0), f.duration);
          var sourceTime = f.mediaStart + local * f.rate;
          if (f.looped && f.sourceDuration > 0) {
            sourceTime = ((sourceTime % f.sourceDuration) + f.sourceDuration) % f.sourceDuration;
          } else if (f.sourceDuration > 0) {
            sourceTime = Math.min(sourceTime, f.sourceDuration);
          }
          var index = Math.max(0, Math.min(f.count - 1, Math.floor(sourceTime * f.fps)));
          var url = f.base + '/' + ('00000' + index).slice(-5) + '.png';
          var img = f.img;
          if (img.getAttribute('src') !== url) {
            img.src = url;
            if (typeof img.decode === 'function') {
              __vrPending.push(img.decode().catch(function () {}));
            }
          }
        });
        var __vrSettled = false;
        var __vrDone = function () {
          if (__vrSettled) return;
          __vrSettled = true;
          done();
        };
        Promise.all(__vrPending).then(__vrDone, __vrDone);
        setTimeout(__vrDone, 500); // bounded: local I/O should be far quicker
      }
    "#
}

/// JS that seeks to `seconds` and resolves after the frame is painted.
/// Evaluated with `awaitPromise: true` over CDP on Windows; evaluated for its
/// side effects via `evaluate_script` on macOS.
pub fn seek_script(seconds: f64) -> String {
    format!(
        "new Promise(function (resolve) {{\n\
           var settled = false;\n\
           var finish = function () {{ if (settled) return; settled = true; resolve(true); }};\n\
           setTimeout(finish, 5000); // hard cap: never let a page stall the CDP call\n\
           var t = {seconds};\n\
           var done = function () {{\n\
             requestAnimationFrame(function () {{\n\
               requestAnimationFrame(function () {{ finish(); }});\n\
             }});\n\
           }};\n\
           var timelines = (window.__timelines || {{}});\n\
           Object.keys(timelines).forEach(function (key) {{\n\
             var tl = timelines[key];\n\
             if (tl && typeof tl.time === 'function') tl.time(t);\n\
           }});\n\
           {media}\n\
         }})",
        media = seek_media_js(),
    )
}

/// Synchronous variant for beginFrame mode: apply timelines and swap frame
/// images without awaiting decode/rAF — the compositor tick is the barrier.
pub fn apply_frame_script(seconds: f64) -> String {
    format!(
        "(function () {{\n\
           var t = {seconds};\n\
           var done = function () {{}};\n\
           var timelines = (window.__timelines || {{}});\n\
           Object.keys(timelines).forEach(function (key) {{\n\
             var tl = timelines[key];\n\
             if (tl && typeof tl.time === 'function') tl.time(t);\n\
           }});\n\
           {media}\n\
         }})()",
        media = seek_media_js(),
    )
}

/// JS expression that is truthy once the composition's timelines exist.
/// Media readiness is deliberately not checked: render-mode videos are hidden
/// and never decoded by the browser.
pub fn ready_script() -> &'static str {
    "(function(){var t=window.__timelines;return !!(t && Object.keys(t).length>0);})()"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_uses_time_and_two_rafs() {
        let js = seek_script(1.5);
        assert!(js.starts_with("new Promise"));
        assert!(js.contains("var t = 1.5"));
        assert!(js.contains("tl.time(t)"));
        assert!(js.contains("img.src = url"));
        assert!(js.contains("img.decode()"));
        assert_eq!(js.matches("requestAnimationFrame").count(), 2);
        assert!(js.contains("setTimeout(finish, 5000)"));
    }

    #[test]
    fn frames_use_local_time_and_loop_wrap() {
        let js = seek_media_js();
        assert!(js.contains("sourceTime = f.mediaStart + local * f.rate"));
        assert!(js.contains("sourceTime % f.sourceDuration"));
        assert!(js.contains("Math.floor(sourceTime * f.fps)"));
    }

    #[test]
    fn clips_visibility_is_applied() {
        let js = seek_media_js();
        assert!(js.contains("data-start"));
        assert!(js.contains("el.style.visibility"));
        assert!(js.contains("node.parentElement"));
    }

    #[test]
    fn ready_only_checks_timelines() {
        assert!(ready_script().contains("Object.keys(t).length>0"));
    }
}
