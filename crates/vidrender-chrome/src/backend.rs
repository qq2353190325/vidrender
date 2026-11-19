//! Backend selection for the Chrome kernel.
//!
//! Both Chrome backends and the shared pipeline now live in this kernel: the
//! pipeline is `vidrender_common::render`, and these backends implement its
//! `CaptureBackend` trait. An enum wraps the two concrete types so `render()`
//! can take one backend value chosen at request time.

use std::time::Duration;

use anyhow::Result;
use vidrender_common::{CaptureBackend, FrameBytes};

pub use crate::capture::{ChromeBackend, ChromeBeginFrameBackend};

/// Either Chrome backend, chosen by the `backend` field of a render job.
pub enum ActiveBackend {
    Chrome(ChromeBackend),
    ChromeBeginFrame(ChromeBeginFrameBackend),
}

impl CaptureBackend for ActiveBackend {
    fn load(&mut self, url: &str) -> Result<()> {
        match self {
            Self::Chrome(b) => b.load(url),
            Self::ChromeBeginFrame(b) => b.load(url),
        }
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        match self {
            Self::Chrome(b) => b.wait_ready(timeout),
            Self::ChromeBeginFrame(b) => b.wait_ready(timeout),
        }
    }

    fn capture_frame(&mut self, frame: u32, seconds: f64) -> Result<FrameBytes> {
        match self {
            Self::Chrome(b) => b.capture_frame(frame, seconds),
            Self::ChromeBeginFrame(b) => b.capture_frame(frame, seconds),
        }
    }

    fn evaluate(&mut self, script: &str) -> Result<()> {
        match self {
            Self::Chrome(b) => b.evaluate(script),
            Self::ChromeBeginFrame(b) => b.evaluate(script),
        }
    }

    fn shutdown(self) -> Result<()> {
        match self {
            Self::Chrome(b) => b.shutdown(),
            Self::ChromeBeginFrame(b) => b.shutdown(),
        }
    }
}
