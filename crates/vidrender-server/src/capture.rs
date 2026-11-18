//! Chrome backends behind the shared `CaptureBackend` trait.

mod chrome;
mod chrome_beginframe;

pub use chrome::ChromeBackend;
pub use chrome_beginframe::ChromeBeginFrameBackend;
