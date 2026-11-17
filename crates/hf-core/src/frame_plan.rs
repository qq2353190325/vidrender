//! Turning a duration plus a frame rate into the exact frames to capture.
//!
//! Rendering is only deterministic if every frame has one unambiguous
//! timestamp, so the plan is computed once and never adjusted mid-render.

/// Which timestamps to capture, for a fixed frame rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePlan {
    fps: f64,
    duration: f64,
    start: f64,
}

impl FramePlan {
    /// Build a plan for `duration` seconds at `fps`, beginning at `start`.
    ///
    /// `fps` is clamped to a positive value so a bad project setting cannot
    /// produce an infinite or empty plan.
    pub fn new(fps: f64, duration: f64, start: f64) -> Self {
        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            30.0
        };
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        let start = if start.is_finite() { start } else { 0.0 };
        Self {
            fps,
            duration,
            start,
        }
    }

    /// Frames per second this plan was built with.
    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// Total number of frames to capture.
    ///
    /// Rounds rather than truncates, so a 10 s / 30 fps composition is 300
    /// frames and a 0.5 s one is not silently empty.
    pub fn frame_count(&self) -> u64 {
        (self.duration * self.fps).round().max(0.0) as u64
    }

    /// Composition time, in seconds, of frame `index`.
    pub fn time_of(&self, index: u64) -> f64 {
        self.start + index as f64 / self.fps
    }

    /// Every frame index paired with its timestamp.
    pub fn iter(&self) -> impl Iterator<Item = (u64, f64)> + '_ {
        (0..self.frame_count()).map(move |i| (i, self.time_of(i)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_seconds_at_thirty_is_three_hundred_frames() {
        let plan = FramePlan::new(30.0, 10.0, 0.0);
        assert_eq!(plan.frame_count(), 300);
    }

    #[test]
    fn frame_zero_is_the_start_time() {
        let plan = FramePlan::new(30.0, 10.0, 0.0);
        assert_eq!(plan.time_of(0), 0.0);
    }

    #[test]
    fn the_last_frame_stays_inside_the_composition() {
        let plan = FramePlan::new(30.0, 10.0, 0.0);
        let last = plan.time_of(plan.frame_count() - 1);
        assert!(last < 10.0, "{last} should be under the duration");
    }

    #[test]
    fn start_offset_shifts_every_timestamp() {
        let plan = FramePlan::new(25.0, 1.0, 2.0);
        assert_eq!(plan.time_of(0), 2.0);
        assert_eq!(plan.time_of(25), 3.0);
    }

    #[test]
    fn a_bad_frame_rate_falls_back_instead_of_panicking() {
        assert_eq!(FramePlan::new(0.0, 10.0, 0.0).fps(), 30.0);
        assert_eq!(FramePlan::new(f64::NAN, 10.0, 0.0).fps(), 30.0);
    }

    #[test]
    fn a_zero_duration_yields_no_frames() {
        assert_eq!(FramePlan::new(30.0, 0.0, 0.0).frame_count(), 0);
    }

    #[test]
    fn iteration_covers_every_frame_once() {
        let plan = FramePlan::new(4.0, 1.0, 0.0);
        let frames: Vec<_> = plan.iter().collect();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0], (0, 0.0));
        assert_eq!(frames[3], (3, 0.75));
    }
}
