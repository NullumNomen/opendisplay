//! The Win32 side of making a device's screen this PC's main screen, and of
//! giving that back whatever happens (the rules are in `monitor`).
//!
//! A PC that is only used from afar has its main screen on a screen nobody
//! could reach if it stayed on a device that left. Three things see to it:
//! the change is one Windows does not keep, so a restart undoes it; what the
//! main screen was is in a file before anything changes; and a guard, a
//! second process of this program, waits for this one to end and puts the
//! main screen back if it could not do so itself (killed, crashed).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateMutexW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, ReleaseMutex, WaitForSingleObject,
};
use windows::core::w;

use crate::display::{self, monitors};
use crate::driver;
use crate::monitor::{Borrowed, Main, Monitor, is_ours, stand_in};

/// The guard's command line: `<exe> restore-main-screen <pid>`.
pub const GUARD_ARG: &str = "restore-main-screen";

/// `%APPDATA%\OpenDisplay\main-screen.json`, there while the main screen is
/// borrowed.
fn file() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("OpenDisplay").join("main-screen.json")
}

fn note() -> Option<Borrowed> {
    serde_json::from_slice(&std::fs::read(file()).ok()?).ok()
}

pub fn borrowed() -> bool {
    file().exists()
}

/// One process at a time moves the main screen: this one, its guard, or the
/// next start.
struct Turn(HANDLE);

impl Turn {
    fn take() -> Result<Self> {
        unsafe {
            let h = CreateMutexW(None, false, w!("Local\\OpenDisplayMainScreen"))?;
            let got = WaitForSingleObject(h, 15_000);
            if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                let _ = CloseHandle(h);
                bail!("another OpenDisplay process is changing the main screen");
            }
            Ok(Self(h))
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Make the monitor `device_name` the main screen: Windows' main screen is
/// the one at (0, 0), so the whole desktop is moved until it is there.
/// `keep`: Windows remembers it for these monitors.
fn move_to(device_name: &str, keep: bool) -> Result<()> {
    let (paths, mut modes) = display::active_config()?;
    let source = paths
        .iter()
        .find(|p| display::source_name_of(p).is_some_and(|n| n.eq_ignore_ascii_case(device_name)))
        .with_context(|| format!("{device_name} is not on the desktop"))?;
    let origin = unsafe {
        let i = source.sourceInfo.Anonymous.modeInfoIdx as usize;
        let m = modes
            .get(i)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            .with_context(|| format!("Windows does not say where {device_name} is"))?;
        m.Anonymous.sourceMode.position
    };
    for m in &mut modes {
        if m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            unsafe {
                m.Anonymous.sourceMode.position.x -= origin.x;
                m.Anonymous.sourceMode.position.y -= origin.y;
            }
        }
    }
    let mut flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    if keep {
        flags |= SDC_SAVE_TO_DATABASE;
    }
    display::changed();
    let r = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
    if r != 0 {
        bail!("SetDisplayConfig error {r}");
    }
    // Not taken at its word.
    let there = || {
        monitors()
            .iter()
            .any(|m| m.primary && m.device_name.eq_ignore_ascii_case(device_name))
    };
    if !wait_for(Duration::from_secs(2), there) {
        bail!("Windows left the main screen where it was");
    }
    Ok(())
}

/// See `Screens::make_main`. Without a guard it is not done.
pub fn make(device_path: &str) -> Result<()> {
    let _turn = Turn::take()?;
    let all = monitors();
    let ours = all
        .iter()
        .find(|m| m.device_path.eq_ignore_ascii_case(device_path))
        .context("it is not on the desktop")?;
    if ours.primary {
        return Ok(());
    }
    let was = all
        .iter()
        .find(|m| m.primary)
        .context("Windows names no main screen")?;
    let note = Borrowed {
        pid: std::process::id(),
        screen: ours.device_path.clone(),
        was_path: was.device_path.clone(),
        was_name: was.device_name.clone(),
    };
    let path = file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&note)?)
        .with_context(|| format!("writing {}", path.display()))?;
    let moved = start_guard()
        .context("no second process to put the main screen back if this one dies")
        .and_then(|()| move_to(&ours.device_name, false));
    if let Err(e) = moved {
        if let Err(e) = put_back() {
            warn!("putting the main screen back: {e:#}");
        }
        return Err(e);
    }
    info!(
        "{} is the main screen for now (it was {})",
        ours.device_name, was.device_name
    );
    Ok(())
}

/// See `Screens::restore_main`.
pub fn restore() -> Result<Main> {
    let _turn = Turn::take()?;
    put_back()
}

/// `restore`, for who has the turn.
fn put_back() -> Result<Main> {
    let mut why = None;
    for _ in 0..3 {
        let all = monitors();
        let main = all
            .iter()
            .find(|m| m.primary)
            .context("Windows names no main screen")?;
        let note = note();
        if !is_ours(&main.device_path) {
            if borrowed() {
                std::fs::remove_file(file()).context("removing the note of the main screen")?;
            }
            return Ok(Main::Elsewhere);
        }
        // This driver's, but another app's screen: theirs.
        let noted = |n: &Borrowed| n.screen.eq_ignore_ascii_case(&main.device_path);
        if !note.as_ref().is_some_and(noted) && driver::owner_of(&main.device_path).is_none() {
            return Ok(Main::Elsewhere);
        }
        let Some(to) = stand_in(&all, note.as_ref()) else {
            return Ok(Main::OnlyOurs);
        };
        match move_to(&to.device_name, true) {
            Ok(()) => info!("{} is the main screen again", to.device_name),
            Err(e) => {
                // What Windows kept is the state without the change.
                display::changed();
                let r =
                    unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_USE_DATABASE_CURRENT) };
                why = Some(e.context(format!("(and the kept configuration: {r})")));
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
    // Moved in the last round, or another process has just done it.
    match monitors().iter().find(|m| m.primary) {
        Some(m) if !is_ours(&m.device_path) => {
            let _ = std::fs::remove_file(file());
            Ok(Main::Elsewhere)
        }
        _ => Err(why.unwrap_or_else(|| anyhow::anyhow!("the main screen did not move"))),
    }
}

/// The guard of this process. It ends by itself after it.
static GUARD: Mutex<Option<Child>> = Mutex::new(None);

fn start_guard() -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let mut guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let runs = |c: &mut Child| matches!(c.try_wait(), Ok(None));
    if guard.as_mut().is_some_and(runs) {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    // Its own console, so a Ctrl+C here does not end it; and out of the job
    // this process may be in, which can end with it, where that is allowed.
    let start = |flags: u32| {
        Command::new(&exe)
            .args([GUARD_ARG, &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let mut child = start(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| start(CREATE_NO_WINDOW))
        .with_context(|| format!("starting {}", exe.display()))?;
    std::thread::sleep(Duration::from_millis(150));
    if !runs(&mut child) {
        bail!("it ended at once");
    }
    *guard = Some(child);
    Ok(())
}

/// The guard process for the process `pid`: when that one is gone and has
/// left the main screen on a device's screen, put it back and take that
/// screen off the desktop. Tried until it works (not while Windows is
/// locked), or until another start of OpenDisplay has seen to it.
pub fn guard(pid: u32) {
    unsafe {
        // Not there any more: act at once.
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, INFINITE);
            let _ = CloseHandle(h);
        }
    }
    loop {
        if let Ok(_turn) = Turn::take() {
            let Some(note) = note().filter(|n| n.pid == pid) else {
                return;
            };
            if matches!(put_back(), Ok(Main::Elsewhere)) {
                take_off(&note.screen);
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn take_off(device_path: &str) {
    for _ in 0..3 {
        let left = |m: &Monitor| !m.primary && m.device_path.eq_ignore_ascii_case(device_path);
        let Some(m) = monitors().into_iter().find(left) else {
            return;
        };
        let _ = display::detach(&m.device_name);
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Run as the guard if the command line says so, instead of the app.
pub fn is_guard() -> bool {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(GUARD_ARG) {
        return false;
    }
    if let Some(pid) = args.next().and_then(|p| p.parse().ok()) {
        guard(pid);
    }
    true
}
