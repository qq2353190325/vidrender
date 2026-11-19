//! A Chrome/Edge backend driven over CDP.
//!
//! Drives a hidden Chrome page through the in-kernel CDP client, reusing the
//! shared media/clip-aware seek bridge and the small-kernel encoder. On Windows
//! the browser is normally the system Edge; beginFrame determinism is not
//! available there, so this is a screenshot backend like the WebView2 one.

use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crate::cdp::{open, Engine, Surface};

use vidrender_common::{ready_script, seek_script, CaptureBackend, FrameBytes};

/// A hidden Chrome/Edge page, seeked frame by frame over CDP.
pub struct ChromeBackend {
    width: u32,
    height: u32,
    surface: Option<Box<dyn Surface>>,
}

impl ChromeBackend {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            surface: None,
        }
    }

    fn surface(&mut self) -> Result<&mut (dyn Surface + 'static)> {
        self.surface
            .as_deref_mut()
            .context("chrome backend used before load()")
    }
}

impl CaptureBackend for ChromeBackend {
    fn load(&mut self, url: &str) -> Result<()> {
        let mut surface = open(Engine::Chromium, url, self.width, self.height)?;
        surface.load(url)?;
        self.surface = Some(surface);
        Ok(())
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let script = format!(
            "new Promise(function (resolve, reject) {{\n\
               if ({}) resolve(true);\n\
               else reject(new Error('composition not ready'));\n\
             }})",
            ready_script()
        );
        loop {
            match self.surface()?.evaluate(&script) {
                Ok(()) => return Ok(()),
                Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(50)),
                Err(e) => return Err(e).context("composition did not become ready"),
            }
        }
    }

    fn capture_frame(&mut self, _frame: u32, seconds: f64) -> Result<FrameBytes> {
        let surface = self.surface()?;
        surface.seek_with(&seek_script(seconds))?;
        // JPEG q80 is the default; VIDRENDER_SHOT_FORMAT=png opts into lossless.
        if std::env::var("VIDRENDER_SHOT_FORMAT").as_deref() != Ok("png") {
            let bytes = surface
                .capture_jpeg()
                .with_context(|| format!("capturing frame at {seconds}s"))?;
            Ok(FrameBytes::Jpeg(bytes))
        } else {
            let png = surface
                .capture_png()
                .with_context(|| format!("capturing frame at {seconds}s"))?;
            Ok(FrameBytes::Png(png))
        }
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        self.surface()?.evaluate(script)
    }

    fn shutdown(self) -> Result<()> {
        // Dropping the surface kills the browser and removes its temp profile.
        Ok(())
    }
}
