//! One sender run: dial, drive `opendisplay_session::SenderSession`, keep the
//! display, capture/encode pipeline, cursor and input in step with it, and
//! redial when the link drops (PROTOCOL.md §8.2, §9).

use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use opendisplay_proto::control::{CursorImg, Hello, Ping, StreamConfig};
use opendisplay_session::sender::{SenderAction, SenderConfig, SenderEvent, SenderSession};
use opendisplay_session::{CloseReason, Now};
use tracing::{debug, error, info, warn};

use crate::annexb::{Codec, EncoderTrouble};
use crate::console;
use crate::cursor::{self, CursorPos};
use crate::desktop::{DesktopOptions, DesktopPlan, HELLO_DEBOUNCE, HEVC, OutputMode};
use crate::discover::{self, Cable, Net, Target};
use crate::input::Injector;
use crate::link::{self, Advice, Link};
use crate::monitor::{DisplayBackend, Monitor, Rect, looks_virtual};
use crate::pause::{Pause, Step};
use crate::redial::{self, UsbGate};
use crate::size::Sizing;
use crate::sound::Sound;
use crate::tcp_info;
use crate::video::{self, EncoderConfig, Video};

/// Encoded frames allowed in the writer queue before capture waits. Frames
/// are never dropped after encoding (that would break P-frame references);
/// a slow link lowers the capture rate instead.
const MAX_VIDEO_IN_FLIGHT: usize = 2;
/// How often the encoder is asked for a picture it is working on.
const ENCODER_POLL: Duration = Duration::from_micros(500);

#[derive(Clone)]
pub struct Options {
    pub desktop: DesktopOptions,
    pub bitrate: Option<u32>,
    pub software_encoder: bool,
    /// Exit when the receiver says `closing` instead of waiting for it.
    pub exit_on_close: bool,
    /// Told about state changes (the tray app shows them).
    pub status: Option<StatusFn>,
    /// Battery saver: lower bitrate, fastest encoder preset, slower cursor
    /// polling. (The frame-rate cap is applied through `desktop.max_fps`.)
    pub power_saving: bool,
    /// How long a lost receiver keeps its display (`GRACE`).
    pub grace: Duration,
    /// The display size chosen for this receiver (`size`).
    pub sizing: Sizing,
    /// The receiver's left Command key is Ctrl (see `hardware::stroke`).
    pub command_is_control: bool,
    /// Whether to follow the speed of the link to a receiver at this address
    /// (`link`).
    pub follow_link: fn(IpAddr) -> bool,
    /// Play this PC's sound on a receiver that can.
    pub sound: bool,
    /// Send HEVC, and with it up to 120 fps, where both ends can.
    pub hevc: bool,
}

/// A receiver that drops off (cable pulled, Wi-Fi gone) keeps its virtual
/// display this long, across every redial, before windows are moved back
/// to the other screens (PROTOCOL.md §8.2).
pub const GRACE: Duration = Duration::from_secs(10);

/// How long after a release that failed (Windows is locked, say) it is tried
/// again.
const RELEASE_AGAIN: Duration = Duration::from_secs(2);

/// Battery saver: frame-rate cap and bitrate share.
pub const POWER_SAVING_FPS: f32 = 30.0;
const POWER_SAVING_BITRATE: f64 = 0.6;

/// What the sender is doing, for a UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Looking for / dialing the receiver.
    Searching,
    /// Streaming `source` (the monitor's name) to `device` (e.g. "iPad").
    Streaming {
        device: String,
        /// Its `hello.id`, if it sent one.
        receiver: Option<String>,
        usb: bool,
        /// Over USB: the device on the cable, `usb:<udid>` or `adb:<serial>`
        /// (`discover::cable_serials`).
        cable: Option<String>,
        extended: bool,
        source: String,
        width: u32,
        height: u32,
        /// The receiver's default desktop (pixels and Windows scaling),
        /// which a display size is chosen against (`size::output`).
        desktop: (u32, u32, f64),
    },
    /// Nothing to stream (no virtual monitor, the chosen screen is gone):
    /// why, for the user. Waits without dialing until there is.
    NoScreen(String),
    /// The device is locked; it reconnects when unlocked.
    DeviceAsleep,
    /// The OpenDisplay app was closed on the device.
    AppClosed,
    Stopped,
    /// The device on the cable `cable` is the receiver `receiver` (its
    /// `hello.id`): known from its first `hello`, before anything is
    /// streamed, or asked while there is no screen for it (`identify`). A UI
    /// uses it to tell that a cabled device is a receiver it already knows
    /// from the network. Not a state: the run's state stays as it was.
    Identified {
        receiver: String,
        cable: String,
    },
}

pub type StatusFn = Arc<dyn Fn(Status) + Send + Sync>;

enum Event {
    Bytes(Vec<u8>),
    Eof(String),
    Encoded {
        annexb: Vec<u8>,
        idr: bool,
        cap_ms: f64,
        /// The black frame that covers the lock screen.
        black: bool,
    },
    PipelineFps(f64),
    /// The pipeline's encoder is up and runs at `fps` (the software encoder
    /// caps it); sent before its first frame.
    EncoderReady {
        fps: u32,
    },
    Cursor(CursorPos),
    CursorImg(CursorImg),
    /// The display for `plan` is ready (or could not be prepared).
    Display {
        plan: DesktopPlan,
        result: Result<Monitor, String>,
    },
    /// Windows locked and no black frame could replace the desktop image:
    /// the receiver must drop this session rather than keep showing it.
    LockUncovered,
    /// Capture or encoding stopped working; why. The pipeline has ended.
    PipelineFailed {
        why: String,
        /// The encoder, not the capture (`EncoderTrouble`).
        encoder: bool,
    },
    /// Windows was unlocked: the display may have changed meanwhile (mode,
    /// position, refresh), so it is prepared again. The pipeline has ended.
    Resumed,
    /// The writer sent a keyframe of the pipeline with this number.
    Shown(u32),
    /// The writer sent a black frame (`true`) or a desktop image, unlike
    /// the frame before it.
    Showing {
        black: bool,
    },
}

/// A queued write: video counts against `in_flight`, and says what the
/// receiver shows once it is out (`Event::Showing`); a keyframe says which
/// pipeline it came from (`Event::Shown`).
#[derive(Clone, Copy, PartialEq)]
enum Out {
    Control,
    Video { keyframe: Option<u32>, black: bool },
}

/// The display backend, shared with the thread that prepares displays:
/// attaching/resizing a monitor can take seconds, and the session must keep
/// answering pings meanwhile (the receiver drops a sender silent for 5 s).
pub type SharedDisplay = Arc<Mutex<Box<dyn DisplayBackend>>>;

enum Outcome {
    /// Another receiver than the one asked for answered (its `hello.id`).
    WrongReceiver(Option<String>),
    /// Ctrl+C / `--for` on this side.
    Stopped,
    Lost,
    Sleeping,
    Closing,
    /// Another Windows session took over the screen (fast user switching).
    Inactive,
    /// Nothing to stream; why. `capture`: capture or encoding failed
    /// `MAX_PIPELINE_FAILURES` times (else the display or plan failed).
    NoScreen {
        why: String,
        capture: bool,
    },
    /// Disconnected to hide the desktop of a locked Windows (see
    /// `Event::LockUncovered`); dial again once it is unlocked.
    Locked,
}

pub struct Clock(Instant);

impl Clock {
    fn now(&self) -> Now {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
            * 1000.0;
        Now::new(self.0.elapsed(), wall)
    }
}

fn wall_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

pub fn run(
    mut target: Target,
    backend: Box<dyn DisplayBackend>,
    opts: Options,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let report = |s: Status| {
        if let Some(f) = &opts.status {
            f(s)
        }
    };
    let backend: SharedDisplay = Arc::new(Mutex::new(backend));
    let keeper = Keeper::start(backend.clone(), opts.grace);
    let release = || keeper.release();
    let clock = Clock(Instant::now());
    // The HEVC encoder failed: H.264 for the rest of this run.
    let hevc_broke = AtomicBool::new(false);
    let mut failures = 0u32;
    let mut usb_gate = UsbGate::default();
    // Sessions in a row that gave up on capture without a keyframe out.
    let mut capture_failed = 0u32;
    // Sessions the receiver ended within seconds of starting, in a row.
    let mut short_lived = 0u32;
    // Sessions in a row that began while another sender held the receiver.
    let mut contested = 0u32;
    let mut waiting_for_screen = false;
    // Why there was nothing to stream, while that lasts.
    let mut no_screen: Option<String> = None;
    let mut wait_unlock = false;
    // The receiver said `closing`: no dial until it is back (see AfterClosing).
    let mut closed: Option<redial::AfterClosing> = None;
    // Who the cabled device is, once a `hello` said it (`Status::Identified`),
    // and when it was last asked while there was no screen.
    let mut identified = target.id.is_some();
    let mut asked: Option<Instant> = None;
    // Sleep `d` unless stopped first.
    let nap = |d: Duration| {
        let until = Instant::now() + d;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100).min(d));
        }
    };
    while !stop.load(Ordering::Relaxed) {
        // Waiting for the receiver app to reopen: nothing else (a display
        // or session that comes and goes) reports over AppClosed.
        if let Some(after) = &mut closed {
            let seen = after
                .id
                .as_deref()
                .and_then(|id| target.seen(id, Duration::from_secs(3)));
            let cable = match target.cable {
                Cable::Off => Vec::new(),
                _ => discover::cable_serials(),
            };
            if !after.back(&cable, seen) {
                nap(Duration::from_secs(2));
                continue;
            }
            info!("the receiver app is back; connecting again");
            closed = None;
            report(Status::Searching);
        }
        if wait_unlock {
            if console::screen_locked() {
                std::thread::sleep(LOCK_POLL);
                continue;
            }
            wait_unlock = false;
        }
        if !console::session_is_active() {
            if !waiting_for_screen {
                info!(
                    "another Windows user is at the screen; waiting until this session is active again"
                );
                report(Status::Searching);
                release();
                waiting_for_screen = true;
            }
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if waiting_for_screen {
            info!("this Windows session is active again");
            waiting_for_screen = false;
            failures = 0;
        }
        let available = backend
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available();
        if let Err(e) = available {
            let why = format!("{e:#}");
            if no_screen.as_deref() != Some(why.as_str()) {
                warn!("nothing to stream: {why}; waiting");
                report(Status::NoScreen(why.clone()));
                no_screen = Some(why);
            }
            // A device of its own on the cable, of unknown identity: ask who
            // it is without streaming to it, so a UI can tell it is a
            // receiver that is streamed to over the network already.
            let cabled = matches!(
                target.cable,
                Cable::Apple(Some(_)) | Cable::Android(Some(_))
            );
            if cabled
                && !identified
                && opts.status.is_some()
                && asked.is_none_or(|t| t.elapsed() >= IDENTIFY_EVERY)
            {
                asked = Some(Instant::now());
                if let Ok((stream, cable)) = target.dial_cable()
                    && let Some(receiver) = identify(stream, HELLO_TIMEOUT)
                {
                    info!("the device on {cable} is receiver {receiver}");
                    report(Status::Identified { receiver, cable });
                    identified = true;
                }
            }
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        if no_screen.take().is_some() {
            report(Status::Searching);
        }
        if failures == 0 {
            info!("dialing {}", target.describe());
        }
        if target.net == Net::Found(None) && target.cable == Cable::Off {
            // Only the network, and the receiver is not seen there yet.
            if !target.found_again(Duration::from_secs(3), false) {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            info!("found the receiver at {}", target.describe());
        }
        let was_blocked = usb_gate.is_blocked();
        let allow_usb = usb_gate.allows(discover::cable_devices);
        if was_blocked && allow_usb {
            info!("the devices on the USB cable changed; trying the cable again");
        }
        target.prefer_lan(Duration::from_millis(1500));
        let (stream, device) = match target.dial(allow_usb) {
            Ok(s) => s,
            Err(e) => {
                failures += 1;
                if failures == 1 || failures.is_multiple_of(10) {
                    warn!("{e:#}");
                }
                if (redial::rebrowse_due(failures) || target.net == Net::Found(None))
                    && target.found_again(Duration::from_secs(3), false)
                {
                    info!("the receiver moved; dialing {}", target.describe());
                    failures = 0;
                    continue;
                }
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let usb = device.is_some();
        let peer = stream.peer_addr().ok().map(|a| a.ip());
        info!("connected over {}", if usb { "USB" } else { "Wi-Fi/LAN" });
        let started = Instant::now();
        let mut rival = false;
        let mut greeted: Option<Option<String>> = None;
        let mut streamed = false;
        let outcome = connection(
            &clock,
            stream,
            peer,
            device.as_deref(),
            &target,
            &backend,
            &keeper,
            &opts,
            &hevc_broke,
            &stop,
            &mut rival,
            &mut greeted,
            &mut streamed,
        );
        if streamed {
            capture_failed = 0;
        }
        match &greeted {
            // Only a hello makes a dial good: a host that accepts and hangs
            // up is still a reason to look for the receiver elsewhere.
            Some(id) => {
                target.learn(id.as_deref());
                failures = 0;
                identified |= usb && id.is_some();
            }
            // Closed before its hello: as good as a failed dial (the address
            // may belong to something else now).
            None if matches!(outcome, Ok(Outcome::Lost)) => {
                failures += 1;
                if redial::rebrowse_due(failures)
                    && target.found_again(Duration::from_secs(3), false)
                {
                    info!("the receiver moved; dialing {}", target.describe());
                    failures = 0;
                }
            }
            None => {}
        }
        if rival && matches!(outcome, Ok(Outcome::Lost)) {
            contested += 1;
            if contested == 3 {
                warn!(
                    "another sender keeps taking this device over (it was connected to it each time this \
                     sender reconnected). Quit OpenDisplay on the other sender: another Windows user \
                     signed in on this PC, another PC, or a Mac"
                );
            }
        } else {
            contested = 0;
        }
        match outcome {
            Ok(Outcome::WrongReceiver(got)) => {
                let got = got.as_deref().unwrap_or("without an id");
                if usb {
                    warn!(
                        "the device on USB (receiver {got}) is not the requested receiver; not \
                         using the cable until the devices on it change"
                    );
                    usb_gate.block(discover::cable_devices());
                } else {
                    warn!(
                        "another receiver ({got}) answers at {}; looking for the requested one",
                        target.describe()
                    );
                    if !target.found_again(Duration::from_secs(3), true) {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                continue;
            }
            Ok(Outcome::Stopped) => break,
            Ok(Outcome::Closing) => {
                info!("receiver closed the app");
                report(Status::AppClosed);
                if opts.exit_on_close {
                    break;
                }
                release();
                info!("connecting again once the receiver app reopens or its cable is replugged");
                closed = Some(redial::AfterClosing::new(
                    greeted.clone().flatten().or_else(|| target.id.clone()),
                    device.clone(),
                ));
            }
            Ok(Outcome::Inactive) => {
                // The loop above waits for the screen to come back.
                report(Status::Searching);
            }
            Ok(Outcome::Locked) => {
                info!("waiting for Windows to be unlocked");
                report(Status::Searching);
                wait_unlock = true;
            }
            Ok(Outcome::NoScreen { why, capture }) => {
                capture_failed += capture as u32;
                if capture_failed >= MAX_CAPTURE_SESSIONS {
                    // A PC without a usable GPU never streams: stop instead
                    // of reconnecting the receiver every few seconds.
                    release();
                    anyhow::bail!(
                        "{why}, in every session; stopped. `od-sender doctor` checks the GPU \
                         and its encoders"
                    );
                }
                report(Status::NoScreen(why.clone()));
                no_screen = Some(why);
                release();
                // Give the user time to fix it before the receiver sees
                // another attempt.
                std::thread::sleep(Duration::from_secs(4));
            }
            Ok(Outcome::Sleeping) => {
                info!("receiver is asleep; waiting for it to come back");
                report(Status::DeviceAsleep);
                release();
            }
            Ok(Outcome::Lost) => {
                info!("connection lost; redialing");
                report(Status::Searching);
                if started.elapsed() < Duration::from_secs(5) {
                    short_lived += 1;
                    if short_lived == 3 {
                        warn!(
                            "the receiver keeps dropping this sender right after connecting. Is another \
                             sender (a second od-sender, or a Mac) connected to it? A receiver \
                             always switches to the newest connection (PROTOCOL.md §1)"
                        );
                    }
                } else {
                    short_lived = 0;
                }
                // Back off, so two senders do not take a receiver from each
                // other forever: 2, 4, ... up to 30 s after the second.
                let backoff = short_lived.max(contested);
                if backoff >= 2 {
                    nap(Duration::from_secs(1 << backoff.min(5)).min(Duration::from_secs(30)));
                }
            }
            Err(e) => error!("session failed: {e:#}"),
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    keeper.finish();
    Ok(())
}

/// Releases the display once its receiver has been gone for the grace
/// period, on its own thread: on time whatever the run loop is blocked in
/// (a browse, a dial to a vanished host, a receiver that never says hello).
struct Keeper {
    /// When the display goes; `None`: kept (a receiver greeted) or released.
    due: Arc<Mutex<Option<Instant>>>,
    backend: SharedDisplay,
    grace: Duration,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Keeper {
    fn start(backend: SharedDisplay, grace: Duration) -> Self {
        let due = Arc::new(Mutex::new(None::<Instant>));
        let stop = Arc::new(AtomicBool::new(false));
        let (d, b, s) = (due.clone(), backend.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let mut due = d.lock().unwrap_or_else(|e| e.into_inner());
                if due.is_some_and(|t| Instant::now() >= t) {
                    *due = None;
                    info!("the receiver did not come back; releasing its display");
                    *due = Self::take_down(&b);
                }
                drop(due);
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            due,
            backend,
            grace,
            stop,
            thread: Some(thread),
        }
    }

    fn due(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.due.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The receiver is gone: the grace period runs, unless it already does.
    fn gone(&self) {
        self.due().get_or_insert(Instant::now() + self.grace);
    }

    /// A receiver greeted: the display is its.
    fn hold(&self) {
        *self.due() = None;
    }

    fn release(&self) {
        let mut due = self.due();
        *due = Self::take_down(&self.backend);
    }

    /// Release the display. When to do it again, if it did not work out.
    fn take_down(backend: &SharedDisplay) -> Option<Instant> {
        let mut b = backend.lock().unwrap_or_else(|e| e.into_inner());
        b.release();
        b.unfinished().then(|| Instant::now() + RELEASE_AGAIN)
    }

    /// Nobody tries again once the run is over: do so now, for a moment.
    fn finish(&self) {
        for _ in 0..3 {
            self.release();
            if self.due().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The capture -> convert -> encode thread for one plan.
struct Pipeline {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Pipeline {
    #[allow(clippy::too_many_arguments)]
    fn start(
        device_name: String,
        video: Codec,
        width: u32,
        height: u32,
        fps: u32,
        advice: Arc<Advice>,
        software: bool,
        low_power: bool,
        force_idr: Arc<AtomicBool>,
        in_flight: Arc<AtomicUsize>,
        screen_locked: Arc<AtomicBool>,
        events: Sender<Event>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let handle = std::thread::Builder::new()
            .name("pipeline".into())
            .spawn(move || {
                // Declared first, dropped last: after every MF object.
                let _runtime = match video::Runtime::start() {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = events.send(Event::PipelineFailed {
                            why: format!("{e:#}"),
                            encoder: false,
                        });
                        return;
                    }
                };
                let cfg = EncoderConfig {
                    video,
                    width,
                    height,
                    fps,
                    bitrate: advice.bitrate(),
                    prefer_software: software,
                    low_power,
                    quality: None,
                    buffered: false,
                    frame_limit: advice.frame_limit(),
                };
                let mut pause = Pause::default();
                while !s.load(Ordering::Relaxed) {
                    let locked = console::screen_locked();
                    match pause.step(locked, force_idr.load(Ordering::Relaxed)) {
                        Step::Blank => {
                            if !screen_locked.swap(true, Ordering::Relaxed) {
                                info!(
                                    "Windows is locked or shows a secure prompt: the receiver \
                                     shows black until it is back"
                                );
                            }
                            force_idr.store(false, Ordering::Relaxed);
                            if let Err(e) = blank(&device_name, &cfg, &in_flight, &events, &s) {
                                error!("no black screen for the lock ({e:#}); disconnecting");
                                let _ = events.send(Event::LockUncovered);
                                return;
                            }
                        }
                        Step::Wait => std::thread::sleep(LOCK_POLL),
                        Step::Resume => {
                            info!("Windows is unlocked: streaming the desktop again");
                            let _ = events.send(Event::Resumed);
                            return;
                        }
                        Step::Stream => {
                            // Positive evidence of an unlocked desktop.
                            screen_locked.store(false, Ordering::Relaxed);
                            if let Err(e) = pipeline_loop(
                                &device_name,
                                &cfg,
                                &advice,
                                &s,
                                &force_idr,
                                &in_flight,
                                &events,
                            ) {
                                // Duplication fails when the secure desktop
                                // comes up; the next step pauses.
                                if !console::screen_locked() {
                                    let encoder = e.downcast_ref::<EncoderTrouble>().is_some();
                                    let _ = events.send(Event::PipelineFailed {
                                        why: format!("{e:#}"),
                                        encoder,
                                    });
                                    return;
                                }
                            }
                        }
                    }
                }
            })
            .expect("spawn pipeline");
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn pipeline_loop(
    device_name: &str,
    cfg: &EncoderConfig,
    advice: &Advice,
    stop: &AtomicBool,
    force_idr: &AtomicBool,
    in_flight: &AtomicUsize,
    events: &Sender<Event>,
) -> Result<()> {
    let mut bitrate = advice.bitrate();
    let mut video = Video::open(device_name, &EncoderConfig { bitrate, ..*cfg })?;
    let _ = events.send(Event::EncoderReady { fps: video.fps });
    let opened = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / video.fps as f64);
    let mut schedule = crate::rate::Schedule::new(interval, Instant::now());
    let mut dirty = false;
    let mut cap_ms = wall_ms();
    let (mut frames, mut replaced, mut window) = (0u32, 0u32, Instant::now());
    let mut lock_checked = Instant::now();
    // Since when a keyframe is owed (asked for, none out yet), and when it
    // was last forced. An encoder may hold output back or ignore the
    // request, and a still desktop gives no new image to push it out.
    let mut owed: Option<Instant> = None;
    let mut forced: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        if lock_checked.elapsed() >= LOCK_POLL {
            lock_checked = Instant::now();
            if console::screen_locked() {
                return Ok(()); // the caller pauses
            }
        }
        let wait = schedule
            .earliest()
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        // Outputs come on their own time: look often while one is due.
        let busy = video.pending() > 0;
        if busy {
            std::thread::sleep(ENCODER_POLL);
        }
        for e in video.encoded()? {
            if e.idr {
                owed = None;
            }
            in_flight.fetch_add(1, Ordering::Relaxed);
            frames += 1;
            if events
                .send(Event::Encoded {
                    annexb: e.annexb,
                    idr: e.idr,
                    cap_ms: e.stamp,
                    black: false,
                })
                .is_err()
            {
                return Ok(());
            }
        }
        if video.wants_keyframe() && owed.is_none() {
            owed = Some(Instant::now());
            forced = None;
        }
        if window.elapsed() >= Duration::from_secs(2) {
            let _ = events.send(Event::PipelineFps(
                frames as f64 / window.elapsed().as_secs_f64(),
            ));
            let (images, updates) = video.take_seen();
            debug!(
                "capture: {frames} frames from {images} images of {updates} desktop updates; \
                 {replaced} images replaced before the encoder took them"
            );
            if let Some(timing) = video.take_timing() {
                debug!("{timing}");
            }
            frames = 0;
            replaced = 0;
            window = Instant::now();
        }
        let wait = if busy { 0 } else { wait.as_millis().min(50) };
        if video.grab(wait as u32)? {
            replaced += u32::from(dirty);
            dirty = true;
            cap_ms = wall_ms();
        }
        if !video.have_frame() {
            if opened.elapsed() >= FIRST_IMAGE_TIMEOUT {
                anyhow::bail!("the screen gave no image within {FIRST_IMAGE_TIMEOUT:?}");
            }
            continue;
        }
        if force_idr.swap(false, Ordering::Relaxed) && owed.is_none() {
            owed = Some(Instant::now());
            forced = None;
        }
        if owed.is_some_and(|t| t.elapsed() >= KEYFRAME_TIMEOUT) {
            return Err(anyhow::anyhow!("no keyframe within {KEYFRAME_TIMEOUT:?}")
                .context(EncoderTrouble(cfg.video)));
        }
        // While one is owed the held image is submitted again, each time the
        // encoder has nothing left to give.
        let now = Instant::now();
        let again = owed.is_some() && !busy;
        if !(dirty || again) || now < schedule.earliest() || !video.can_encode() {
            continue;
        }
        if in_flight.load(Ordering::Relaxed) >= MAX_VIDEO_IN_FLIGHT || advice.hold() {
            // The link is behind; encode the latest image once it drains. A
            // keyframe that waits for that is not the encoder's failure.
            if owed.is_some() {
                owed = Some(now);
            }
            continue;
        }
        if bitrate != advice.bitrate() {
            bitrate = advice.bitrate();
            video.set_bitrate(bitrate);
        }
        // Forced once, and again if the encoder seems to have ignored it.
        let idr = owed.is_some() && forced.is_none_or(|t| t.elapsed() >= KEYFRAME_FORCE_AGAIN);
        if idr {
            forced = Some(Instant::now());
        }
        dirty = false;
        schedule.took(now);
        video.encode(idr, cap_ms)?;
    }
    Ok(())
}

/// A keyframe asked of the encoder is asked again after this long, and the
/// encoder is rebuilt (a pipeline failure) when none came out after
/// `KEYFRAME_TIMEOUT`.
const KEYFRAME_FORCE_AGAIN: Duration = Duration::from_millis(500);
const KEYFRAME_TIMEOUT: Duration = Duration::from_secs(2);

/// Capture/encoder failures in a row (no keyframe between them) before the
/// session ends with the reason.
const MAX_PIPELINE_FAILURES: u32 = 3;
/// Sessions in a row that end that way before the run stops.
const MAX_CAPTURE_SESSIONS: u32 = 2;
/// How long a new capture may go without any image of the screen.
const FIRST_IMAGE_TIMEOUT: Duration = Duration::from_secs(2);

/// A write that makes no progress this long ends the session (a receiver
/// that stopped reading).
const WRITE_STALL: Duration = Duration::from_secs(5);
/// Bytes queued for the receiver beyond which the session ends.
const MAX_QUEUED: usize = 8 << 20;
/// Queued bytes beyond which cursor positions are skipped.
const CURSOR_SKIP: usize = 64 << 10;

/// How long a receiver may take to say hello, pings or not (receivers
/// greet on connect, §1).
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a cabled device of unknown identity is asked who it is while
/// there is no screen for it.
const IDENTIFY_EVERY: Duration = Duration::from_secs(10);

/// The receiver id in the first `hello` on `stream`, read within `within`
/// without sending a byte: a receiver drops a newcomer that stays silent and
/// keeps its live session (PROTOCOL.md §1). The connection closes on return.
fn identify(stream: TcpStream, within: Duration) -> Option<String> {
    let clock = Clock(Instant::now());
    let mut session = SenderSession::new(SenderConfig::default());
    // Whatever it would send stays here.
    let _ = session.handle(clock.now(), SenderEvent::Connected);
    let deadline = Instant::now() + within;
    let mut buf = vec![0u8; 16 * 1024];
    let mut reader = &stream;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        if left.is_zero() {
            return None;
        }
        stream.set_read_timeout(Some(left)).ok()?;
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        for action in session.handle(clock.now(), SenderEvent::Bytes(&buf[..n])) {
            if let SenderAction::Hello(h) = action {
                return h.id;
            }
        }
    }
}

/// How often the pipeline checks for the lock screen.
const LOCK_POLL: Duration = Duration::from_millis(250);

/// How long the lock may show the desktop image before the session ends.
const BLACK_DEADLINE: Duration = Duration::from_millis(1500);

/// `send_black`, retried until `BLACK_DEADLINE`.
fn blank(
    device_name: &str,
    cfg: &EncoderConfig,
    in_flight: &AtomicUsize,
    events: &Sender<Event>,
    stop: &AtomicBool,
) -> Result<()> {
    let deadline = Instant::now() + BLACK_DEADLINE;
    loop {
        match send_black(device_name, cfg, in_flight, events) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline || stop.load(Ordering::Relaxed) => return Err(e),
            Err(e) => {
                debug!("black screen: {e:#}; again");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// One black keyframe at the stream size, so the receiver stops showing the
/// last desktop image while Windows is locked (credit: the pause mode of
/// martinhoess/opendisplay-win by Michael Sciscenti). Built without Desktop
/// Duplication, which the lock screen denies.
fn send_black(
    device_name: &str,
    cfg: &EncoderConfig,
    in_flight: &AtomicUsize,
    events: &Sender<Event>,
) -> Result<()> {
    let (fps, frames) = video::black_keyframe(device_name, cfg)?;
    let Some(first) = frames.iter().position(|e| e.idr) else {
        anyhow::bail!("the encoder produced no keyframe");
    };
    let _ = events.send(Event::EncoderReady { fps });
    for e in frames.into_iter().skip(first) {
        in_flight.fetch_add(1, Ordering::Relaxed);
        let frame = Event::Encoded {
            annexb: e.annexb,
            idr: e.idr,
            cap_ms: wall_ms(),
            black: true,
        };
        if events.send(frame).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

/// Polls the pointer and sprite for the streamed monitor.
fn cursor_thread(
    rect: Arc<Mutex<Rect>>,
    resend: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    screen_locked: Arc<AtomicBool>,
    events: Sender<Event>,
    poll: Duration,
) {
    let mut last: Option<CursorPos> = None;
    let mut last_handle = None;
    // Re-send a still pointer now and then: a lost first datagram would
    // otherwise leave the UDP channel unacknowledged and abandoned (§6.3).
    let mut last_sent = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let r = *rect.lock().unwrap();
        let (mut pos, handle) = cursor::poll(&r);
        if screen_locked.load(Ordering::Relaxed) {
            pos.visible = false;
        }
        if resend.swap(false, Ordering::Relaxed) {
            last = None;
            last_handle = None;
        }
        if let Some(h) = handle
            && pos.visible
            && last_handle != Some(h.0 as usize)
        {
            last_handle = Some(h.0 as usize);
            if let Some(img) = cursor::sprite(h, &r) {
                let _ = events.send(Event::CursorImg(img));
            }
        }
        let moved = match last {
            None => true,
            Some(l) => {
                l.visible != pos.visible
                    || (pos.visible
                        && ((l.x - pos.x).abs() > 0.0002 || (l.y - pos.y).abs() > 0.0002))
            }
        };
        if moved || last_sent.elapsed() >= Duration::from_millis(500) {
            last = Some(pos);
            last_sent = std::time::Instant::now();
            if events.send(Event::Cursor(pos)).is_err() {
                return;
            }
        }
        std::thread::sleep(poll);
    }
}

fn default_bitrate(w: u32, h: u32, fps: u32, usb: bool) -> u32 {
    let bits = w as f64 * h as f64 * fps as f64 * 0.09;
    let (lo, hi) = if usb { (8e6, 80e6) } else { (6e6, 40e6) };
    bits.clamp(lo, hi) as u32
}

/// Fit an existing monitor's raster inside the planned stream bounds.
fn fit_stream(src: (u32, u32), bound: (u32, u32)) -> (u32, u32) {
    let s = (bound.0 as f64 / src.0 as f64)
        .min(bound.1 as f64 / src.1 as f64)
        .min(1.0);
    let even = |v: f64| ((v as u32) & !1).max(2);
    (even(src.0 as f64 * s), even(src.1 as f64 * s))
}

/// The Windows scaling for the receiver's monitor: the plan's whole-number
/// (Mac-style) scale, but never above the receiver's own density. An iPad (2)
/// and an iPhone (3, planned as 2) keep 200%; an Android tablet at 1.5 gets
/// 150% instead of a cramped 200% desktop.
fn windows_scale(plan: &DesktopPlan) -> f64 {
    let own = plan.facts.scale;
    if own.is_finite() && own >= 1.0 {
        plan.output.scale.min(own)
    } else {
        plan.output.scale
    }
}

/// The receiver's default desktop on Windows: the plan's output at
/// `windows_scale`.
fn default_desktop(plan: &DesktopPlan) -> OutputMode {
    OutputMode {
        scale: windows_scale(plan),
        ..plan.output
    }
}

fn prepare_display(
    backend: SharedDisplay,
    plan: DesktopPlan,
    sizing: Sizing,
    tx: Sender<Event>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut b = backend.lock().unwrap_or_else(|e| e.into_inner());
        let mode = crate::size::output(&default_desktop(&plan), sizing);
        let result = b.ensure(&mode).map_err(|e| format!("{}: {e:#}", b.name()));
        let _ = tx.send(Event::Display { plan, result });
    })
}

#[allow(clippy::too_many_arguments)]
fn connection(
    clock: &Clock,
    stream: TcpStream,
    peer: Option<IpAddr>,
    cable: Option<&str>,
    target: &Target,
    backend: &SharedDisplay,
    keeper: &Keeper,
    opts: &Options,
    hevc_broke: &AtomicBool,
    stop: &AtomicBool,
    rival: &mut bool,
    greeted: &mut Option<Option<String>>,
    streamed: &mut bool,
) -> Result<Outcome> {
    let usb = cable.is_some();
    let follow = !usb && peer.is_some_and(opts.follow_link);
    let (tx, rx): (Sender<Event>, Receiver<Event>) = mpsc::channel();
    let connected_at = Instant::now();
    let mut hellos = 0u32;
    let mut active_checked = Instant::now();
    let mut lock_checked = Instant::now();

    // Reader.
    let mut reader = stream.try_clone()?;
    let rtx = tx.clone();
    std::thread::Builder::new()
        .name("reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = rtx.send(Event::Eof("closed by receiver".into()));
                        return;
                    }
                    Ok(n) => {
                        if rtx.send(Event::Bytes(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = rtx.send(Event::Eof(e.to_string()));
                        return;
                    }
                }
            }
        })?;

    // Writer: one ordered queue; video frames count against `in_flight`,
    // every byte against `queued`. A receiver that stops reading (while its
    // pings keep the link alive) ends the session instead of the queue
    // growing without end.
    let in_flight = Arc::new(AtomicUsize::new(0));
    let queued = Arc::new(AtomicUsize::new(0));
    // Every byte handed to the writer, for `link`.
    let mut given = 0u64;
    let mut link: Option<Link> = None;
    let mut advice = Arc::new(Advice::fixed(0));
    // The sound's thread and the port it goes to.
    let mut sound: Option<(u16, Sound)> = None;
    stream.set_write_timeout(Some(WRITE_STALL))?;
    let (wtx, wrx) = mpsc::channel::<(Vec<u8>, Out)>();
    let mut writer = stream.try_clone()?;
    let wflight = in_flight.clone();
    let wqueued = queued.clone();
    let wtx_err = tx.clone();
    let writer_thread = std::thread::Builder::new()
        .name("writer".into())
        .spawn(move || {
            let mut black = None;
            while let Ok((bytes, out)) = wrx.recv() {
                let r = writer.write_all(&bytes);
                wqueued.fetch_sub(bytes.len(), Ordering::Relaxed);
                if out != Out::Control {
                    wflight.fetch_sub(1, Ordering::Relaxed);
                }
                if let Err(e) = r {
                    let _ = wtx_err.send(Event::Eof(format!("write: {e}")));
                    return;
                }
                if let Out::Video { keyframe, black: b } = out {
                    if black.replace(b) != Some(b) {
                        let _ = wtx_err.send(Event::Showing { black: b });
                    }
                    if let Some(n) = keyframe {
                        let _ = wtx_err.send(Event::Shown(n));
                    }
                }
            }
        })?;

    // Same source address as the TCP session, so the receiver sees one host.
    let udp = match (usb, stream.local_addr()) {
        (false, Ok(local)) => UdpSocket::bind((local.ip(), 0)).ok(),
        _ => None,
    };
    let mut session = SenderSession::new(SenderConfig {
        use_cursor_udp: udp.is_some(),
        hardware_input: true,
        ..Default::default()
    });
    let force_idr = Arc::new(AtomicBool::new(true));
    let cursor_rect = Arc::new(Mutex::new(Rect::default()));
    let cursor_resend = Arc::new(AtomicBool::new(false));
    let cursor_stop = Arc::new(AtomicBool::new(false));
    // Locked until the pipeline has positive evidence of the opposite.
    let screen_locked = Arc::new(AtomicBool::new(true));
    // The current pipeline's first keyframe was written: the receiver shows
    // what input lands on. Input needs that, a pipeline and no lock.
    let mut shown = false;
    let mut pipelines = 0u32;
    // What the receiver shows while Windows is locked.
    let mut lock_watch = LockWatch::new(BLACK_DEADLINE);
    let mut input_released = false;
    let mut cursor_handle: Option<JoinHandle<()>> = None;
    let mut injector: Option<Injector> = None;
    // The streamed monitor, as input and the pointer know it.
    let mut shows: Option<Monitor> = None;
    let mut pipeline: Option<Pipeline> = None;
    let mut plans: Plans<DesktopPlan> = Plans::new(HELLO_DEBOUNCE);
    let mut capture_fps = 0.0;
    let mut display_job: Option<JoinHandle<()>> = None;
    let mut device_name = String::from("device");
    // What the current pipeline streams, and what `streamConfig` last said.
    let mut stream_cfg: Option<StreamConfig> = None;
    let mut announced: Option<StreamConfig> = None;
    // Pipeline failures since the last keyframe went out.
    let mut failures = 0u32;
    // What the receiver last said, and what to plan for it.
    let mut said: Option<Hello> = None;
    let mut limits = opts.desktop;
    if follow {
        let cap = limits.max_fps.unwrap_or(link::MAX_FPS);
        limits.max_fps = Some(cap.min(link::MAX_FPS));
    }
    let plan_for = |h: &Hello| {
        let hevc = opts.hevc
            && !opts.software_encoder
            && !hevc_broke.load(Ordering::Relaxed)
            && video::encodes_hevc();
        crate::plan::plan(h, &limits, hevc)
    };
    // Reported once the first keyframe is written.
    let mut streaming: Option<Status> = None;

    let mut pending = session.handle(clock.now(), SenderEvent::Connected);
    let outcome = 'outer: loop {
        if stop.load(Ordering::Relaxed) {
            break Outcome::Stopped;
        }
        // Execute what the session asked for.
        for action in pending.drain(..) {
            match action {
                // Nothing reaches a receiver before its hello passed: any
                // byte would make it adopt this sender (§1).
                SenderAction::Send(_) if greeted.is_none() => {}
                SenderAction::Send(bytes) => {
                    queued.fetch_add(bytes.len(), Ordering::Relaxed);
                    given += bytes.len() as u64;
                    let _ = wtx.send((bytes, Out::Control));
                }
                SenderAction::SendCursorDatagram(d) => {
                    if let (Some(u), Some(ip), Some(port)) = (&udp, peer, session.cursor_udp_port())
                        && let Err(e) = u.send_to(&d, (ip, port))
                    {
                        debug!("cursor datagram to {ip}:{port}: {e}");
                    }
                }
                SenderAction::Hello(h) => {
                    // A receiver that is still connected to another sender
                    // greets a newcomer twice: provisionally, then again once
                    // the newcomer has proved itself and is adopted.
                    hellos += 1;
                    if hellos == 2 && connected_at.elapsed() < Duration::from_millis(500) {
                        *rival = true;
                        debug!("the receiver was connected to another sender");
                    }
                    // Every hello, before the welcome that follows it.
                    if !target.accepts(h.id.as_deref()) {
                        break 'outer Outcome::WrongReceiver(h.id.clone());
                    }
                    // Which receiver is on this cable, before the display is
                    // prepared (that may wait for a screen).
                    if hellos == 1
                        && let (Some(cable), Some(receiver), Some(f)) = (cable, &h.id, &opts.status)
                    {
                        f(Status::Identified {
                            receiver: receiver.clone(),
                            cable: cable.to_string(),
                        });
                    }
                    *greeted = Some(h.id.clone());
                    keeper.hold();
                    device_name = h.device.clone().unwrap_or_else(|| "device".into());
                    info!(
                        "hello from {} ({}), pv {}",
                        h.device.as_deref().unwrap_or("receiver"),
                        h.id.as_deref().unwrap_or("-"),
                        h.pv.unwrap_or(1)
                    );
                    // Beside the video, so not over the cable (§6.9). A
                    // repeated hello keeps the flow it has.
                    let port = h
                        .audio_port
                        .and_then(|p| u16::try_from(p).ok())
                        .filter(|&p| p > 0 && opts.sound && !usb);
                    if port != sound.as_ref().map(|(p, _)| *p) {
                        drop(sound.take());
                        if let (Some(port), Some(ip), Ok(local)) = (port, peer, stream.local_addr())
                        {
                            match Sound::start(local.ip(), (ip, port).into()) {
                                Ok(s) => sound = Some((port, s)),
                                Err(e) => warn!("no sound: {e:#}"),
                            }
                        }
                    }
                    let planned = plan_for(&h);
                    said = Some(h);
                    match planned {
                        Ok(p) => {
                            info!("plan: {p}");
                            // Other capabilities (a smaller decoder, say):
                            // the old stream stops now, not after the
                            // debounce; the new plan's pipeline starts with
                            // a keyframe. The same plan again (provisional,
                            // then full hello) keeps streaming.
                            if plans.hello(p, Instant::now()) && pipeline.take().is_some() {
                                info!("video paused until the display for the new plan is ready");
                            }
                        }
                        Err(e) => {
                            error!("cannot stream to this receiver: {e}");
                            break 'outer Outcome::NoScreen {
                                why: format!("cannot stream to this receiver: {e}"),
                                capture: false,
                            };
                        }
                    }
                }
                SenderAction::RequestKeyframe => force_idr.store(true, Ordering::Relaxed),
                input @ (SenderAction::Touch(_)
                | SenderAction::Scroll(_)
                | SenderAction::Pencil(_)
                | SenderAction::Proximity(_)
                | SenderAction::Hardware(_)) => {
                    let live =
                        pipeline.is_some() && shown && !screen_locked.load(Ordering::Relaxed);
                    if let Some(i) = injector.as_mut().filter(|_| live) {
                        match input {
                            SenderAction::Touch(t) => i.touch(&t),
                            SenderAction::Scroll(s) => i.scroll(&s),
                            SenderAction::Pencil(p) => i.pencil(&p),
                            SenderAction::Proximity(p) => i.proximity(&p),
                            SenderAction::Hardware(h) => i.hardware(&h),
                            _ => {}
                        }
                    }
                }
                SenderAction::Stats(v) => info!("PHONE-STATS {v}"),
                SenderAction::AudioStats(v) => info!("AUDIO-STATS {v}"),
                SenderAction::ReceiverSleeping => break 'outer Outcome::Sleeping,
                SenderAction::ReceiverClosing => break 'outer Outcome::Closing,
                SenderAction::Close(CloseReason::Timeout) => {
                    warn!("receiver silent for over 5 s");
                    break 'outer Outcome::Lost;
                }
                SenderAction::Close(r) => {
                    warn!("closing: {r:?}");
                    break 'outer Outcome::Lost;
                }
                SenderAction::Warn(w) => warn!("{w}"),
            }
        }
        if queued.load(Ordering::Relaxed) > MAX_QUEUED {
            warn!("the receiver stopped reading; reconnecting");
            break Outcome::Lost;
        }
        // Prepare the display off this thread (see SharedDisplay), one plan
        // at a time.
        if display_job.is_none()
            && let Some(plan) = plans.next(Instant::now())
        {
            drop(pipeline.take());
            display_job = Some(prepare_display(
                backend.clone(),
                plan,
                opts.sizing,
                tx.clone(),
            ));
            continue;
        }

        let timeout = plans
            .deadline()
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_millis(100))
            .min(Duration::from_millis(100))
            // A held key repeats on time.
            .min(
                injector
                    .as_ref()
                    .and_then(Injector::due_in)
                    .unwrap_or(Duration::MAX),
            );
        let got = rx.recv_timeout(timeout);
        // After the wait: it stamps `snd` and answers pings.
        let now = clock.now();
        pending = match got {
            Ok(Event::Bytes(b)) => session.handle(now, SenderEvent::Bytes(&b)),
            Ok(Event::Display { plan, result }) => {
                if let Some(h) = display_job.take() {
                    let _ = h.join();
                }
                // Superseded while it was being prepared (e.g. rotation, a
                // lower decoder limit): the wanted plan is prepared next.
                if !plans.prepared(plan) {
                    debug!("display ready for a superseded plan; preparing the wanted one");
                    continue;
                }
                let monitor = match result {
                    Ok(r) => r,
                    Err(e) => {
                        error!("display: {e}");
                        break Outcome::NoScreen {
                            why: e,
                            capture: false,
                        };
                    }
                };
                let (sw, sh) = fit_stream(monitor.size(), (plan.stream.width, plan.stream.height));
                let fps = crate::rate::stream_fps(
                    plan.stream.fps,
                    crate::display::refresh_hz(&monitor.device_name),
                    opts.software_encoder.then_some(video::SOFTWARE_MAX_FPS),
                );
                if fps < plan.stream.fps {
                    info!(
                        "{} fps instead of the planned {}: the limit of {} or the encoder",
                        fps, plan.stream.fps, monitor.device_name
                    );
                }
                let bitrate = opts.bitrate.unwrap_or_else(|| {
                    let b = default_bitrate(sw, sh, fps, usb);
                    if opts.power_saving {
                        (b as f64 * POWER_SAVING_BITRATE) as u32
                    } else {
                        b
                    }
                });
                advice = Arc::new(if follow {
                    // A new pipeline keeps what was learned about the link.
                    let ceiling = opts.bitrate.unwrap_or(bitrate.min(link::CEILING));
                    let link = link.get_or_insert_with(|| {
                        info!(
                            "the receiver is beyond this network: up to {fps} fps and {:.0} \
                             Mbit/s, as the link allows",
                            f64::from(ceiling) / 1e6
                        );
                        Link::new(ceiling, Instant::now())
                    });
                    Advice::following(link.bitrate(), ceiling)
                } else {
                    Advice::fixed(bitrate)
                });
                if opts.power_saving {
                    info!(
                        "battery saver: {fps} fps cap, {:.1} Mbit/s, fastest encoder preset",
                        bitrate as f64 / 1e6
                    );
                }
                info!(
                    "streaming {} {} ({}x{} at {:?}) as {sw}x{sh}@{fps}",
                    monitor.device_name,
                    monitor.friendly,
                    monitor.size().0,
                    monitor.size().1,
                    (monitor.rect.left, monitor.rect.top)
                );
                streaming = Some(Status::Streaming {
                    device: device_name.clone(),
                    receiver: greeted.clone().flatten(),
                    usb,
                    cable: cable.map(str::to_owned),
                    extended: looks_virtual(&monitor),
                    source: crate::monitor::label(&monitor),
                    width: monitor.size().0,
                    height: monitor.size().1,
                    desktop: {
                        let d = default_desktop(&plan);
                        (d.width, d.height, d.scale)
                    },
                });
                // Announced once the encoder says what rate it really runs at.
                let cfg = StreamConfig {
                    codec: plan.stream.codec.into(),
                    width: sw,
                    height: sh,
                    frames_per_second: fps,
                };
                if stream_cfg.as_ref() != Some(&cfg) {
                    announced = None;
                }
                stream_cfg = Some(cfg);
                *cursor_rect.lock().unwrap() = monitor.rect;
                shows = Some(monitor.clone());
                cursor_resend.store(true, Ordering::Relaxed);
                match injector.as_mut() {
                    Some(i) => i.set_monitor(&monitor),
                    None => injector = Some(Injector::new(&monitor, opts.command_is_control)),
                }
                if cursor_handle.is_none() {
                    let (r, s, st, l, t) = (
                        cursor_rect.clone(),
                        cursor_resend.clone(),
                        cursor_stop.clone(),
                        screen_locked.clone(),
                        tx.clone(),
                    );
                    let poll = Duration::from_millis(if opts.power_saving { 16 } else { 8 });
                    cursor_handle = Some(std::thread::spawn(move || {
                        cursor_thread(r, s, st, l, t, poll)
                    }));
                }
                force_idr.store(true, Ordering::Relaxed);
                shown = false;
                pipelines += 1;
                pipeline = Some(Pipeline::start(
                    monitor.device_name.clone(),
                    crate::plan::codec(&plan),
                    sw,
                    sh,
                    fps,
                    advice.clone(),
                    opts.software_encoder,
                    opts.power_saving,
                    force_idr.clone(),
                    in_flight.clone(),
                    screen_locked.clone(),
                    tx.clone(),
                ));
                Vec::new()
            }
            Ok(Event::Eof(why)) => {
                info!("link closed: {why}");
                break Outcome::Lost;
            }
            Ok(Event::LockUncovered) => break Outcome::Locked,
            Ok(Event::PipelineFailed { why, encoder }) => {
                drop(pipeline.take());
                // HEVC that never gave this receiver a picture: H.264 may.
                let hevc = stream_cfg.as_ref().is_some_and(|c| c.codec == HEVC);
                if encoder && hevc && !shown {
                    hevc_broke.store(true, Ordering::Relaxed);
                    if let Some(Ok(p)) = said.as_ref().map(plan_for) {
                        warn!("{why}; using H.264 instead");
                        info!("plan: {p}");
                        plans.hello(p, Instant::now());
                        plans.stopped(Instant::now());
                        continue;
                    }
                }
                failures += 1;
                if failures >= MAX_PIPELINE_FAILURES {
                    error!("capture/encode: {why}; giving up");
                    break Outcome::NoScreen {
                        why: format!("capture/encode: {why}"),
                        capture: true,
                    };
                }
                warn!("capture/encode: {why}; preparing the display again");
                plans.stopped(Instant::now() + Duration::from_millis(500) * failures);
                Vec::new()
            }
            Ok(Event::Resumed) => {
                drop(pipeline.take());
                plans.stopped(Instant::now());
                Vec::new()
            }
            // Late frames of a pipeline that was stopped (an old plan).
            Ok(Event::Encoded { .. }) if pipeline.is_none() => {
                in_flight.fetch_sub(1, Ordering::Relaxed);
                Vec::new()
            }
            Ok(Event::Encoded {
                annexb,
                idr,
                cap_ms,
                black,
            }) => {
                let actions = session.push_encoded_frame(now, &annexb, idr, Some(cap_ms));
                if actions.is_empty() {
                    in_flight.fetch_sub(1, Ordering::Relaxed);
                }
                let out = Out::Video {
                    keyframe: idr.then_some(pipelines),
                    black,
                };
                for a in actions {
                    if let SenderAction::Send(bytes) = a {
                        queued.fetch_add(bytes.len(), Ordering::Relaxed);
                        given += bytes.len() as u64;
                        let _ = wtx.send((bytes, out));
                    }
                }
                Vec::new()
            }
            // Earlier pipelines' keyframes say nothing about this one.
            Ok(Event::Shown(n)) if n != pipelines || pipeline.is_none() => Vec::new(),
            Ok(Event::Showing { black }) => {
                lock_watch.written(black);
                Vec::new()
            }
            Ok(Event::Shown(_)) => {
                failures = 0;
                *streamed = true;
                shown = true;
                if let (Some(st), Some(f)) = (streaming.take(), &opts.status) {
                    f(st);
                }
                Vec::new()
            }
            Ok(Event::EncoderReady { fps }) => match &stream_cfg {
                // Before the encoder's first frame, and again only if a
                // rebuilt encoder runs at another rate (§6.2).
                Some(cfg) => {
                    let cfg = StreamConfig {
                        frames_per_second: crate::rate::stream_fps(
                            cfg.frames_per_second,
                            None,
                            Some(fps),
                        ),
                        ..cfg.clone()
                    };
                    if announced.as_ref() == Some(&cfg) {
                        Vec::new()
                    } else {
                        announced = Some(cfg.clone());
                        vec![session.stream_config(cfg)]
                    }
                }
                None => Vec::new(),
            },
            Ok(Event::PipelineFps(f)) => {
                capture_fps = f;
                // Not only when the queue runs dry (the timeout below): while
                // streaming it rarely does, and the receiver saw 0 fps.
                session.set_health(Ping {
                    cap_fps: Some(capture_fps),
                    pending: Some(in_flight.load(Ordering::Relaxed) as f64),
                    ..Default::default()
                });
                debug!(
                    "capture {f:.1} fps, {} frames sent",
                    session.counters.video_frames
                );
                Vec::new()
            }
            // Replaceable: skipped while the link is behind (the next
            // position, or the 500 ms repeat, carries the latest).
            Ok(Event::Cursor(_)) if queued.load(Ordering::Relaxed) > CURSOR_SKIP => Vec::new(),
            Ok(Event::Cursor(p)) => session.cursor(now, p.x, p.y, p.visible),
            Ok(Event::CursorImg(img)) => {
                if session.ready_for_video() {
                    vec![session.cursor_image(img)]
                } else {
                    Vec::new()
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                session.set_health(Ping {
                    cap_fps: Some(capture_fps),
                    pending: Some(in_flight.load(Ordering::Relaxed) as f64),
                    ..Default::default()
                });
                session.handle(now, SenderEvent::Tick)
            }
            Err(RecvTimeoutError::Disconnected) => break Outcome::Lost,
        };
        // A busy queue never times out: tick on every event so pings and
        // the liveness check stay on schedule (the session pings only when due).
        let mut t = session.handle(clock.now(), SenderEvent::Tick);
        pending.append(&mut t);
        // No input reaches a locked desktop, or one the receiver does not
        // show (no video, or not yet); held contacts are lifted.
        let live = pipeline.is_some() && shown && !screen_locked.load(Ordering::Relaxed);
        match (!live, input_released) {
            (true, false) => {
                if let Some(i) = injector.as_mut() {
                    i.release();
                }
                input_released = true;
            }
            (false, true) => input_released = false,
            _ => {}
        }
        if live && let Some(i) = injector.as_mut() {
            i.tick();
        }
        if let Some(l) = link.as_mut().filter(|l| l.due(Instant::now()))
            && let Some(counters) = tcp_info::counters(&stream)
            && let Some(news) = l.look(Instant::now(), given, counters, &advice)
        {
            info!("{news}");
        }
        if lock_checked.elapsed() >= LOCK_POLL {
            lock_checked = Instant::now();
            if lock_watch.check(console::screen_locked(), pipeline.is_some(), lock_checked) {
                info!("Windows locked and the receiver still shows the desktop; disconnecting");
                break Outcome::Locked;
            }
        }
        if greeted.is_none() && connected_at.elapsed() >= HELLO_TIMEOUT {
            warn!("no hello within {HELLO_TIMEOUT:?}; hanging up");
            break Outcome::Lost;
        }
        if active_checked.elapsed() >= Duration::from_secs(1) {
            active_checked = Instant::now();
            if !console::session_is_active() {
                info!("another Windows user is at the screen; disconnecting");
                break Outcome::Inactive;
            }
            // Other screens come and go, and the user arranges them: the
            // same monitor is then elsewhere on the desktop.
            if let Some(m) = &mut shows
                && let Some((x, y)) = crate::display::position(&m.device_name)
                && (x, y) != (m.rect.left, m.rect.top)
            {
                let (w, h) = m.size();
                m.rect = Rect {
                    left: x,
                    top: y,
                    right: x + w as i32,
                    bottom: y + h as i32,
                };
                *cursor_rect.lock().unwrap() = m.rect;
                cursor_resend.store(true, Ordering::Relaxed);
                if let Some(i) = injector.as_mut() {
                    i.set_monitor(m);
                }
            }
        }
    };

    session.handle(clock.now(), SenderEvent::Disconnected);
    // The receiver lets go now, and its grace period runs from now, not
    // after the display work below. Any session may have left the display up.
    let _ = stream.shutdown(std::net::Shutdown::Both);
    keeper.gone();
    if let Some(h) = display_job {
        let _ = h.join();
    }
    drop(pipeline);
    cursor_stop.store(true, Ordering::Relaxed);
    if let Some(h) = cursor_handle {
        let _ = h.join();
    }
    drop(injector);
    drop(sound);
    drop(wtx);
    let _ = writer_thread.join();
    Ok(outcome)
}

mod lock;
#[cfg(all(test, not(windows)))]
mod loopback;
mod plans;
use lock::LockWatch;
use plans::Plans;

#[cfg(test)]
mod tests {
    use super::*;
    use opendisplay_proto::ControlMessage;

    fn plan_for(json: &str) -> DesktopPlan {
        let Ok(ControlMessage::Hello(h)) = ControlMessage::parse(json.as_bytes()) else {
            panic!("{json}")
        };
        let opts = DesktopOptions {
            scale: crate::desktop::ScalePolicy::Mac,
            max_fps: None,
        };
        crate::desktop::plan(&h, &opts).unwrap()
    }

    #[test]
    fn windows_scale_never_exceeds_the_receivers_density() {
        let ipad = plan_for(
            r#"{"type":"hello","pixelsWide":2224,"pixelsHigh":1668,"scale":2,"panel":{"pixelsWide":2224,"pixelsHigh":1668,"scale":2},"pv":3}"#,
        );
        assert_eq!(windows_scale(&ipad), 2.0);
        let iphone = plan_for(
            r#"{"type":"hello","pixelsWide":2556,"pixelsHigh":1179,"scale":3,"panel":{"pixelsWide":2556,"pixelsHigh":1179,"scale":3},"pv":3}"#,
        );
        assert_eq!(windows_scale(&iphone), 2.0);
        let android = plan_for(
            r#"{"type":"hello","pixelsWide":2000,"pixelsHigh":1200,"scale":1.5,"panel":{"pixelsWide":2000,"pixelsHigh":1200,"scale":1.5},"device":"Android tablet","pv":3}"#,
        );
        assert_eq!(android.output.scale, 2.0);
        assert_eq!(windows_scale(&android), 1.5);
    }
}
