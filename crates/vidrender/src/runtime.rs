//! The seek bridge (大内核.MD §4).
//!
//! The composition registers paused timelines on `window.__timelines`. To seek
//! to time t, set every timeline's `.time(t)`, then wait two animation frames
//! so style/layout/compositor work lands before the snapshot. Returning a
//! Promise lets the host await the paint instead of guessing a delay.

/// JS injected at document start: pauses GSAP and marks readiness.
pub fn bridge_js() -> &'static str {
    r#"
(function () {
  try { if (window.gsap) window.gsap.globalTimeline.pause(); } catch (e) {}
  window.__vidrender = { ready: false };
})();
"#
}

/// JS that seeks to `seconds` and resolves after two rAFs. Evaluated with
/// `awaitPromise: true` over CDP on Windows; awaited via callback on macOS.
pub fn seek_script(seconds: f64) -> String {
    format!(
        "new Promise((resolve) => {{\n\
           const t = {seconds};\n\
           const timelines = (window.__timelines || {{}});\n\
           for (const key of Object.keys(timelines)) {{\n\
             const tl = timelines[key];\n\
             if (tl && typeof tl.time === 'function') tl.time(t);\n\
           }}\n\
           requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)));\n\
         }})"
    )
}

/// JS expression that is truthy once the composition's timelines exist.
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
        assert!(js.contains("const t = 1.5"));
        assert!(js.contains("tl.time(t)"));
        assert_eq!(js.matches("requestAnimationFrame").count(), 2);
    }

    #[test]
    fn ready_checks_timelines() {
        assert!(ready_script().contains("Object.keys(t).length>0"));
    }
}
