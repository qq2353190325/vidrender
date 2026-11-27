//! Server kernel backend: beginFrame-only CDP capture with screenshot fallback.
//!
//! The tick schedule follows upstream HyperFrames (frameCapture.ts /
//! screenshotService.ts): a locked warm-up, then commit/probe ticks derived
//! from the capture base, then `base + frameIndex * interval` per frame.
//! beginFrame control needs the launch flags enabled by VIDRENDER_BEGIN_FRAME (or a
//! Linux build). When the capability probe fails, this backend transparently
//! falls back to CDP `Page.captureScreenshot`.

use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crate::cdp::{open, Engine, Surface};

use vidrender_common::{apply_frame_script, ready_script, seek_script, CaptureBackend, FrameBytes};

const WARMUP_TICKS: u64 = 60;
const WARMUP_INTERVAL_MS: f64 = 33.0;
const PENDING_RETRIES: usize = 5;

/// A Chrome/Edge page driven by HeadlessExperimental.beginFrame when the
/// browser supports it, otherwise by the ordinary screenshot path.
pub struct ChromeBeginFrameBackend {
    width: u32,
    height: u32,
    surface: Option<Box<dyn Surface>>,
    injection: String,
    interval_ms: f64,
    base_ticks: f64,
    initialized: bool,
    fallback: bool,
    first_frame: bool,
}

impl ChromeBeginFrameBackend {
    pub fn new(width: u32, height: u32, fps: f64) -> Self {
        // launch_args adds beginFrame flags only on Linux (or when the user
        // explicitly opts in with VIDRENDER_BEGIN_FRAME). On Windows we must start in
        // screenshot mode: --deterministic-mode without beginFrame ticks hangs
        // Page.captureScreenshot, which is why upstream strips those flags on
        // fallback.
        Self {
            width,
            height,
            surface: None,
            injection: String::new(),
            interval_ms: 1000.0 / fps.max(1.0),
            base_ticks: 0.0,
            initialized: false,
            fallback: false,
            first_frame: true,
        }
    }

    fn surface(&mut self) -> Result<&mut (dyn Surface + 'static)> {
        self.surface
            .as_deref_mut()
            .context("beginFrame backend used before load()")
    }

    /// Send one tick, retrying the documented "Another frame is pending" race.
    fn tick(
        &mut self,
        ticks: u64,
        no_display_updates: bool,
        screenshot: bool,
    ) -> Result<crate::cdp::BeginFrameResult> {
        let interval = self.interval_ms;
        for attempt in 0..=PENDING_RETRIES {
            match self.surface()?.begin_frame(
                ticks,
                interval,
                no_display_updates,
                screenshot,
            ) {
                Ok(result) => return Ok(result),
                Err(error) => {
                    let text = format!("{error:#}");
                    if text.contains("Another frame is pending") && attempt < PENDING_RETRIES {
                        sleep(Duration::from_millis(50 * 2_u64.pow(attempt as u32)));
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        unreachable!()
    }

    /// Warm up and derive the frame clock. Any failure means beginFrame is not
    /// usable here, so switch the whole render to screenshots.
    fn initialize(&mut self) {
        if std::env::var_os("VIDRENDER_DISABLE_BEGINFRAME").is_some() {
            eprintln!("  beginFrame disabled by env, using screenshot fallback");
            self.fallback = true;
            self.initialized = true;
            return;
        }
        let result = (|| -> Result<()> {
            self.surface()?.begin_frame_enable()?;
            for i in 0..WARMUP_TICKS {
                self.tick(i * WARMUP_INTERVAL_MS as u64, true, false)?;
                sleep(Duration::from_millis(WARMUP_INTERVAL_MS as u64));
            }
            let capture = (WARMUP_TICKS + 10) as f64 * self.interval_ms;
            self.tick((capture - 6.0 * self.interval_ms) as u64, false, false)?;
            self.tick((capture - 5.0 * self.interval_ms) as u64, false, false)?;
            self.base_ticks = capture;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("  beginFrame unavailable, using screenshot fallback: {error:#}");
            self.fallback = true;
        }
        self.initialized = true;
    }

    fn capture_screenshot(&mut self, seconds: f64) -> Result<FrameBytes> {
        self.surface()?.seek_with(&seek_script(seconds))?;
        // JPEG q80 is the default; VIDRENDER_SHOT_FORMAT=png opts into lossless.
        if std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() != Ok("png") {
            let bytes = self
                .surface()?
                .capture_jpeg()
                .with_context(|| format!("capturing frame at {seconds}s"))?;
            Ok(FrameBytes::Jpeg(bytes))
        } else {
            let png = self
                .surface()?
                .capture_png()
                .with_context(|| format!("capturing frame at {seconds}s"))?;
            Ok(FrameBytes::Png(png))
        }
    }
}

impl CaptureBackend for ChromeBeginFrameBackend {
    fn load(&mut self, url: &str) -> Result<()> {
        let mut surface = open(Engine::Chromium, url, self.width, self.height)?;
        surface.load(url)?;
        self.surface = Some(surface);
        Ok(())
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        self.injection = script.to_string();
        Ok(())
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        if !self.injection.is_empty() {
            let script = std::mem::take(&mut self.injection);
            self.surface()?.evaluate(&script)?;
        }
        let script = format!(
            "new Promise(function (resolve, reject) {{\n\
               if ({}) resolve(true);\n\
               else reject(new Error('composition not ready'));\n\
             }})",
            ready_script()
        );
        let deadline = Instant::now() + timeout;
        loop {
            match self.surface()?.evaluate(&script) {
                Ok(()) => break,
                Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(50)),
                Err(e) => return Err(e).context("composition did not become ready"),
            }
        }
        if !self.initialized {
            self.initialize();
        }
        Ok(())
    }

    fn capture_frame(&mut self, frame: u32, seconds: f64) -> Result<FrameBytes> {
        if self.fallback {
            return self.capture_screenshot(seconds);
        }

        // The seek must be applied before the compositor tick (upstream does
        // this synchronously, without waiting for media events).
        let apply = apply_frame_script(seconds);
        self.surface()?.evaluate(&apply)?;

        let ticks = (self.base_ticks + frame as f64 * self.interval_ms) as u64;
        if self.first_frame {
            let _ = self.tick(
                ticks.saturating_sub((self.interval_ms / 2.0) as u64),
                false,
                false,
            );
            self.first_frame = false;
        }
        let result = match self.tick(ticks, false, true) {
            Ok(result) => result,
            Err(error) => {
                eprintln!("  beginFrame failed mid-render, falling back: {error:#}");
                self.fallback = true;
                return self.capture_screenshot(seconds);
            }
        };
        if let Some(base64) = result.screenshot_base64 {
            let bytes = crate::cdp::decode_base64(&base64)
                .context("decoding beginFrame screenshot payload")?;
            // Keep the frame bytes in the same format the encoder was started
            // with (input_format() reads VIDRENDER_SHOT_FORMAT). A mismatch
            // makes ffmpeg fail at finish() with an undecodable stream.
            if std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() == Ok("png") {
                Ok(FrameBytes::Png(bytes))
            } else {
                Ok(FrameBytes::Jpeg(bytes))
            }
        } else {
            // No damage: reuse the last captured image when there is one.
            self.capture_screenshot(seconds)
        }
    }

    fn shutdown(self) -> Result<()> {
        Ok(())
    }
}
