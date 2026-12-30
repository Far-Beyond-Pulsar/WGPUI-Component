//! The preview clock of an editor with a timeline: playing, looping, stepping by
//! frames and landing on them.

use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub t: f32,
    pub playing: bool,
    pub looping: bool,
    pub rate: f32,
    last: Option<Instant>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            t: 0.0,
            playing: false,
            looping: true,
            rate: 1.0,
            last: None,
        }
    }
}

impl Clock {
    pub fn playing() -> Self {
        Self {
            playing: true,
            ..Self::default()
        }
    }

    pub fn seek(&mut self, t: f32, length: f32) {
        self.t = t.clamp(0.0, length.max(0.0));
    }

    /// Pausing lands on a whole frame, so a key made next is at the playhead.
    pub fn toggle(&mut self, length: f32, fps: f32) {
        self.playing = !self.playing;
        self.last = None;
        if self.playing && !self.looping && self.t >= length {
            self.t = 0.0;
        }
        if !self.playing {
            self.t = snap(self.t, fps).min(length);
        }
    }

    pub fn step(&mut self, frames: i32, length: f32, fps: f32) {
        self.playing = false;
        self.t = (((self.t * fps).round() + frames as f32) / fps).clamp(0.0, length);
    }

    /// Seconds of real time since the last frame while playing.
    pub fn delta(&mut self, now: Instant) -> f32 {
        let dt = self
            .last
            .replace(now)
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        dt.min(0.1)
    }

    /// Advance by `dt` seconds. Returns the time passed on the asset.
    pub fn advance(&mut self, dt: f32, length: f32) -> f32 {
        if !self.playing || length <= 0.0 {
            return 0.0;
        }
        let step = dt * self.rate;
        self.t += step;
        if self.t >= length {
            if self.looping {
                self.t = self.t.rem_euclid(length);
            } else {
                self.t = length;
                self.playing = false;
            }
        }
        step
    }
}

pub fn snap(t: f32, fps: f32) -> f32 {
    (t * fps).round() / fps
}

pub const RATES: [f32; 6] = [0.1, 0.25, 0.5, 1.0, 1.5, 2.0];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_lands_on_a_frame_and_loops_wrap() {
        let mut c = Clock::playing();
        c.advance(0.512, 1.0);
        c.toggle(1.0, 30.0);
        assert!((c.t * 30.0 - (c.t * 30.0).round()).abs() < 1e-4);
        c.toggle(1.0, 30.0);
        c.advance(0.7, 1.0);
        assert!(c.t < 0.3);
        c.looping = false;
        c.advance(2.0, 1.0);
        assert_eq!((c.t, c.playing), (1.0, false));
        c.step(-1, 1.0, 30.0);
        assert!((c.t - 29.0 / 30.0).abs() < 1e-5);
    }
}
