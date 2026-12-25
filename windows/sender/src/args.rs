//! The `od-sender` command line, portable so its parsing is tested
//! anywhere.

use clap::{Args, FromArgMatches, Parser, Subcommand};
use od_windows_sender::desktop::ScalePolicy;

#[derive(Parser)]
#[command(
    name = "od-sender",
    // `--log doctor` is the doctor with a log, not a log filter "doctor"
    // and then the default command (streaming).
    subcommand_precedence_over_arg = true,
    version = od_windows_sender::VERSION,
    about = "Windows sender for OpenDisplay: use an iPad, iPhone or Android device as a second display",
    long_about = "Windows sender for OpenDisplay: use an iPad, iPhone or Android device as a second display.\n\n\
        Without a command it runs silently: waits for the OpenDisplay app on a device \
        (USB or Wi-Fi), extends the desktop onto it, and keeps going until this window is closed."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Print a log to the console: `--log` (info), or a filter such as `--log debug`.
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "info", value_name = "FILTER")]
    pub log: Option<String>,
    /// Append the log to this file (info level unless --log gives a filter).
    #[arg(long, global = true, value_name = "PATH")]
    pub log_file: Option<std::path::PathBuf>,
}

#[derive(Args, Clone)]
pub struct RunArgs {
    /// Receiver: part of its Bonjour name or its whole id, `ip[:port]`,
    /// `wifi` (the only receiver on the network), `usb` (any cabled device),
    /// `usb:<udid>`, `adb` or `adb:<serial>` (Android over USB). Default:
    /// only a device on the USB cable.
    #[arg(long)]
    pub to: Option<String>,
    /// What to stream: `virtual` (OpenDisplay's virtual monitor as an
    /// extended desktop; waits while there is none, and never mirrors in its
    /// place; not on Windows on Arm), `primary`, a monitor such as `DISPLAY2`
    /// (waits while it is not connected), or `auto` (the virtual monitor
    /// when it may be used, else mirror the primary monitor).
    #[arg(long, default_value = od_windows_sender::monitor::DEFAULT_DISPLAY)]
    pub display: String,
    /// With `--display DISPLAYn`: switch that monitor to the receiver's
    /// desktop size while streaming, restoring it afterwards.
    #[arg(long)]
    pub resize: Option<bool>,
    /// Desktop scale policy: `passthrough`, `mac` or a number.
    #[arg(long, default_value = "mac")]
    pub scale: ScalePolicy,
    /// Lower the frame rate below the receiver's panel rate.
    #[arg(long)]
    pub max_fps: Option<f32>,
    /// Video bitrate in Mbit/s (default: from resolution and link).
    #[arg(long)]
    pub bitrate: Option<f64>,
    /// Use Microsoft's software H.264 encoder instead of the GPU.
    #[arg(long)]
    pub software_encoder: bool,
    /// Keep waiting for the receiver when its app is closed.
    #[arg(long)]
    pub stay: bool,
    /// Keep looking until a receiver appears instead of giving up.
    #[arg(long)]
    pub wait: bool,
    /// Battery saver: 30 fps cap, lower bitrate, fastest encoder preset.
    #[arg(long)]
    pub battery_saver: bool,
    /// The Command keys of the receiver's keyboard are Windows keys. Without
    /// this the left one is Ctrl, so Command-C copies.
    #[arg(long)]
    pub command_is_windows_key: bool,
    /// Do not play this PC's sound on the receiver.
    #[arg(long)]
    pub no_sound: bool,
    /// Send H.264 at up to 60 fps. Without this a receiver and GPU that can
    /// use HEVC, at up to 120 fps on the same network.
    #[arg(long)]
    pub no_hevc: bool,
    /// Do not raise this program's GPU priority: to compare, or if other
    /// programs suffer from it.
    #[arg(long)]
    pub normal_gpu_priority: bool,
    /// Make the device's screen this PC's main screen while it is connected
    /// (with the virtual monitor): the taskbar and new windows are there.
    /// The main screen goes back when the device leaves, and also if this
    /// program is ended or the PC restarts.
    #[arg(long)]
    pub main_screen: bool,
    /// Stop after this many seconds (scripted tests).
    #[arg(long = "for", value_name = "SECONDS")]
    pub duration: Option<f64>,
}

impl RunArgs {
    /// What a plain double-click runs.
    pub fn background() -> Self {
        let cmd = Self::augment_args(clap::Command::new("run"));
        let mut a = Self::from_arg_matches(&cmd.get_matches_from(["run"])).expect("defaults parse");
        a.stay = true;
        a.wait = true;
        a
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// List receivers on the network and on USB, and local monitors.
    List {
        #[arg(long, default_value_t = 3.0)]
        timeout: f64,
    },
    /// List monitors and their modes.
    Monitors,
    /// Check the virtual display driver, firewall, USB services and GPU
    /// encoders, for a bug report.
    Doctor,
    /// Connect to a receiver and stream (the default without a command).
    Run(RunArgs),
    /// Switch the virtual monitor on (attached to the desktop, sized) or off,
    /// without a device: for diagnosing the virtual display setup.
    VirtualDisplay {
        #[arg(value_parser = ["on", "off"])]
        state: String,
        #[arg(long, default_value_t = 2224)]
        width: u32,
        #[arg(long, default_value_t = 1668)]
        height: u32,
        #[arg(long, default_value_t = 2.0)]
        scale: f64,
    },
    /// Install the bundled virtual display driver (asks for admin rights).
    InstallDriver {
        /// Take over a copy of the driver that another app installed (its
        /// settings are kept as vdd_settings.xml.bak).
        #[arg(long)]
        adopt: bool,
        /// Have this many virtual screens, one for each device streamed to
        /// at once (1 to 4). Screens are added, never removed.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=4))]
        screens: Option<u8>,
        /// Also offer these sizes on the virtual screens, for a display
        /// size chosen for a device: `<width>x<height>`, comma separated.
        #[arg(long, value_delimiter = ',', value_parser = parse_mode)]
        modes: Vec<(u32, u32)>,
        /// Never wait for Enter on an error (for installers running it hidden).
        #[arg(long, hide = true)]
        no_pause: bool,
    },
    /// Remove the virtual display driver (asks for admin rights).
    UninstallDriver {
        #[arg(long, hide = true)]
        no_pause: bool,
    },
    /// Wait for the process `pid` to end and put the main screen back if it
    /// did not (`main_screen::guard`).
    #[command(hide = true)]
    RestoreMainScreen { pid: u32 },
    /// Exit code 0 when the virtual display driver is installed, else 1
    /// (for installers).
    #[command(hide = true)]
    DriverInstalled,
    /// Save a monitor as a lossless PNG (pointer not included), e.g. for docs.
    #[command(hide = true)]
    Screenshot {
        #[arg(long, default_value = "primary")]
        display: String,
        #[arg(long, default_value = "screenshot.png")]
        out: String,
    },
    /// Capture a monitor and encode it to an .h264 file (no receiver needed).
    Probe {
        #[arg(long, default_value = "primary")]
        display: String,
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, default_value_t = 720)]
        height: u32,
        #[arg(long, default_value_t = 60)]
        frames: u32,
        #[arg(long, default_value = "probe.h264")]
        out: String,
        #[arg(long)]
        software_encoder: bool,
        /// Encode HEVC (write it to a file named .h265).
        #[arg(long)]
        hevc: bool,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        /// Quality against speed, 0 (fastest) to 100 (as usual: 60, above 60
        /// fps 30).
        #[arg(long, value_parser = clap::value_parser!(u32).range(0..=100))]
        quality: Option<u32>,
        /// Let the encoder hold several pictures (low-latency mode off).
        #[arg(long)]
        buffered: bool,
        #[arg(long, default_value_t = 8.0, value_name = "Mbit/s")]
        bitrate: f64,
        /// The most a frame may take, as beyond the local network (there
        /// 140 KB at up to 18 Mbit/s).
        #[arg(long, value_name = "KB")]
        frame_limit: Option<u32>,
        /// Do not raise this program's GPU priority, to compare.
        #[arg(long)]
        normal_gpu_priority: bool,
    },
}

/// `<width>x<height>`, within what the driver takes.
fn parse_mode(s: &str) -> Result<(u32, u32), String> {
    let bad = || format!("{s:?}: expected <width>x<height>, such as 1080x810");
    let (w, h) = s.split_once('x').ok_or_else(bad)?;
    let (w, h): (u32, u32) = (w.parse().map_err(|_| bad())?, h.parse().map_err(|_| bad())?);
    if !(320..=8192).contains(&w) || !(200..=8192).contains(&h) {
        return Err(format!("{s:?}: a size from 320x200 to 8192x8192"));
    }
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("od-sender").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn a_log_flag_before_a_command_never_starts_streaming() {
        for (cmd, args) in [
            ("doctor", vec!["--log", "doctor"]),
            ("list", vec!["--log", "list"]),
            ("install-driver", vec!["--log", "install-driver"]),
            ("probe", vec!["--log", "probe"]),
        ] {
            let cli = parse(&args);
            assert_eq!(cli.log.as_deref(), Some("info"), "{cmd}");
            let ok = matches!(
                (cmd, &cli.command),
                ("doctor", Some(Command::Doctor))
                    | ("list", Some(Command::List { .. }))
                    | ("install-driver", Some(Command::InstallDriver { .. }))
                    | ("probe", Some(Command::Probe { .. }))
            );
            assert!(ok, "{cmd} ran as something else");
        }
    }

    #[test]
    fn the_main_screen_is_only_moved_when_asked() {
        assert!(!RunArgs::background().main_screen);
        let cli = parse(&["run", "--main-screen"]);
        assert!(matches!(cli.command, Some(Command::Run(r)) if r.main_screen));
        let cli = parse(&["restore-main-screen", "42"]);
        assert!(matches!(
            cli.command,
            Some(Command::RestoreMainScreen { pid: 42 })
        ));
    }

    #[test]
    fn the_gpu_priority_can_be_left_alone_to_compare() {
        assert!(!RunArgs::background().normal_gpu_priority);
        let cli = parse(&["run", "--normal-gpu-priority"]);
        assert!(matches!(cli.command, Some(Command::Run(r)) if r.normal_gpu_priority));
        let cli = parse(&["probe", "--normal-gpu-priority"]);
        assert!(matches!(
            cli.command,
            Some(Command::Probe {
                normal_gpu_priority: true,
                ..
            })
        ));
    }

    #[test]
    fn a_log_filter_still_parses() {
        let cli = parse(&["--log", "debug"]);
        assert_eq!(cli.log.as_deref(), Some("debug"));
        assert!(cli.command.is_none());
        let cli = parse(&["run", "--log", "--to", "x"]);
        assert_eq!(cli.log.as_deref(), Some("info"));
        assert!(matches!(cli.command, Some(Command::Run(r)) if r.to.as_deref() == Some("x")));
    }
}
