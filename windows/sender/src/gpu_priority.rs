//! A higher GPU priority for this process. The picture is copied, converted
//! and encoded on the GPU that also draws the desktop and a busy browser, and
//! without it each of these steps waits its turn behind them.
//!
//! Never "realtime": that can starve the desktop, which is what is streamed.
//! Windows may refuse any of it; streaming then goes on as it would.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// The scheduling class of all this process does on GPUs, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    High,
    AboveNormal,
}

/// The highest class `set` accepts; the first refusal if it accepts none.
pub fn raise(mut set: impl FnMut(Class) -> Result<(), String>) -> Result<Class, String> {
    set(Class::High).map(|()| Class::High).or_else(|why| {
        set(Class::AboveNormal)
            .map(|()| Class::AboveNormal)
            .map_err(|_| why)
    })
}

/// What the log says, and whether all of it worked.
pub fn describe(process: &Result<Class, String>, device: &Result<(), String>) -> (bool, String) {
    let refused =
        |what: &str, why: &str| format!("Windows refused a higher GPU priority for {what} ({why})");
    let class = |c: &Class| match c {
        Class::High => "high",
        Class::AboveNormal => "above normal",
    };
    match (process, device) {
        (Ok(c), Ok(())) => (
            true,
            format!("GPU priority: {}, and raised for the device", class(c)),
        ),
        (Ok(c), Err(e)) => (
            false,
            format!(
                "GPU priority: {} for the process; {}",
                class(c),
                refused("the device", e)
            ),
        ),
        (Err(e), Ok(())) => (
            false,
            format!(
                "GPU priority: raised for the device; {}",
                refused("the process", e)
            ),
        ),
        (Err(p), Err(d)) => (
            false,
            format!(
                "{}; {}; streaming goes on at the usual one",
                refused("the process", p),
                refused("the device", d)
            ),
        ),
    }
}

/// Leave everything as it is (`--normal-gpu-priority`, to compare).
static USUAL: AtomicBool = AtomicBool::new(false);
/// What came of it, last.
static STATUS: Mutex<String> = Mutex::new(String::new());

pub fn keep_usual() {
    USUAL.store(true, Ordering::Relaxed);
}

pub fn status() -> String {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Raise the priority of `device`, and of this process on every GPU.
#[cfg(windows)]
pub fn apply(device: &windows::Win32::Graphics::Direct3D11::ID3D11Device) {
    let (fine, text) = if USUAL.load(Ordering::Relaxed) {
        (
            true,
            "GPU priority: the usual one, as asked for (--normal-gpu-priority)".to_string(),
        )
    } else {
        describe(&raise(win::set_process), &win::set_device(device))
    };
    if fine {
        tracing::info!("{text}");
    } else {
        tracing::warn!("{text}");
    }
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = text;
}

#[cfg(windows)]
mod win {
    use super::Class;
    use windows::Wdk::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::Threading::GetCurrentProcess;
    use windows::core::Interface;

    /// The highest priority relative to the process's own class.
    const DEVICE: i32 = 7;

    pub fn set_process(class: Class) -> Result<(), String> {
        let want = match class {
            Class::High => D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
            Class::AboveNormal => D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL,
        };
        unsafe {
            let me = GetCurrentProcess();
            let r = D3DKMTSetProcessSchedulingPriorityClass(me, want);
            if r.0 < 0 {
                return Err(format!("{:#010x}", r.0));
            }
            // Not taken at its word.
            let mut is = want;
            let read = D3DKMTGetProcessSchedulingPriorityClass(me, &mut is);
            if read.0 >= 0 && is != want {
                return Err(format!("it stayed at class {}", is.0));
            }
        }
        Ok(())
    }

    pub fn set_device(device: &ID3D11Device) -> Result<(), String> {
        let set = || -> windows::core::Result<i32> {
            let dxgi: IDXGIDevice = device.cast()?;
            unsafe {
                dxgi.SetGPUThreadPriority(DEVICE)?;
                dxgi.GetGPUThreadPriority()
            }
        };
        match set() {
            Ok(DEVICE) => Ok(()),
            Ok(is) => Err(format!("it stayed at {is}")),
            Err(e) => Err(format!("{:#010x}", e.code().0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_class_falls_back_to_the_next() {
        assert_eq!(raise(|_| Ok(())), Ok(Class::High));
        let second = |c| match c {
            Class::High => Err("0xc0000061".to_string()),
            Class::AboveNormal => Ok(()),
        };
        assert_eq!(raise(second), Ok(Class::AboveNormal));
        let mut asked = Vec::new();
        let none = raise(|c| {
            asked.push(c);
            Err(format!("{c:?}"))
        });
        assert_eq!(none, Err("High".to_string()));
        assert_eq!(asked, [Class::High, Class::AboveNormal], "no other");
    }

    #[test]
    fn a_refusal_is_in_the_log_with_its_reason() {
        let no = || Err("0xc0000061".to_string());
        assert_eq!(
            describe(&Ok(Class::High), &Ok(())),
            (true, "GPU priority: high, and raised for the device".into())
        );
        for (process, device) in [
            (Ok(Class::High), Err("0x80070005".to_string())),
            (no(), Ok(())),
            (no(), Err("0x80070005".to_string())),
        ] {
            let (fine, text) = describe(&process, &device);
            assert!(!fine);
            assert!(text.contains("Windows refused"), "{text}");
            assert_eq!(text.contains("0xc0000061"), process.is_err(), "{text}");
            assert_eq!(text.contains("0x80070005"), device.is_err(), "{text}");
        }
        let (_, text) = describe(&no(), &no().map(|_: Class| ()));
        assert!(text.ends_with("streaming goes on at the usual one"));
    }
}
