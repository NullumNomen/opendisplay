//! Stand-ins for the Win32 modules the session loop uses (`console`,
//! `cursor`, `display`, `input`, `video`), so the real loop in
//! [`crate::session`] runs in tests on any OS against a real receiver session
//! over loopback. A test sets what Windows and the encoder do in [`SCRIPT`]
//! and reads back what reached them. The Windows CI job runs none of this.

// Mirrors the real modules' surface; not every test uses all of it.
#![allow(dead_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};

/// What Windows and the encoder do, and what reached them.
pub struct Script {
    /// The screen is locked or shows a secure prompt.
    pub locked: AtomicBool,
    /// Another Windows session is at the console.
    pub inactive: AtomicBool,
    /// The streamed monitor's refresh rate.
    pub hz: AtomicU32,
    /// `Video::open` fails (the monitor's output is gone).
    pub open_fails: AtomicBool,
    /// This PC has a hardware HEVC encoder, and it fails to start.
    pub hevc: AtomicBool,
    pub hevc_fails: AtomicBool,
    /// `Video::grab` fails (Desktop Duplication lost access).
    pub grab_fails: AtomicBool,
    /// Capture never gets a first image of the screen.
    pub no_image: AtomicBool,
    /// The next this many `encode` calls return nothing (an asynchronous
    /// encoder that holds its output back).
    pub withhold: AtomicU32,
    /// The desktop changes all the time.
    pub moving: AtomicBool,
    /// How long the encoder works on a picture; it takes several at once.
    pub encoder_ms: AtomicU32,
    /// Forced keyframes come out as P-frames (the encoder ignores the force).
    pub ignore_force: AtomicBool,
    /// `black_keyframe` fails.
    pub black_fails: AtomicBool,
    /// Encoded frames are padded to this many bytes (0: as they are).
    pub frame_bytes: AtomicUsize,
    /// The bitrate the encoder was last given.
    pub bitrate: AtomicU32,
    /// The most bytes a frame may take (0: no limit).
    pub frame_limit: AtomicU32,
    pub opens: AtomicUsize,
    pub encodes: AtomicUsize,
    pub black_attempts: AtomicUsize,
    /// Input events that reached the injector.
    pub input: AtomicUsize,
    /// `Injector::release` calls (held contacts let go).
    pub input_released: AtomicUsize,
}

pub static SCRIPT: Script = Script {
    locked: AtomicBool::new(false),
    inactive: AtomicBool::new(false),
    hz: AtomicU32::new(60),
    open_fails: AtomicBool::new(false),
    hevc: AtomicBool::new(false),
    hevc_fails: AtomicBool::new(false),
    grab_fails: AtomicBool::new(false),
    no_image: AtomicBool::new(false),
    withhold: AtomicU32::new(0),
    moving: AtomicBool::new(false),
    encoder_ms: AtomicU32::new(0),
    ignore_force: AtomicBool::new(false),
    black_fails: AtomicBool::new(false),
    frame_bytes: AtomicUsize::new(0),
    bitrate: AtomicU32::new(0),
    frame_limit: AtomicU32::new(0),
    opens: AtomicUsize::new(0),
    encodes: AtomicUsize::new(0),
    black_attempts: AtomicUsize::new(0),
    input: AtomicUsize::new(0),
    input_released: AtomicUsize::new(0),
};

/// One loopback test at a time: they share [`SCRIPT`].
pub static SERIAL: Mutex<()> = Mutex::new(());

impl Script {
    /// Back to a healthy, unlocked 60 Hz Windows.
    pub fn reset(&self) {
        for b in [
            &self.locked,
            &self.inactive,
            &self.open_fails,
            &self.hevc,
            &self.hevc_fails,
            &self.grab_fails,
            &self.no_image,
            &self.moving,
            &self.ignore_force,
            &self.black_fails,
        ] {
            b.store(false, SeqCst);
        }
        input::take_acts();
        *tcp_info::COUNTERS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.hz.store(60, SeqCst);
        self.withhold.store(0, SeqCst);
        self.encoder_ms.store(0, SeqCst);
        for n in [
            &self.frame_bytes,
            &self.opens,
            &self.encodes,
            &self.black_attempts,
            &self.input,
            &self.input_released,
        ] {
            n.store(0, SeqCst);
        }
    }
}

/// Counts one off `n`, if any is left.
fn take(n: &AtomicU32) -> bool {
    let mut v = n.load(SeqCst);
    while v > 0 {
        match n.compare_exchange(v, v - 1, SeqCst, SeqCst) {
            Ok(_) => return true,
            Err(now) => v = now,
        }
    }
    false
}

/// Ends the fake black keyframe (a filler NAL unit), so a test can tell
/// it from a desktop image.
pub const BLACK_MARK: &[u8] = &[0, 0, 0, 1, 0x0c, 0xb1, 0xac, 0x80];

/// A real 320x180 H.264 stream: (keyframe with SPS/PPS, P-frame).
fn clip() -> &'static (Vec<u8>, Vec<u8>) {
    static CLIP: std::sync::OnceLock<(Vec<u8>, Vec<u8>)> = std::sync::OnceLock::new();
    CLIP.get_or_init(|| {
        let raw = include_bytes!("../../../linux/testdata/clip-320x180-30.h264");
        let aus = opendisplay_proto::video::access_units(raw);
        let idr = aus
            .iter()
            .find(|a| a.is_idr)
            .expect("an IDR")
            .annexb
            .clone();
        let p = aus
            .iter()
            .find(|a| !a.is_idr)
            .expect("a P-frame")
            .annexb
            .clone();
        (idr, p)
    })
}

pub mod console {
    use super::*;

    pub fn screen_locked() -> bool {
        SCRIPT.locked.load(SeqCst)
    }

    pub fn session_is_active() -> bool {
        !SCRIPT.inactive.load(SeqCst)
    }
}

pub mod cursor {
    use crate::monitor::Rect;
    use opendisplay_proto::control::CursorImg;

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct CursorPos {
        pub x: f64,
        pub y: f64,
        pub visible: bool,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct Handle(pub isize);

    pub fn poll(_: &Rect) -> (CursorPos, Option<Handle>) {
        let pos = CursorPos {
            x: 0.25,
            y: 0.5,
            visible: true,
        };
        (pos, None)
    }

    pub fn sprite(_: Handle, _: &Rect) -> Option<CursorImg> {
        None
    }
}

pub mod display {
    use super::*;

    pub fn refresh_hz(_: &str) -> Option<u32> {
        Some(SCRIPT.hz.load(SeqCst))
    }

    /// Where the streamed monitor is; `None`: where it was.
    pub static POSITION: Mutex<Option<(i32, i32)>> = Mutex::new(None);

    pub fn position(_: &str) -> Option<(i32, i32)> {
        *POSITION.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub mod sound {
    use super::*;
    use std::net::{IpAddr, SocketAddr};

    /// Where sound goes now.
    pub static PLAYING_TO: Mutex<Option<SocketAddr>> = Mutex::new(None);

    pub struct Sound;

    impl Sound {
        pub fn start(_: IpAddr, to: SocketAddr) -> anyhow::Result<Self> {
            *PLAYING_TO.lock().unwrap_or_else(|e| e.into_inner()) = Some(to);
            Ok(Self)
        }
    }

    impl Drop for Sound {
        fn drop(&mut self) {
            *PLAYING_TO.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

pub mod tcp_info {
    use super::*;
    use crate::link::Counters;

    /// The TCP stack's answers; `None`: it gives none.
    pub static COUNTERS: Mutex<Option<Counters>> = Mutex::new(None);

    pub fn counters(_: &std::net::TcpStream) -> Option<Counters> {
        *COUNTERS.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub mod input {
    use super::*;
    use crate::hardware::{Act, Hardware, Repeat};
    use crate::monitor::Monitor;
    use opendisplay_proto::control::{HardwareInput, Pencil, Proximity, Scroll, Touch};
    use std::time::{Duration, Instant};

    /// What keyboard and trackpad input did, since the last look.
    static ACTS: Mutex<Vec<Act>> = Mutex::new(Vec::new());
    /// The monitor input was last sent to, by its place.
    pub static AT: Mutex<(i32, i32)> = Mutex::new((0, 0));

    pub fn take_acts() -> Vec<Act> {
        std::mem::take(&mut ACTS.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub struct Injector(Hardware);

    impl Injector {
        pub fn new(_: &Monitor, command_is_control: bool) -> Self {
            Self(Hardware::new(
                command_is_control,
                Repeat {
                    delay: Duration::from_millis(100),
                    interval: Duration::from_millis(20),
                },
            ))
        }
        pub fn set_monitor(&mut self, m: &Monitor) {
            *AT.lock().unwrap_or_else(|e| e.into_inner()) = (m.rect.left, m.rect.top);
        }
        fn did(&self, acts: Vec<Act>) {
            ACTS.lock().unwrap_or_else(|e| e.into_inner()).extend(acts);
        }
        pub fn hardware(&mut self, i: &HardwareInput) {
            SCRIPT.input.fetch_add(1, SeqCst);
            let acts = self.0.handle(i, Instant::now());
            self.did(acts);
        }
        pub fn due_in(&self) -> Option<Duration> {
            self.0
                .deadline()
                .map(|at| at.saturating_duration_since(Instant::now()))
        }
        pub fn tick(&mut self) {
            let acts = self.0.tick(Instant::now());
            self.did(acts);
        }
        pub fn touch(&mut self, _: &Touch) {
            SCRIPT.input.fetch_add(1, SeqCst);
        }
        pub fn scroll(&mut self, _: &Scroll) {
            SCRIPT.input.fetch_add(1, SeqCst);
        }
        pub fn pencil(&mut self, _: &Pencil) {
            SCRIPT.input.fetch_add(1, SeqCst);
        }
        pub fn proximity(&mut self, _: &Proximity) {
            SCRIPT.input.fetch_add(1, SeqCst);
        }
        pub fn release(&mut self) {
            SCRIPT.input_released.fetch_add(1, SeqCst);
            let acts = self.0.release();
            self.did(acts);
        }
    }

    impl Drop for Injector {
        fn drop(&mut self) {
            self.release();
        }
    }
}

pub mod video {
    use super::*;
    use crate::annexb::{Codec, Encoded, EncoderTrouble};
    use anyhow::{Result, anyhow, bail};

    pub const SOFTWARE_MAX_FPS: u32 = 30;

    #[derive(Clone, Copy)]
    pub struct EncoderConfig {
        pub video: Codec,
        pub width: u32,
        pub height: u32,
        pub fps: u32,
        pub bitrate: u32,
        pub prefer_software: bool,
        pub low_power: bool,
        pub quality: Option<u32>,
        pub buffered: bool,
        pub frame_limit: Option<u32>,
    }

    pub struct Runtime;

    impl Runtime {
        pub fn start() -> Result<Self> {
            Ok(Self)
        }
    }

    pub struct Video {
        pub fps: u32,
        /// Encodes since the last keyframe came out (a P-frame needs one).
        started: bool,
        /// In the encoder: when it is done, and what comes out.
        working: std::collections::VecDeque<(std::time::Instant, Encoded)>,
    }

    impl Video {
        pub fn open(_: &str, cfg: &EncoderConfig) -> Result<Self> {
            SCRIPT.opens.fetch_add(1, SeqCst);
            SCRIPT.bitrate.store(cfg.bitrate, SeqCst);
            let limit = cfg.frame_limit.unwrap_or(0);
            SCRIPT.frame_limit.store(limit, SeqCst);
            if SCRIPT.open_fails.load(SeqCst) {
                bail!("no DXGI output");
            }
            if cfg.video == Codec::Hevc && SCRIPT.hevc_fails.load(SeqCst) {
                return Err(anyhow!("SetOutputType").context(EncoderTrouble(Codec::Hevc)));
            }
            Ok(Self {
                fps: cfg.fps,
                started: false,
                working: Default::default(),
            })
        }

        /// A static desktop has nothing new after the first image.
        pub fn grab(&mut self, timeout_ms: u32) -> Result<bool> {
            std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(5).into()));
            if SCRIPT.grab_fails.load(SeqCst) {
                bail!("AcquireNextFrame: access lost");
            }
            Ok(SCRIPT.moving.load(SeqCst))
        }

        pub fn take_seen(&mut self) -> (u32, u32) {
            (0, 0)
        }

        pub fn take_timing(&mut self) -> Option<String> {
            None
        }

        pub fn have_frame(&self) -> bool {
            !SCRIPT.no_image.load(SeqCst)
        }

        pub fn set_bitrate(&mut self, bitrate: u32) {
            SCRIPT.bitrate.store(bitrate, SeqCst);
        }

        pub fn wants_keyframe(&mut self) -> bool {
            false
        }

        pub fn can_encode(&mut self) -> bool {
            self.working.len() < crate::rate::overlap(self.fps)
        }

        pub fn pending(&mut self) -> usize {
            self.working.len()
        }

        pub fn encoded(&mut self) -> Result<Vec<Encoded>> {
            let now = std::time::Instant::now();
            let done = self.working.iter().take_while(|(at, _)| *at <= now).count();
            Ok(self.working.drain(..done).map(|(_, e)| e).collect())
        }

        pub fn encode(&mut self, idr: bool, stamp: f64) -> Result<()> {
            SCRIPT.encodes.fetch_add(1, SeqCst);
            if take(&SCRIPT.withhold) {
                return Ok(());
            }
            let keyframe = (idr && !SCRIPT.ignore_force.load(SeqCst)) || !self.started;
            self.started = true;
            let (i, p) = clip();
            let mut annexb = if keyframe { i.clone() } else { p.clone() };
            annexb.resize(annexb.len().max(SCRIPT.frame_bytes.load(SeqCst)), 0);
            let takes = std::time::Duration::from_millis(SCRIPT.encoder_ms.load(SeqCst).into());
            let picture = Encoded {
                annexb,
                idr: keyframe,
                stamp,
            };
            self.working
                .push_back((std::time::Instant::now() + takes, picture));
            Ok(())
        }
    }

    pub fn encodes_hevc() -> bool {
        SCRIPT.hevc.load(SeqCst)
    }

    pub fn black_keyframe(_: &str, cfg: &EncoderConfig) -> Result<(u32, Vec<Encoded>)> {
        SCRIPT.black_attempts.fetch_add(1, SeqCst);
        if SCRIPT.black_fails.load(SeqCst) {
            bail!("no DXGI output");
        }
        let mut annexb = clip().0.clone();
        annexb.extend_from_slice(BLACK_MARK);
        Ok((
            cfg.fps,
            vec![Encoded {
                annexb,
                idr: true,
                stamp: 0.0,
            }],
        ))
    }
}
