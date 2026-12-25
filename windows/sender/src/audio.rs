//! The PC's sound as packets of the audio side channel (PROTOCOL.md §6.9):
//! 10 ms of Opus each, over UDP beside the video. Capture is in `sound`; no
//! Windows API here, so it unit-tests anywhere.

use std::ffi::c_int;

use anyhow::{Result, bail};
use unsafe_libopus::{
    OPUS_APPLICATION_RESTRICTED_LOWDELAY, OPUS_OK, OPUS_SET_BITRATE_REQUEST, OpusEncoder,
    opus_encode_float, opus_encoder_create, opus_encoder_ctl, opus_encoder_destroy,
};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples of each channel in a packet: 10 ms.
const FRAME: usize = 480;
const BITRATE: i32 = 128_000;
/// The most one packet may take, so that it stays one datagram anywhere.
const MAX_PAYLOAD: usize = 1200;
/// Quieter than this is silence.
const SILENCE: f32 = 0.00002;
/// After this many silent packets (a second) nothing is sent until there is
/// sound again.
const SILENT_PACKETS: u32 = 100;
/// The capture gives nothing at all while nothing plays; after this long the
/// time is filled with silence.
const IDLE_MS: f64 = 40.0;

struct Opus(*mut OpusEncoder);

// The encoder is plain memory, used through `&mut` only.
unsafe impl Send for Opus {}

impl Opus {
    fn new() -> Result<Self> {
        let mut error: c_int = 0;
        let e = unsafe {
            opus_encoder_create(
                SAMPLE_RATE as i32,
                CHANNELS as c_int,
                OPUS_APPLICATION_RESTRICTED_LOWDELAY,
                &mut error,
            )
        };
        if e.is_null() || error != OPUS_OK {
            bail!("the Opus encoder did not start ({error})");
        }
        let e = Self(e);
        if unsafe { opus_encoder_ctl!(e.0, OPUS_SET_BITRATE_REQUEST, BITRATE) } != OPUS_OK {
            bail!("the Opus encoder refused {BITRATE} bit/s");
        }
        Ok(e)
    }

    fn encode(&mut self, frame: &[f32; FRAME * CHANNELS]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; MAX_PAYLOAD];
        let n = unsafe {
            opus_encode_float(
                self.0,
                frame.as_ptr(),
                FRAME as c_int,
                out.as_mut_ptr(),
                MAX_PAYLOAD as i32,
            )
        };
        out.truncate(usize::try_from(n).ok().filter(|&n| n > 0)?);
        Some(out)
    }
}

impl Drop for Opus {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.0) };
    }
}

/// One datagram (§6.9), big-endian.
fn datagram(sequence: u32, pts_ms: f64, pauses_after: bool, payload: &[u8]) -> Vec<u8> {
    const OPUS: u8 = 1;
    let mut d = Vec::with_capacity(16 + payload.len());
    d.extend([OPUS, u8::from(pauses_after), CHANNELS as u8, 0]);
    d.extend(sequence.to_be_bytes());
    d.extend(pts_ms.to_be_bytes());
    d.extend(payload);
    d
}

/// Cuts captured sound into packets.
pub struct Packets {
    opus: Opus,
    frame: [f32; FRAME * CHANNELS],
    /// Samples of each channel in `frame`.
    filled: usize,
    /// Capture time of the first sample in `frame`, on the clock the video
    /// frames are stamped with.
    frame_ms: f64,
    /// Capture time of the end of what was taken so far.
    end_ms: f64,
    /// Silent packets in a row; `SILENT_PACKETS`: paused.
    silent: u32,
    sequence: u32,
}

impl Packets {
    pub fn new() -> Result<Self> {
        Ok(Self {
            opus: Opus::new()?,
            frame: [0.0; FRAME * CHANNELS],
            filled: 0,
            frame_ms: 0.0,
            end_ms: 0.0,
            silent: SILENT_PACKETS,
            sequence: 0,
        })
    }

    fn paused(&self) -> bool {
        self.silent >= SILENT_PACKETS
    }

    /// Interleaved stereo samples, the first captured at `start_ms`. Returns
    /// the datagrams to send now.
    pub fn sound(&mut self, samples: &[f32], start_ms: f64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if start_ms - self.end_ms > IDLE_MS {
            if self.paused() {
                // What is left from before the pause is long past.
                self.filled = 0;
            } else {
                out = self.idle(start_ms + IDLE_MS);
            }
        }
        self.take(samples, start_ms, &mut out);
        out
    }

    /// Nothing was captured up to `now_ms`: silence, until the pause.
    pub fn idle(&mut self, now_ms: f64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while !self.paused() && now_ms - self.end_ms > IDLE_MS {
            let (quiet, from) = ([0.0; FRAME * CHANNELS], self.end_ms);
            self.take(&quiet, from, &mut out);
        }
        out
    }

    fn take(&mut self, samples: &[f32], start_ms: f64, out: &mut Vec<Vec<u8>>) {
        let per_ms = f64::from(SAMPLE_RATE) / 1000.0;
        let total = samples.len() / CHANNELS;
        let mut read = 0;
        while read < total {
            if self.filled == 0 {
                self.frame_ms = start_ms + read as f64 / per_ms;
            }
            let n = (total - read).min(FRAME - self.filled);
            self.frame[self.filled * CHANNELS..][..n * CHANNELS]
                .copy_from_slice(&samples[read * CHANNELS..][..n * CHANNELS]);
            self.filled += n;
            read += n;
            if self.filled == FRAME {
                self.filled = 0;
                out.extend(self.packet());
            }
        }
        self.end_ms = start_ms + total as f64 / per_ms;
    }

    fn packet(&mut self) -> Option<Vec<u8>> {
        // A sample that is not a number would spoil the encoder's state.
        for s in &mut self.frame {
            *s = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        // Encoded even in a pause: it starts again without a click.
        let payload = self.opus.encode(&self.frame)?;
        let silent = self.frame.iter().all(|s| s.abs() < SILENCE);
        if !silent {
            self.silent = 0;
        } else if self.paused() {
            return None;
        } else {
            self.silent += 1;
        }
        self.sequence = self.sequence.wrapping_add(1);
        Some(datagram(
            self.sequence,
            self.frame_ms,
            self.paused(),
            &payload,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unsafe_libopus::{opus_decode_float, opus_decoder_create, opus_decoder_destroy};

    /// `ms` of a 440 Hz tone from `from_ms` on.
    fn tone(from_ms: f64, ms: usize) -> Vec<f32> {
        (0..ms * 48)
            .flat_map(|i| {
                let t = from_ms / 1000.0 + i as f64 / 48_000.0;
                let s = (t * 440.0 * std::f64::consts::TAU).sin() as f32 * 0.5;
                [s, s]
            })
            .collect()
    }

    fn sequence(d: &[u8]) -> u32 {
        u32::from_be_bytes(d[4..8].try_into().unwrap())
    }

    fn pts(d: &[u8]) -> f64 {
        f64::from_be_bytes(d[8..16].try_into().unwrap())
    }

    #[test]
    fn the_layout_is_the_protocols() {
        let d = datagram(0x01020304, 1.5, true, &[9, 8]);
        assert_eq!(d[..8], [1, 1, 2, 0, 1, 2, 3, 4]);
        assert_eq!(d[8..16], 1.5f64.to_bits().to_be_bytes());
        assert_eq!(d[16..], [9, 8]);
    }

    #[test]
    fn packets_are_10_ms_whatever_the_capture_gives() {
        let mut p = Packets::new().unwrap();
        let sound = tone(0.0, 100);
        let mut out = Vec::new();
        let mut at = 0;
        // 441 samples at a time, as a 44.1 kHz device's 10 ms would be.
        for chunk in sound.chunks(441 * CHANNELS) {
            out.extend(p.sound(chunk, 1000.0 + at as f64 / 48.0));
            at += chunk.len() / CHANNELS;
        }
        assert_eq!(out.len(), 10);
        for (i, d) in out.iter().enumerate() {
            assert_eq!(sequence(d), i as u32 + 1);
            assert!(
                (pts(d) - 1000.0 - i as f64 * 10.0).abs() < 0.001,
                "{}",
                pts(d)
            );
            assert!(d.len() < 400, "128 kbit/s: {} bytes", d.len());
        }
    }

    #[test]
    fn it_decodes_to_the_same_tone() {
        let mut p = Packets::new().unwrap();
        let out = p.sound(&tone(0.0, 500), 0.0);
        let mut error = 0;
        let dec = unsafe { opus_decoder_create(48_000, 2, &mut error) };
        assert_eq!(error, OPUS_OK);
        let mut pcm = Vec::new();
        for d in &out {
            let mut buf = [0.0f32; FRAME * CHANNELS];
            let n = unsafe {
                opus_decode_float(
                    &mut *dec,
                    d[16..].as_ptr(),
                    (d.len() - 16) as i32,
                    buf.as_mut_ptr(),
                    FRAME as i32,
                    0,
                )
            };
            assert_eq!(n, FRAME as i32);
            pcm.extend(buf);
        }
        unsafe { opus_decoder_destroy(dec) };
        let left: Vec<f32> = pcm.iter().step_by(2).skip(4800).copied().collect();
        let crossings = left
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        let seconds = left.len() as f64 / 48_000.0;
        assert!(
            (crossings as f64 / seconds - 440.0).abs() < 5.0,
            "{crossings}"
        );
        let peak = left.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((0.45..0.55).contains(&peak), "{peak}");
    }

    #[test]
    fn a_second_of_silence_pauses_and_says_so() {
        let mut p = Packets::new().unwrap();
        assert!(p.sound(&[0.0; 9600], 0.0).is_empty(), "starts paused");
        assert_eq!(p.sound(&tone(100.0, 20), 100.0).len(), 2);
        // Windows gives nothing at all once the player stops.
        assert!(p.idle(130.0).is_empty());
        let mut quiet = Vec::new();
        for t in (140..3000).step_by(5) {
            quiet.extend(p.idle(f64::from(t)));
        }
        assert_eq!(quiet.len(), 100);
        let (last, before) = quiet.split_last().unwrap();
        assert_eq!(last[1], 1);
        assert!(before.iter().all(|d| d[1] == 0));
        // And again, numbered on.
        let again = p.sound(&tone(0.0, 10), 5000.0);
        assert_eq!(again.len(), 1);
        assert_eq!((again[0][1], sequence(&again[0])), (0, sequence(last) + 1));
        assert_eq!(pts(&again[0]), 5000.0);
    }

    #[test]
    fn a_short_gap_is_filled_so_that_time_goes_on() {
        let mut p = Packets::new().unwrap();
        p.sound(&tone(0.0, 20), 1000.0);
        let out = p.sound(&tone(0.0, 20), 1220.0);
        assert_eq!(out.len(), 22, "200 ms of silence, then the sound");
        assert!((pts(out.last().unwrap()) - 1230.0).abs() < 0.01);
    }

    #[test]
    fn samples_that_are_no_numbers_do_no_harm() {
        let mut p = Packets::new().unwrap();
        p.sound(&[f32::NAN; 960], 0.0);
        p.sound(&[f32::INFINITY; 960], 10.0);
        assert_eq!(p.sound(&tone(0.0, 10), 20.0).len(), 1);
    }
}
