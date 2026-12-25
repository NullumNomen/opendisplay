//! Captures what the PC plays (WASAPI loopback on the default output) and
//! sends it to the receiver (`audio`). On its own thread and its own UDP
//! socket: trouble here costs the sound and never the picture.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tracing::{debug, info, warn};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::audio::{CHANNELS, Packets, SAMPLE_RATE};

/// How often the capture is asked for more.
const POLL: Duration = Duration::from_millis(5);
/// How long Windows may hold captured sound for us.
const BUFFER_100NS: i64 = 2_000_000;

/// Sends the PC's sound until dropped.
pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// To the receiver's `hello.audioPort`, from the address the session has
    /// (the receiver only takes sound from there).
    pub fn start(from: std::net::IpAddr, to: SocketAddr) -> Result<Self> {
        let socket = UdpSocket::bind((from, 0))?;
        socket.connect(to)?;
        // Late sound is worth nothing: better lost than waited for.
        socket.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name("sound".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                }
                run(&socket, &s);
                unsafe { CoUninitialize() };
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(socket: &UdpSocket, stop: &AtomicBool) {
    let mut packets = match Packets::new() {
        Ok(p) => p,
        Err(e) => return warn!("no sound: {e:#}"),
    };
    let mut said = String::new();
    while !stop.load(Ordering::Relaxed) {
        // Ends when the output changes or goes away (headphones, HDMI).
        if let Err(e) = capture(socket, stop, &mut packets) {
            let why = format!("{e:#}");
            if why != said {
                info!("sound: {why}; trying again");
                said = why;
            }
            let until = Instant::now() + Duration::from_secs(1);
            while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
        } else {
            said.clear();
        }
    }
}

fn default_output(
    all: &IMMDeviceEnumerator,
) -> Result<(windows::Win32::Media::Audio::IMMDevice, String)> {
    unsafe {
        let d = all
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("no sound output on this PC")?;
        let id = d.GetId()?;
        let name = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as _));
        Ok((d, name))
    }
}

/// Now, on the performance counter's clock, in 100 ns.
fn counter_100ns() -> i64 {
    let (mut now, mut frequency) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    (i128::from(now) * 10_000_000 / i128::from(frequency.max(1))) as i64
}

fn wall_ms() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs_f64() * 1000.0
}

/// Capture the default output until it changes (`Ok`) or fails.
fn capture(socket: &UdpSocket, stop: &AtomicBool, packets: &mut Packets) -> Result<()> {
    let all: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let (device, id) = default_output(&all)?;
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    let align = (CHANNELS * size_of::<f32>()) as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(align),
        nBlockAlign: align,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let source: IAudioCaptureClient = unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_100NS,
                0,
                &format,
                None,
            )
            .context("capturing the sound output")?;
        let s = client.GetService()?;
        client.Start()?;
        s
    };
    info!("sound: sending what this PC plays");
    let mut looked = Instant::now();
    let mut heard = false;
    let mut samples: Vec<f32> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        while unsafe { source.GetNextPacketSize()? } > 0 {
            let (mut data, mut frames, mut flags, mut at) =
                (std::ptr::null_mut(), 0u32, 0u32, 0u64);
            unsafe { source.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut at))? };
            let n = frames as usize * CHANNELS;
            samples.clear();
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                samples.resize(n, 0.0);
            } else {
                // Windows aligns it to a frame.
                samples.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(data as *const f32, n)
                });
            }
            unsafe { source.ReleaseBuffer(frames)? };
            let age_ms = (counter_100ns() - at as i64) as f64 / 10_000.0;
            let known = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
                && (0.0..1000.0).contains(&age_ms);
            let age_ms = if known {
                age_ms
            } else {
                f64::from(frames) / f64::from(SAMPLE_RATE) * 1000.0
            };
            if !heard && samples.iter().any(|s| s.abs() > 0.001) {
                heard = true;
                info!("sound: this PC is playing something");
            }
            send(socket, packets.sound(&samples, wall_ms() - age_ms));
        }
        send(socket, packets.idle(wall_ms()));
        if looked.elapsed() >= Duration::from_secs(1) {
            looked = Instant::now();
            if default_output(&all)?.1 != id {
                info!("sound: another output is in use now");
                break;
            }
        }
        std::thread::sleep(POLL);
    }
    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}

fn send(socket: &UdpSocket, datagrams: Vec<Vec<u8>>) {
    for d in datagrams {
        if let Err(e) = socket.send(&d) {
            debug!("sound: {e}");
        }
    }
}
