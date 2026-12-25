//! Where the time goes between a change on the desktop and its encoded
//! frame, for the debug log. No Windows API, so it unit-tests anywhere; the
//! GPU's part of it is asked in `video::Stopwatch`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Pictures that never come out do not pile up.
const MOST_INSIDE: usize = 16;

struct Picture {
    stamp: f64,
    /// Since when its image was here; `None` if it was encoded before.
    image: Option<Instant>,
    given: Instant,
    converted: Option<Instant>,
}

#[derive(Default)]
struct Samples(Vec<f64>);

impl Samples {
    fn add(&mut self, d: Duration) {
        self.0.push(d.as_secs_f64() * 1000.0);
    }

    /// `p50/p95`, in ms.
    fn text(&mut self) -> String {
        if self.0.is_empty() {
            return "-".into();
        }
        self.0.sort_by(f64::total_cmp);
        let at = |p: f64| self.0[((self.0.len() - 1) as f64 * p).round() as usize];
        format!("{:.1}/{:.1}", at(0.5), at(0.95))
    }
}

#[derive(Default)]
pub struct Timings {
    image: Option<Instant>,
    inside: VecDeque<Picture>,
    /// The desktop changed -> its image is here.
    capture: Samples,
    /// ... -> it is given to the GPU: the next frame's time has come, and
    /// the link and the encoder have room.
    waiting: Samples,
    /// ... -> copied and converted.
    conversion: Samples,
    /// ... -> encoded, the wait for an earlier picture included.
    encoder: Samples,
    /// From the image to the frame.
    all: Samples,
    frames: u32,
    /// Came out without the GPU having said when they were converted.
    unsplit: u32,
}

impl Timings {
    /// A new image is here, `age` after the desktop changed.
    pub fn image(&mut self, now: Instant, age: Option<Duration>) {
        self.image = Some(now);
        if let Some(age) = age {
            self.capture.add(age);
        }
    }

    /// The image starts to be converted, for the frame `stamp`.
    pub fn given(&mut self, now: Instant, stamp: f64) {
        // Encoded again (a keyframe of a still screen), its age says nothing.
        let image = self.image.take();
        if let Some(at) = image {
            self.waiting.add(now.saturating_duration_since(at));
        }
        if self.inside.len() >= MOST_INSIDE {
            self.inside.pop_front();
        }
        self.inside.push_back(Picture {
            stamp,
            image,
            given: now,
            converted: None,
        });
    }

    /// The GPU is done with the oldest conversion it worked on.
    pub fn converted(&mut self, now: Instant) {
        if let Some(p) = self.inside.iter_mut().find(|p| p.converted.is_none()) {
            p.converted = Some(now);
            self.conversion.add(now.saturating_duration_since(p.given));
        }
    }

    /// The frame `stamp` is encoded. Earlier ones will not come any more.
    pub fn out(&mut self, now: Instant, stamp: f64) {
        let Some(i) = self.inside.iter().position(|p| p.stamp == stamp) else {
            return;
        };
        let Some(p) = self.inside.drain(..=i).next_back() else {
            return;
        };
        self.frames += 1;
        match p.converted {
            Some(at) => self.encoder.add(now.saturating_duration_since(at)),
            None => self.unsplit += 1,
        }
        if let Some(at) = p.image {
            self.all.add(now.saturating_duration_since(at));
        }
    }

    /// The times since the last call, for the log. `None`: no frames.
    pub fn take_report(&mut self) -> Option<String> {
        let inside = std::mem::take(&mut self.inside);
        let mut t = std::mem::replace(
            self,
            Self {
                image: self.image,
                inside,
                ..Self::default()
            },
        );
        if t.frames == 0 {
            return None;
        }
        let mut text = format!(
            "timing of {} frames, ms (p50/p95): capture {}, waiting {}, conversion {}, encoder \
             {}, image to frame {}",
            t.frames,
            t.capture.text(),
            t.waiting.text(),
            t.conversion.text(),
            t.encoder.text(),
            t.all.text()
        );
        if t.unsplit > 0 {
            text += &format!("; {} without a conversion time", t.unsplit);
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn each_step_gets_its_own_time() {
        let t0 = Instant::now();
        let mut t = Timings::default();
        assert_eq!(t.take_report(), None);
        for i in 0..10u64 {
            let at = t0 + ms(100 * i);
            t.image(at, Some(ms(2)));
            t.given(at + ms(5), i as f64);
            t.converted(at + ms(16));
            t.out(at + ms(29), i as f64);
        }
        assert_eq!(
            t.take_report().unwrap(),
            "timing of 10 frames, ms (p50/p95): capture 2.0/2.0, waiting 5.0/5.0, conversion \
             11.0/11.0, encoder 13.0/13.0, image to frame 29.0/29.0"
        );
        assert_eq!(t.take_report(), None, "counted once");
    }

    #[test]
    fn overlapping_pictures_are_told_apart() {
        let t0 = Instant::now();
        let mut t = Timings::default();
        t.image(t0, None);
        t.given(t0, 1.0);
        t.image(t0 + ms(8), None);
        t.given(t0 + ms(8), 2.0);
        t.converted(t0 + ms(10));
        // A report in between loses neither.
        assert_eq!(t.take_report(), None);
        t.out(t0 + ms(20), 1.0);
        t.converted(t0 + ms(21));
        t.out(t0 + ms(30), 2.0);
        let text = t.take_report().unwrap();
        assert!(text.contains("of 2 frames"), "{text}");
        assert!(text.contains("capture -"), "{text}");
        // 10 and 9; 22 is the later picture's, 20 the first one's.
        assert!(text.contains("encoder 10.0/10.0"), "{text}");
        assert!(text.contains("image to frame 22.0/22.0"), "{text}");
    }

    #[test]
    fn frames_that_never_come_and_images_sent_twice_do_not_count() {
        let t0 = Instant::now();
        let mut t = Timings::default();
        t.image(t0, None);
        t.given(t0, 1.0);
        // The first was dropped; the same image goes out again much later.
        t.given(t0 + ms(900), 2.0);
        t.out(t0 + ms(910), 2.0);
        let text = t.take_report().unwrap();
        assert!(text.contains("of 1 frames"), "{text}");
        assert!(text.contains("waiting 0.0/0.0"), "{text}");
        assert!(text.contains("image to frame -"), "{text}");
        assert!(text.ends_with("; 1 without a conversion time"), "{text}");
        // One that is not known, and many that get stuck.
        t.out(t0 + ms(920), 7.0);
        for i in 0..100 {
            t.given(t0 + ms(1000), 10.0 + f64::from(i));
        }
        assert_eq!(t.inside.len(), MOST_INSIDE);
        assert_eq!(t.take_report(), None);
    }
}
