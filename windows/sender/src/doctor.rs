//! `od-sender doctor`: what stands between this PC and a receiver, in one
//! paste for a bug report. Read-only. The checks follow the diagnostics
//! panel of PR 134's .NET sender (ayufan, `DependencyDiagnostics.cs`) and the
//! Linux sender's `doctor`.

use crate::annexb::Codec;
use crate::{adb, capture, display, driver, encoder, modes, usbmux};

pub fn doctor() {
    println!("od-sender {}", crate::VERSION);

    println!("\nVirtual display (Extend needs it; Mirror does not):");
    if driver::installed() && !driver::owned() {
        println!(
            "  driver: installed by another app; OpenDisplay leaves it alone \
             (`od-sender install-driver --adopt` hands it over)"
        );
    } else if driver::installed() {
        println!("  driver: installed ({})", driver::HARDWARE_ID);
    } else if !driver::EXTEND {
        // install-driver refuses here: no advice that needs it.
        println!("  driver: not used: {}", driver::NO_EXTEND_WHY);
    } else {
        println!("  driver: not installed; run `od-sender install-driver`");
    }
    match crate::monitor::own_monitor(display::monitors()) {
        Some(m) => println!(
            "  monitor: {} {}x{} at {} Hz, {}% scaling{}",
            m.device_name,
            m.size().0,
            m.size().1,
            display::refresh_hz(&m.device_name).unwrap_or(0),
            m.dpi * 100 / 96,
            if m.primary { ", the main screen" } else { "" }
        ),
        None if !display::virtual_monitors().is_empty() => {
            println!("  monitor: present, off the desktop until a receiver connects")
        }
        None if driver::installed() => println!(
            "  monitor: none; the driver may reject its settings: run `od-sender install-driver` to rewrite them"
        ),
        None => println!("  monitor: none"),
    }
    let path = std::path::Path::new(driver::INSTALL_DIR).join("vdd_settings.xml");
    match std::fs::read_to_string(&path) {
        Ok(xml) => {
            let have = modes::parse(&xml);
            let missing = modes::modes()
                .into_iter()
                .filter(|m| !have.contains(m))
                .count();
            match missing {
                0 => println!(
                    "  modes: {} in {}, this version's all there",
                    have.len(),
                    path.display()
                ),
                n => println!(
                    "  modes: {} in {}, {n} of this version's missing (receivers get a scaled desktop); run `od-sender install-driver`",
                    have.len(),
                    path.display()
                ),
            }
            let all = modes::parse_modes(&xml);
            println!(
                "  120 Hz: {}",
                match all.iter().filter(|m| m.2 >= modes::FAST_HZ).count() {
                    0 => "no mode; run `od-sender install-driver` for more than 60 fps".into(),
                    n => format!("{n} of the modes"),
                }
            );
            if all.len() > modes::MAX_MODES {
                println!(
                    "  modes: over {}: the driver creates no monitor",
                    modes::MAX_MODES
                );
            }
        }
        Err(e) if driver::installed() => println!("  modes: {}: {e}", path.display()),
        Err(_) => {}
    }

    println!("\nDiscovery on Wi-Fi:");
    if driver::firewall_rule_present() {
        println!("  firewall: \"{}\" rule present", driver::FIREWALL_RULE);
    } else if driver::EXTEND {
        println!(
            "  firewall: no \"{}\" rule; allow OpenDisplay when Windows asks, or run `od-sender install-driver`",
            driver::FIREWALL_RULE
        );
    } else {
        println!(
            "  firewall: no \"{}\" rule; allow OpenDisplay when Windows asks, or add it from an \
             administrator terminal:",
            driver::FIREWALL_RULE
        );
        for c in driver::firewall_commands() {
            println!("    {c}");
        }
    }

    println!("\nUSB:");
    match usbmux::list_devices() {
        Ok(d) => println!(
            "  iPhone/iPad: Apple Mobile Device Service answers, {} device(s)",
            d.len()
        ),
        Err(e) => println!(
            "  iPhone/iPad: {e:#}; install the Apple Devices app (Microsoft Store) for USB"
        ),
    }
    match adb::adb_path() {
        Some(p) => println!("  Android: adb at {}", p.display()),
        None => println!("  Android: no adb; install Android platform-tools for USB"),
    }

    println!("\nGPUs and their hardware encoders (capture always needs a GPU):");
    let _runtime = encoder::Runtime::start();
    let gpus = capture::adapters();
    if gpus.is_empty() {
        println!("  {}", capture::NO_GPU);
    }
    let capturable = !gpus.is_empty();
    for (name, luid) in gpus {
        let encoders = encoder::hardware_encoder_names(Codec::H264, luid);
        if encoders.is_empty() {
            println!("  {name}: no hardware encoder (CPU encoding, 30 fps at most)");
        } else {
            println!("  {name}: {}", encoders.join(", "));
        }
        match encoder::hardware_encoder_names(Codec::Hevc, luid) {
            none if none.is_empty() => println!("  {name}: no HEVC, so 60 fps at most"),
            hevc => println!(
                "  {name}: {} (HEVC: more than 60 fps, as far as this GPU keeps up; `od-sender probe \
                 --hevc --fps 120` measures it)",
                hevc.join(", ")
            ),
        }
    }

    if crate::console::screen_locked() {
        println!(
            "\nWindows is locked or shows a secure prompt: receivers show black until it is back"
        );
    } else if capturable {
        println!("\nWindows is unlocked: the desktop can be streamed");
    } else {
        println!("\nWindows is unlocked, but without a GPU nothing can be streamed");
    }
}
