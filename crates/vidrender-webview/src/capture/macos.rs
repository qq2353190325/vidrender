//! macOS backend: a hidden WKWebView driven frame by frame via wry + tao.
//!
//! Ported from the POC (`main.rs`): hidden window avoids the macOS over-screen
//! clamp, Accessory keeps it out of the Dock, and a RunLoop state machine waits
//! for each seek + snapshot. This path is cfg-gated and cannot be compiled or
//! run on Windows; it is written to the documented wry 0.54 / tao 0.34 /
//! objc2 APIs and needs an on-Mac verification pass.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    platform::run_return::EventLoopExtRunReturn,
    window::WindowBuilder,
};
use wry::WebViewBuilder;

use vidrender_common::{bridge_js, seek_script, CaptureBackend, FrameBytes};

type Snapshot = Arc<Mutex<Option<Vec<u8>>>>;

/// A macOS capture session. The event loop and WebView live only for the
/// duration of `capture_all`, which drives the whole frame loop on this thread.
pub struct SystemWebViewBackend {
    url: String,
    width: u32,
    height: u32,
    fps: f64,
    /// Stored until `capture_all` owns the WebView, then evaluated there.
    injection: String,
}

impl SystemWebViewBackend {
    pub fn new(width: u32, height: u32, fps: f64) -> Result<Self> {
        Ok(Self {
            url: String::new(),
            width,
            height,
            fps,
            injection: String::new(),
        })
    }
}

impl CaptureBackend for SystemWebViewBackend {
    fn load(&mut self, url: &str) -> Result<()> {
        self.url = url.to_string();
        Ok(())
    }

    fn wait_ready(&mut self, _timeout: Duration) -> Result<()> {
        // Readiness is handled by the cycle counter inside capture_all.
        Ok(())
    }

    fn capture_frame(&mut self, _frame: u32, _seconds: f64) -> Result<FrameBytes> {
        anyhow::bail!("macOS capture is driven through capture_all()")
    }

    fn capture_all(
        &mut self,
        times: &[f64],
        reuse_prev: &[bool],
        on_frame: &mut dyn FnMut(FrameBytes) -> anyhow::Result<()>,
    ) -> Result<()> {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use objc2_core_foundation::{CGPoint, CGRect, CGSize};
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        use wry::WebViewExtMacOS;

        let (width, height, fps) = (self.width, self.height, self.fps);
        let total = times.len() as u32;
        let url = format!("file://{}", self.url);
        let caching = reuse_prev.iter().any(|reuse| *reuse);
        let mut cache: Option<FrameBytes> = None;

        let mut event_loop = EventLoop::new();
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
        let size = LogicalSize::new(width as f64, height as f64);
        let window = WindowBuilder::new()
            .with_title("vidrender")
            .with_inner_size(size)
            .with_visible(false)
            .build(&event_loop)
            .context("building hidden window")?;

        let bridge = format!(
            r#"
            (function () {{
              window.__vidrender = {{ seekDone: false }};
              try {{ if (window.gsap) window.gsap.globalTimeline.pause(); }} catch (e) {{}}
              window.seekFrame = function (i) {{
                window.__vidrender.seekDone = false;
                var t = i / {fps};
                var list = window.__timelines || {{}};
                Object.keys(list).forEach(function (k) {{
                  var tl = list[k];
                  if (tl && typeof tl.time === 'function') tl.time(t);
                }});
                requestAnimationFrame(function () {{ requestAnimationFrame(function () {{
                  window.__vidrender.seekDone = true;
                }}); }});
              }};
            }})();
            "#,
            fps = fps
        );
        let webview = WebViewBuilder::new()
            .with_url(&url)
            .with_initialization_script(bridge_js())
            .with_initialization_script(&bridge)
            .build(&window)
            .context("building WebView")?;
        if !self.injection.is_empty() {
            let _ = webview.evaluate_script(&self.injection);
        }

        let snapshot: Snapshot = Arc::new(Mutex::new(None));
        let start = Instant::now();

        for (index, seconds) in times.iter().enumerate() {
            if index > 0 && reuse_prev.get(index).copied().unwrap_or(false) {
                let bytes = cache
                    .clone()
                    .with_context(|| format!("static frame {index} has no earlier frame to reuse"))?;
                on_frame(bytes)?;
                continue;
            }
            // Shared seek bridge: timelines + media currentTime + paint barrier.
            // Its returned Promise is ignored here (wry cannot await it); the
            // event-loop cycles below provide the snapshot delay, as before.
            let seek_js = seek_script(*seconds);
            let _ = webview.evaluate_script(&seek_js);

            // Run the loop until takeSnapshot delivers this frame's bytes.
            let snap = snapshot.clone();
            let mut done = false;
            let mut cycles = 0u32;
            while !done {
                event_loop.run_return(|event, _target, control_flow| {
                    *control_flow = ControlFlow::Poll;
                    match event {
                        Event::MainEventsCleared => {
                            cycles += 1;
                            if cycles == 20 {
                                request_snapshot(&webview, width, height, &snap);
                            }
                            if snap.lock().unwrap().is_some() || cycles > 600 {
                                *control_flow = ControlFlow::Exit;
                            }
                        }
                        Event::WindowEvent {
                            event: WindowEvent::CloseRequested,
                            ..
                        } => *control_flow = ControlFlow::Exit,
                        _ => {}
                    }
                });

                if let Some(bytes) = snapshot.lock().unwrap().take() {
                    let frame = FrameBytes::Png(bytes);
                    if caching {
                        cache = Some(frame.clone());
                    }
                    on_frame(frame)?;
                    done = true;
                } else if cycles > 600 {
                    anyhow::bail!("snapshot timeout at frame {index}");
                }
            }
        }

        eprintln!(
            "captured {} frames in {:.2}s",
            total,
            start.elapsed().as_secs_f64()
        );
        Ok(())
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        // The WebView only exists inside capture_all; stash the script there.
        self.injection = script.to_string();
        Ok(())
    }

    fn shutdown(self) -> Result<()> {
        Ok(())
    }
}

/// takeSnapshot -> PNG bytes via NSBitmapImageRep, stored into `result`.
fn request_snapshot(webview: &wry::WebView, width: u32, height: u32, result: &Snapshot) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use wry::WebViewExtMacOS;

    let wk = webview.webview();
    let config: *mut AnyObject = unsafe { msg_send![class!(WKSnapshotConfiguration), new] };
    if config.is_null() {
        return;
    }
    let rect = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    unsafe {
        let () = msg_send![config, setRect: rect];
    }
    let result_clone = result.clone();
    let block = block2::StackBlock::new(move |image: *mut AnyObject, _err: *mut AnyObject| {
        if image.is_null() {
            return;
        }
        unsafe {
            let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
            if tiff.is_null() {
                return;
            }
            let rep: *mut AnyObject = msg_send![class!(NSBitmapImageRep), alloc];
            let rep: *mut AnyObject = msg_send![rep, initWithData: tiff];
            if rep.is_null() {
                return;
            }
            let png: *mut AnyObject = msg_send![rep,
                representationUsingType: 4u64,
                properties: std::ptr::null::<AnyObject>()
            ];
            if png.is_null() {
                return;
            }
            let bytes: *const u8 = msg_send![png, bytes];
            let len: usize = msg_send![png, length];
            if !bytes.is_null() && len > 0 {
                *result_clone.lock().unwrap() =
                    Some(std::slice::from_raw_parts(bytes, len).to_vec());
            }
        }
    });
    unsafe {
        let () = msg_send![&*wk, takeSnapshotWithConfiguration: config completionHandler: &block];
    }
}
