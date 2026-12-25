//! The bitrate for a link of unknown and changing speed (a hotspot, someone
//! else's Wi-Fi), from regular looks at the connection. It began as a port of
//! the Mac sender's `LinkRate.swift`. No Windows API, so it unit-tests
//! anywhere.
//!
//! A slow link first shows as a backlog: bytes the stack accepted but has not
//! put on the network. The send buffer takes hundreds of KB before a write
//! has to wait, which on a 3 Mbit/s link is most of a second of delay, so
//! waiting for that is too late. While there is a backlog the network runs at
//! its limit, so what went out is also a measurement of that limit: go just
//! below it in one step. One look at a backlog is not enough for that: a
//! keyframe is many frames' worth at once, and on any link part of it is
//! still waiting a moment later. Only what is there at the next look too
//! says that the link is full.
//!
//! Rising is quick until a limit is known. From then on the rate waits below
//! the limit, longer each time it ran into it again, and passes it slowly;
//! well past it the limit is out of date, and rising is quick again. It only
//! happens while the stream makes use of the rate: a still screen says
//! nothing about what the link can carry.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// How often to look.
pub const LOOK_EVERY: Duration = Duration::from_millis(250);
/// The most to spend on a link beyond the local network.
pub const CEILING: u32 = 18_000_000;
/// And the frame rate there.
pub const MAX_FPS: f32 = 60.0;
const FLOOR: f64 = 1_500_000.0;
const START: f64 = 6_000_000.0;
/// More delay than this in the backlog is a link that cannot keep up.
const TOLERABLE_DELAY: f64 = 0.1;
/// With more than this, new frames wait.
const HOLD_DELAY: f64 = 0.25;
/// Looks in a row at a backlog nothing leaves, after which it is taken for a
/// counting error (or a dead link, which the liveness check ends).
const STUCK_LOOKS: u32 = 8;
/// Seconds without a backlog before the rate rises; the first time, and the
/// most it grows to while the link keeps filling up.
const PATIENCE: f64 = 1.0;
const MOST_PATIENCE: f64 = 16.0;
/// A link that was fine for this long before it filled up starts over with
/// the shortest wait.
const CALM: f64 = 60.0;

/// The most one frame may take of a link with this ceiling, in bytes: a
/// sixteenth of a second's worth, some four frames. A keyframe, or a screen
/// that changes all at once, is otherwise ten and more, and holds up what
/// comes after it. Not less than makes a usable picture of a large screen.
pub fn frame_limit(ceiling: u32) -> u32 {
    (ceiling / 16 / 8).max(100_000)
}

/// Whether a receiver at `ip` is reached beyond the local network: over
/// Tailscale (100.64.0.0/10, fd7a:115c:a1e0::/48).
pub fn leaves_the_lan(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            let [a, b, ..] = a.octets();
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(a) => a.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// What the TCP stack says about a connection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Counters {
    /// Bytes put on the network since the connection opened.
    pub sent: u64,
    pub rtt: Duration,
    pub min_rtt: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    duration: f64,
    /// Bits that went out on the network.
    sent: f64,
    /// Bits accepted and not out yet, at the end of the look.
    backlog: f64,
    /// Seconds; `None` when nothing was measured.
    rtt: Option<f64>,
    min_rtt: Option<f64>,
}

/// Turns the stack's counters into looks.
#[derive(Debug)]
struct Meter {
    last: Option<(Instant, u64)>,
    /// The least that bytes given exceeded bytes sent: no backlog. It is not
    /// always 0, as retransmissions may count as sent; it is found again
    /// whenever the queue runs empty.
    empty: i64,
    stuck: u32,
}

impl Meter {
    fn new() -> Self {
        Self {
            last: None,
            empty: 0,
            stuck: 0,
        }
    }

    /// `given`: every byte meant for this connection so far, read after `c`.
    fn look(&mut self, now: Instant, given: u64, c: Counters) -> Option<Look> {
        let ahead = given as i64 - c.sent as i64;
        self.empty = self.empty.min(ahead);
        let (at, before) = self.last.replace((now, c.sent))?;
        let sent = c.sent.saturating_sub(before);
        let mut backlog = ahead - self.empty;
        self.stuck = if sent == 0 && backlog > 0 {
            self.stuck + 1
        } else {
            0
        };
        if self.stuck >= STUCK_LOOKS {
            self.stuck = 0;
            self.empty = ahead;
            backlog = 0;
        }
        let seconds = |d: Duration| Some(d.as_secs_f64()).filter(|s| *s > 0.0);
        Some(Look {
            duration: now.saturating_duration_since(at).as_secs_f64(),
            sent: sent as f64 * 8.0,
            backlog: backlog as f64 * 8.0,
            rtt: seconds(c.rtt),
            min_rtt: seconds(c.min_rtt),
        })
    }
}

#[derive(Debug)]
struct Rate {
    ceiling: f64,
    bitrate: f64,
    /// Time the backlog needs to drain at the speed last seen.
    backlog_delay: f64,
    baseline_rtt: Option<f64>,
    /// Bits a second, last measured.
    limit: Option<f64>,
    since_limit: f64,
    /// Seconds to wait after the link was full.
    patience: f64,
    /// The last look found a backlog too.
    behind: bool,
}

impl Rate {
    fn new(ceiling: u32) -> Self {
        let ceiling = f64::from(ceiling).max(FLOOR);
        Self {
            ceiling,
            bitrate: ceiling.min(START),
            backlog_delay: 0.0,
            baseline_rtt: None,
            limit: None,
            since_limit: 0.0,
            patience: PATIENCE,
            behind: false,
        }
    }

    fn observe(&mut self, look: &Look) {
        if look.duration <= 0.0 {
            return;
        }
        if let Some(rtt) = look.min_rtt {
            self.baseline_rtt = Some(self.baseline_rtt.map_or(rtt, |b| b.min(rtt)));
        }
        let speed = look.sent / look.duration;
        // What went out measures the link only while there was enough to
        // send: with nothing waiting before, assume it carries the bitrate.
        let carries = if self.behind {
            speed
        } else {
            speed.max(self.bitrate)
        };
        self.backlog_delay = look.backlog / carries.max(FLOOR / 2.0);
        // The queue can also be in the network. A mobile network's round trip
        // jumps by itself: only ours to answer for while we send a fair amount.
        let queued_in_network = matches!(
            (look.rtt, self.baseline_rtt),
            (Some(rtt), Some(base)) if speed > self.bitrate * 0.25 && rtt > base * 2.0 + 0.1
        );
        let behind = self.backlog_delay > TOLERABLE_DELAY || queued_in_network;
        let full = std::mem::replace(&mut self.behind, behind) && behind;
        self.since_limit += look.duration;
        if full {
            if self.since_limit > CALM {
                self.patience = PATIENCE;
            } else if self.since_limit > PATIENCE && self.limit.is_some() {
                self.patience = (self.patience * 2.0).min(MOST_PATIENCE);
            }
            self.limit = Some(speed);
            self.since_limit = 0.0;
            // Never up, and not to nothing on one bad look.
            let target = (speed * 0.8)
                .max(self.bitrate * 0.4)
                .min(self.bitrate * 0.9);
            self.bitrate = target.max(FLOOR);
        } else if !behind && self.since_limit > self.patience && speed > self.bitrate * 0.5 {
            let growth: f64 = match self.limit {
                Some(l) if self.bitrate > l * 1.15 => {
                    self.limit = None; // networks change
                    1.25
                }
                Some(l) if self.bitrate > l * 0.75 => 1.03,
                _ => 1.25,
            };
            self.bitrate = (self.bitrate * growth.powf(look.duration)).min(self.ceiling);
        }
    }
}

/// What the capture thread needs to know about the link.
#[derive(Debug)]
pub struct Advice {
    bitrate: AtomicU32,
    hold: AtomicBool,
    /// The most bytes for one frame, where the link's speed is followed.
    frame_limit: Option<u32>,
}

impl Advice {
    /// A link that is given `bitrate` and left alone.
    pub fn fixed(bitrate: u32) -> Self {
        Self {
            bitrate: AtomicU32::new(bitrate),
            hold: AtomicBool::new(false),
            frame_limit: None,
        }
    }

    /// A link that is followed, for now at `bitrate`, up to `ceiling`.
    pub fn following(bitrate: u32, ceiling: u32) -> Self {
        Self {
            frame_limit: Some(frame_limit(ceiling)),
            ..Self::fixed(bitrate)
        }
    }

    pub fn frame_limit(&self) -> Option<u32> {
        self.frame_limit
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate.load(Ordering::Relaxed)
    }

    /// Whether the link is so far behind that a new frame should wait.
    pub fn hold(&self) -> bool {
        self.hold.load(Ordering::Relaxed)
    }
}

/// One connection's rate control, looked at every [`LOOK_EVERY`].
pub struct Link {
    meter: Meter,
    rate: Rate,
    looked: Instant,
    /// The bitrate last logged.
    logged: f64,
}

impl Link {
    pub fn new(ceiling: u32, now: Instant) -> Self {
        let rate = Rate::new(ceiling);
        Self {
            meter: Meter::new(),
            logged: rate.bitrate,
            rate,
            looked: now,
        }
    }

    pub fn bitrate(&self) -> u32 {
        self.rate.bitrate as u32
    }

    pub fn due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.looked) >= LOOK_EVERY
    }

    /// Look at the connection and tell the capture thread. Returns a line
    /// for the log when the rate changed by much.
    pub fn look(
        &mut self,
        now: Instant,
        given: u64,
        c: Counters,
        advice: &Advice,
    ) -> Option<String> {
        self.looked = now;
        let look = self.meter.look(now, given, c)?;
        self.rate.observe(&look);
        let bitrate = self.rate.bitrate;
        advice.bitrate.store(bitrate as u32, Ordering::Relaxed);
        advice
            .hold
            .store(self.rate.backlog_delay > HOLD_DELAY, Ordering::Relaxed);
        if (bitrate / self.logged - 1.0).abs() < 0.15 {
            return None;
        }
        let was = std::mem::replace(&mut self.logged, bitrate);
        Some(format!(
            "link: {:.1} -> {:.1} Mbit/s (sending {:.1}, backlog {:.0} KB = {:.0} ms, rtt {:.0} ms)",
            was / 1e6,
            bitrate / 1e6,
            look.sent / look.duration.max(0.001) / 1e6,
            look.backlog / 8e3,
            self.rate.backlog_delay * 1e3,
            look.rtt.unwrap_or(0.0) * 1e3
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTT: Duration = Duration::from_millis(45);

    struct Ran {
        /// The bitrate at the end, and on average after `settle`.
        bitrate: f64,
        average: f64,
        /// The least it was after the first look.
        least: f64,
        /// The longest delay in the backlog after `settle`.
        worst: f64,
        /// Frames sent a second.
        fps: f64,
        /// Times the bitrate went down after `settle`.
        cuts: u32,
    }

    /// Streams for `seconds` over a link that carries `speed(t)` bits a
    /// second, with a send buffer that takes everything, as the rate control
    /// says. The first frame is a keyframe of `keyframe` bytes, and so is one
    /// every 5 s; the encoder is up after `opens` seconds, and the link
    /// speeds up from there, as TCP does. Measured after `settle` seconds.
    fn stream_with(
        ceiling: u32,
        seconds: f64,
        settle: f64,
        (opens, keyframe): (f64, f64),
        speed: impl Fn(f64) -> f64,
    ) -> Ran {
        let start = Instant::now();
        let mut link = Link::new(ceiling, start);
        let advice = Advice::fixed(link.bitrate());
        let (mut given, mut sent) = (0.0f64, 0.0f64);
        let step = 1.0 / 60.0;
        let mut t = 0.0;
        let (mut sum, mut looks, mut frames, mut i) = (0.0, 0.0, 0u32, 0u32);
        let mut ran = Ran {
            bitrate: 0.0,
            average: 0.0,
            least: f64::MAX,
            worst: 0.0,
            fps: 0.0,
            cuts: 0,
        };
        let mut last = f64::from(link.bitrate());
        while t < seconds {
            if t >= opens && !advice.hold() {
                let usual = f64::from(advice.bitrate()) / 60.0 / 8.0;
                given += if i.is_multiple_of(300) {
                    keyframe.max(usual)
                } else {
                    usual
                };
                frames += 1;
                i += 1;
            }
            let carries = speed(t) * ((t - opens) / 0.3).clamp(0.05, 1.0);
            sent = given.min(sent + carries * step / 8.0);
            t += step;
            if t > settle {
                ran.worst = ran.worst.max((given - sent) * 8.0 / carries);
            }
            let now = start + Duration::from_secs_f64(t);
            if link.due(now) {
                let c = Counters {
                    sent: sent as u64,
                    rtt: RTT,
                    min_rtt: RTT,
                };
                link.look(now, given.ceil() as u64, c, &advice);
                let b = f64::from(link.bitrate());
                ran.least = ran.least.min(b);
                if t > settle {
                    ran.cuts += u32::from(b < last);
                    sum += b;
                    looks += 1.0;
                }
                last = b;
            }
        }
        ran.bitrate = last;
        ran.average = sum / looks;
        ran.fps = f64::from(frames) / seconds;
        ran
    }

    /// (The bitrate at the end, the worst delay, frames a second.)
    fn stream(
        ceiling: u32,
        seconds: f64,
        settle: f64,
        speed: impl Fn(f64) -> f64,
    ) -> (f64, f64, f64) {
        let r = stream_with(ceiling, seconds, settle, (0.0, 0.0), speed);
        (r.bitrate, r.worst, r.fps)
    }

    #[test]
    fn a_keyframe_on_a_good_link_is_not_congestion() {
        // The first real iPad over Tailscale: 110 KB waiting 80 ms after the
        // start took the rate from 6 to 2.4 Mbit/s, on a link that carried
        // far more, and it stayed near that.
        for i in 0..20 {
            // Wherever it falls between two looks.
            let opens = 1.0 + f64::from(i) / 60.0;
            let r = stream_with(CEILING, 40.0, 10.0, (opens, 140e3), |_| 40e6);
            assert!(r.least >= START, "{opens}: down to {}", r.least);
            assert_eq!(r.bitrate, f64::from(CEILING));
            assert_eq!(r.cuts, 0);
        }
    }

    #[test]
    fn a_link_at_its_limit_is_not_run_into_again_and_again() {
        for limit in [4e6, 8e6, 14e6] {
            let r = stream_with(CEILING, 240.0, 30.0, (0.0, 100e3), |_| limit);
            println!(
                "{limit}: avg {:.1} cuts {} worst {:.2} fps {:.0}",
                r.average / 1e6,
                r.cuts,
                r.worst,
                r.fps
            );
            assert!(r.average > limit * 0.7, "{limit}: {}", r.average);
            assert!(r.cuts <= 20, "{limit}: {} cuts", r.cuts);
            assert!(r.worst < 0.6, "{limit}: {} s behind", r.worst);
        }
    }

    #[test]
    fn a_frame_stays_a_small_part_of_a_second() {
        assert_eq!(frame_limit(CEILING), 140_625);
        assert_eq!(frame_limit(1_000_000), 100_000);
        assert_eq!(Advice::fixed(1).frame_limit(), None);
        assert_eq!(Advice::following(1, CEILING).frame_limit(), Some(140_625));
    }

    #[test]
    fn a_fast_link_gets_the_ceiling() {
        let (bitrate, worst, fps) = stream(CEILING, 15.0, 0.0, |_| 80e6);
        assert_eq!(bitrate, f64::from(CEILING));
        assert!(worst < 0.05, "{worst}");
        assert!(fps > 59.0, "{fps}");
    }

    #[test]
    fn a_hotspot_in_low_data_mode_stays_usable() {
        let (bitrate, worst, fps) = stream(CEILING, 60.0, 3.0, |_| 3.5e6);
        assert!((1.5e6..3.6e6).contains(&bitrate), "{bitrate}");
        assert!(worst < 0.5, "{worst} s behind");
        assert!(fps > 45.0, "{fps}");
    }

    #[test]
    fn a_link_that_drops_and_recovers_is_followed_both_ways() {
        let speed = |t: f64| if (20.0..30.0).contains(&t) { 3e6 } else { 40e6 };
        let (at_the_drop, _, _) = stream(CEILING, 30.0, 0.0, speed);
        assert!(at_the_drop < 3.2e6, "{at_the_drop}");
        let (later, _, _) = stream(CEILING, 75.0, 0.0, speed);
        assert!(later > 12e6, "{later}");
    }

    #[test]
    fn a_still_screen_does_not_raise_the_rate() {
        let start = Instant::now();
        let mut link = Link::new(CEILING, start);
        let advice = Advice::fixed(link.bitrate());
        for i in 1..100u32 {
            let c = Counters {
                sent: u64::from(i) * 100,
                rtt: RTT,
                min_rtt: RTT,
            };
            link.look(start + LOOK_EVERY * i, u64::from(i) * 100, c, &advice);
        }
        assert_eq!(link.bitrate(), START as u32);
    }

    /// Whether the stack counts retransmissions as sent is not documented;
    /// either way they must not pass for a backlog, nor hide one for good.
    #[test]
    fn retransmissions_do_not_count_as_backlog() {
        let t = Instant::now();
        let mut m = Meter::new();
        let at = |sent| Counters {
            sent,
            rtt: RTT,
            min_rtt: RTT,
        };
        m.look(t, 1000, at(1000));
        // 300 bytes were sent twice.
        let look = m.look(t + LOOK_EVERY, 2000, at(2300)).unwrap();
        assert_eq!(look.backlog, 0.0);
        let look = m.look(t + LOOK_EVERY * 2, 7300, at(2600)).unwrap();
        assert_eq!(look.backlog, 5000.0 * 8.0);
    }

    #[test]
    fn a_backlog_that_never_moves_stops_holding_frames() {
        let t = Instant::now();
        let mut link = Link::new(CEILING, t);
        let advice = Advice::fixed(link.bitrate());
        let c = Counters {
            sent: 1000,
            rtt: RTT,
            min_rtt: RTT,
        };
        for i in 1..5 {
            link.look(t + LOOK_EVERY * i, 500_000, c, &advice);
        }
        assert!(advice.hold());
        for i in 5..12 {
            link.look(t + LOOK_EVERY * i, 500_000, c, &advice);
        }
        assert!(!advice.hold());
    }

    #[test]
    fn only_tailscale_addresses_leave_the_lan() {
        for (ip, leaves) in [
            ("100.64.0.1", true),
            ("100.127.255.254", true),
            ("100.128.0.1", false),
            ("100.63.0.1", false),
            ("192.168.1.20", false),
            ("::ffff:100.100.1.1", true),
            ("fd7a:115c:a1e0::1", true),
            ("fd7a:115c:a1e1::1", false),
            ("fe80::1", false),
        ] {
            assert_eq!(leaves_the_lan(ip.parse().unwrap()), leaves, "{ip}");
        }
    }
}
