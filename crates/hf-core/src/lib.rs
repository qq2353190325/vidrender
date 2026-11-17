//! Composition contract for HyperFrames documents.
//!
//! The upstream framework declares a composition on a DOM element:
//!
//! ```html
//! <div data-composition-id="main"
//!      data-start="0"
//!      data-duration="10"
//!      data-width="1920"
//!      data-height="1080"></div>
//! ```
//!
//! The renderer only needs those four numbers plus a frame rate to walk the
//! timeline; everything animated lives in `window.__timelines`, driven by the
//! host. This crate is deliberately dependency-free so it can be unit-tested
//! and reused by every backend.

pub mod composition;
pub mod frame_plan;

pub use composition::{parse, Composition, ParseError};
pub use frame_plan::FramePlan;
