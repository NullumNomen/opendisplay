//! One monitor's picture as H.264 or HEVC: Desktop Duplication -> GPU colour
//! conversion -> Media Foundation encoder. The session drives it through this
//! small surface (tests stand in for it with `fake::video`).

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::Win32::Graphics::Direct3D11::{D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Query};
use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_IDENTITY;

use crate::annexb::{Codec, Encoded, EncoderTrouble};
use crate::capture::{self, Capturer, Gpu, Grab};
use crate::encoder::{Converter, Encoder, hardware_encoder_names};
pub use crate::encoder::{EncoderConfig, SOFTWARE_MAX_FPS};
use crate::rate::overlap;
use crate::timing::Timings;

pub struct Video {
    cap: Capturer,
    conv: Converter,
    enc: Encoder,
    codec: Codec,
    /// The rate the encoder runs at (the software encoder caps it).
    pub fps: u32,
    /// With a debug log: where the time goes.
    watch: Option<Stopwatch>,
}

/// `Timings`, with the GPU asked when it is done with a conversion.
pub struct Stopwatch {
    timings: Timings,
    gpu: Gpu,
    /// The conversions the GPU works on, oldest first.
    running: VecDeque<ID3D11Query>,
    spare: Vec<ID3D11Query>,
}

impl Stopwatch {
    pub fn new(gpu: &Gpu) -> Self {
        Self {
            timings: Timings::default(),
            gpu: Gpu {
                device: gpu.device.clone(),
                context: gpu.context.clone(),
                adapter: gpu.adapter.clone(),
                luid: gpu.luid,
            },
            running: VecDeque::new(),
            spare: Vec::new(),
        }
    }

    pub fn image(&mut self, age: Option<Duration>) {
        self.timings.image(Instant::now(), age);
    }

    /// The conversion for the frame `stamp` was handed to the GPU, begun at
    /// `since`. Call it before anything else goes there.
    pub fn converting(&mut self, since: Instant, stamp: f64) {
        self.timings.given(since, stamp);
        let query = self.spare.pop().or_else(|| {
            let desc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_EVENT,
                MiscFlags: 0,
            };
            let mut q = None;
            unsafe { self.gpu.device.CreateQuery(&desc, Some(&mut q)).ok()? };
            q
        });
        // Without one, this and later frames are only not split up.
        if let Some(q) = query {
            unsafe { self.gpu.context.End(&q) };
            self.running.push_back(q);
        }
    }

    /// Ask the GPU. As exact as it is called often.
    pub fn look(&mut self) {
        while let Some(q) = self.running.front() {
            let mut done = windows::core::BOOL(0);
            let size = size_of_val(&done) as u32;
            let r = unsafe {
                self.gpu
                    .context
                    .GetData(q, Some((&raw mut done).cast()), size, 0)
            };
            if r.is_ok() && !done.as_bool() {
                return;
            }
            self.timings.converted(Instant::now());
            self.spare.extend(self.running.pop_front());
        }
    }

    pub fn out(&mut self, stamp: f64) {
        self.timings.out(Instant::now(), stamp);
    }

    pub fn take_report(&mut self) -> Option<String> {
        self.timings.take_report()
    }
}

impl Video {
    /// Capture `device_name` (`\\.\DISPLAYn`) and encode it as `cfg` says.
    pub fn open(device_name: &str, cfg: &EncoderConfig) -> Result<Self> {
        let cap = Capturer::new(device_name)?;
        let conv = Converter::new(
            &cap.gpu,
            cap.width,
            cap.height,
            cfg.width,
            cfg.height,
            cfg.fps,
            cap.rotation,
        )?;
        warn_if_discrete(&cap.gpu);
        let enc = Encoder::new(&cap.gpu, cfg).context(EncoderTrouble(cfg.video))?;
        info!(
            "capturing {device_name} {}x{} on {} -> {} {}x{} @{} {:.1} Mbit/s",
            cap.width,
            cap.height,
            cap.gpu.adapter,
            enc.name,
            cfg.width,
            cfg.height,
            enc.fps,
            cfg.bitrate as f64 / 1e6
        );
        let watch = tracing::enabled!(tracing::Level::DEBUG).then(|| Stopwatch::new(&cap.gpu));
        Ok(Self {
            watch,
            fps: enc.fps,
            cap,
            conv,
            enc,
            codec: cfg.video,
        })
    }

    /// Wait up to `timeout_ms` for a new desktop image; whether one came.
    /// An error means the duplication is gone: open a new `Video`.
    pub fn grab(&mut self, timeout_ms: u32) -> Result<bool> {
        let new = matches!(self.cap.grab(timeout_ms)?, Grab::New);
        if new && let Some(w) = &mut self.watch {
            w.image(self.cap.age());
        }
        Ok(new)
    }

    /// Where the time went since the last call, for the debug log.
    pub fn take_timing(&mut self) -> Option<String> {
        self.watch.as_mut()?.take_report()
    }

    /// New images since the last call, and the desktop updates they carry:
    /// more updates than images means some came too fast to be seen.
    pub fn take_seen(&mut self) -> (u32, u32) {
        std::mem::take(&mut self.cap.seen)
    }

    /// Whether there is an image to encode yet.
    pub fn have_frame(&self) -> bool {
        self.cap.have_frame
    }

    /// Whether the encoder has room for another image.
    pub fn can_encode(&mut self) -> bool {
        match self.enc.pending() {
            0 => true, // `encode` waits for the encoder's first request
            n => n < overlap(self.fps) && self.enc.can_take(),
        }
    }

    /// Images in the encoder that `encoded` will give.
    pub fn pending(&mut self) -> usize {
        self.enc.pending()
    }

    /// Give the latest image to the encoder. `stamp` comes back with it.
    pub fn encode(&mut self, idr: bool, stamp: f64) -> Result<()> {
        let since = Instant::now();
        let nv12 = self.conv.convert(&self.cap.frame)?;
        if let Some(w) = &mut self.watch {
            w.converting(since, stamp);
        }
        self.enc
            .submit(&nv12, idr, stamp)
            .context(EncoderTrouble(self.codec))
    }

    /// The access units that are out by now.
    pub fn encoded(&mut self) -> Result<Vec<Encoded>> {
        if let Some(w) = &mut self.watch {
            w.look();
        }
        let out = self.enc.collect().context(EncoderTrouble(self.codec))?;
        if let Some(w) = &mut self.watch {
            out.iter().for_each(|e| w.out(e.stamp));
        }
        Ok(out)
    }

    /// Spend `bitrate` from the next frame on.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        self.enc.set_bitrate(bitrate);
    }

    /// Whether the encoder dropped an output it could not make conform
    /// (§5.1) since the last call: the receiver needs a keyframe.
    pub fn wants_keyframe(&mut self) -> bool {
        self.enc.take_wants_keyframe()
    }
}

/// Whether a GPU of this PC encodes HEVC. Asked of Windows once.
pub fn encodes_hevc() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    // On a thread of its own: Media Foundation needs COM on the asking one.
    *ANSWER.get_or_init(|| {
        std::thread::spawn(|| {
            let Ok(_runtime) = Runtime::start() else {
                return false;
            };
            capture::adapters()
                .iter()
                .any(|(_, luid)| !hardware_encoder_names(Codec::Hevc, *luid).is_empty())
        })
        .join()
        .unwrap_or(false)
    })
}

/// Encode a black picture at the stream size on the GPU that scans out
/// `device_name`, without Desktop Duplication (which the lock screen
/// denies). Returns the encoder's rate and what it produced for up to a few
/// submissions, stopping at the first keyframe.
pub fn black_keyframe(device_name: &str, cfg: &EncoderConfig) -> Result<(u32, Vec<Encoded>)> {
    let gpu = capture::output_gpu(device_name)?;
    let black = capture::black_frame(&gpu, cfg.width, cfg.height)?;
    let mut conv = Converter::new(
        &gpu,
        cfg.width,
        cfg.height,
        cfg.width,
        cfg.height,
        cfg.fps,
        DXGI_MODE_ROTATION_IDENTITY,
    )?;
    let mut enc = Encoder::new(&gpu, cfg)?;
    let mut out = Vec::new();
    // An asynchronous hardware encoder can hold the first frames back.
    for i in 0..8 {
        let nv12 = conv.convert(&black)?;
        out.extend(enc.encode(&nv12, i == 0)?);
        if out.iter().any(|e| e.idr) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs_f64(1.0 / enc.fps as f64));
    }
    Ok((enc.fps, out))
}

/// A virtual monitor rendered on the discrete GPU keeps it awake (and the
/// driver picks the GPU with the most memory unless told otherwise).
fn warn_if_discrete(gpu: &Gpu) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if let Some((name, luid)) = capture::power_saving_adapter()
        && !capture::same_luid(luid, gpu.luid)
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        warn!(
            "the screen being streamed renders on {}, not on the power-saving {name}; \
             run `od-sender install-driver` again to move the virtual monitor to {name}",
            gpu.adapter
        );
    }
}

/// COM and Media Foundation for a thread (see `encoder::Runtime`).
pub use crate::encoder::Runtime;

#[cfg(test)]
mod tests {
    use std::io::Write;

    use windows::Win32::Foundation::{HMODULE, LUID};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    };

    use super::*;

    /// With Windows' software GPU, which every PC has: whatever it says to a
    /// higher priority, the device works on, and the stopwatch hears from it.
    #[test]
    fn the_device_works_on_after_the_priority_and_tells_when_it_is_done() {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
        }
        let gpu = Gpu {
            device: device.unwrap(),
            context: context.unwrap(),
            adapter: "WARP".into(),
            luid: LUID::default(),
        };
        crate::gpu_priority::apply(&gpu.device);
        let status = crate::gpu_priority::status();
        assert!(status.contains("GPU priority"), "{status}");
        // Past the test harness, which hides what a passing test prints.
        let _ = writeln!(std::io::stderr(), "this PC: {status}");

        let mut w = Stopwatch::new(&gpu);
        for stamp in [1.0, 2.0] {
            w.image(Some(Duration::from_millis(1)));
            w.converting(Instant::now(), stamp);
        }
        let give_up = Instant::now() + Duration::from_secs(10);
        while !w.running.is_empty() && Instant::now() < give_up {
            w.look();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((w.running.len(), w.spare.len()), (0, 2));
        w.out(1.0);
        w.out(2.0);
        let text = w.take_report().unwrap();
        assert!(text.contains("of 2 frames"), "{text}");
        assert!(!text.contains("without a conversion time"), "{text}");
    }
}
