//! One monitor's picture as H.264 or HEVC: Desktop Duplication -> GPU colour
//! conversion -> Media Foundation encoder. The session drives it through this
//! small surface (tests stand in for it with `fake::video`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_IDENTITY;

use crate::annexb::{Codec, Encoded, EncoderTrouble};
use crate::capture::{self, Capturer, Gpu, Grab};
use crate::encoder::{Converter, Encoder, hardware_encoder_names};
pub use crate::encoder::{EncoderConfig, SOFTWARE_MAX_FPS};
use crate::rate::overlap;

pub struct Video {
    cap: Capturer,
    conv: Converter,
    enc: Encoder,
    codec: Codec,
    /// The rate the encoder runs at (the software encoder caps it).
    pub fps: u32,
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
        Ok(Self {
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
        Ok(matches!(self.cap.grab(timeout_ms)?, Grab::New))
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
        let nv12 = self.conv.convert(&self.cap.frame)?;
        self.enc
            .submit(&nv12, idr, stamp)
            .context(EncoderTrouble(self.codec))
    }

    /// The access units that are out by now.
    pub fn encoded(&mut self) -> Result<Vec<Encoded>> {
        self.enc.collect().context(EncoderTrouble(self.codec))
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
