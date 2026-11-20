//! vidrender-core — the small kernel.
//!
//! Responsibility: **frame bytes -> ffmpeg -> MP4**. It never generates frames;
//! rendering belongs to the consumer (Electron offscreen paint / the big kernel /
//! server CDP). No rendering dependency (wry / tao / objc2) is allowed here.
//!
//! See 小内核.MD for the design this crate implements (M1a).

mod composition;
mod encoder;
mod ffmpeg;
mod frames;

pub use composition::{parse, CompositionInfo};
pub use encoder::{Encoder, FramesDirEncoder, PipeEncoder};
pub use ffmpeg::{build_audio_mix_args, ProgressCallback};
pub use frames::{
    validate, AudioTrack, EncodeOptions, EncodeReport, FrameSpec, InputFormat, PixFmt,
    ProgressEvent,
};

/// All errors this crate can produce.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("invalid frame spec: {0}")]
    InvalidSpec(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to spawn ffmpeg: {0}")]
    Spawn(String),
    #[error("encoder not started")]
    NotStarted,
    #[error("encoder already finished")]
    Finished,
    #[error("no frames were written")]
    NoFrames,
    #[error("ffmpeg exited with {code}: {stderr}")]
    Ffmpeg { code: i32, stderr: String },
}

pub type Result<T> = std::result::Result<T, EncodeError>;
