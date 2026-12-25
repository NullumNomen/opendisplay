//! Finding receivers over Tailscale. Bonjour (§2.1) does not cross a tailnet,
//! so the tailnet's phones and tablets are dialed on the receiver port (§1),
//! and the ones whose first message is a `hello` (§6.1) are receivers. After
//! the Linux sender's `tailscale.rs` and the Mac sender's `Tailnet.swift`.
//!
//! A probe reads the `hello` and closes without sending a byte. A receiver
//! parks such a newcomer while it has a session, so a probe never takes one
//! over.

use std::io::Read;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use opendisplay_proto::control::Hello;
use opendisplay_proto::{ControlMessage, DEFAULT_PORT, Deframer};
use serde::Deserialize;
use tracing::debug;

use crate::discover::WifiReceiver;

/// How long `tailscale status` may take before it is given up on.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// To connect and to hear the `hello`, each. Longer than a LAN needs: the
/// first packet to a peer may have to set up the tunnel over a mobile network.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Probe at most this many peers (one thread each).
const MAX_PEERS: usize = 16;

/// A device worth probing.
#[derive(Debug, Clone, PartialEq)]
struct Peer {
    name: String,
    ip: IpAddr,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    #[serde(default)]
    backend_state: String,
    // `null` when there are none, as are the addresses below.
    #[serde(default)]
    peer: Option<std::collections::BTreeMap<String, PeerStatus>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PeerStatus {
    #[serde(default)]
    host_name: String,
    #[serde(default, rename = "DNSName")]
    dns_name: String,
    #[serde(default, rename = "OS")]
    os: String,
    #[serde(default, rename = "TailscaleIPs")]
    ips: Option<Vec<IpAddr>>,
}

/// The phones and tablets in `tailscale status --json`, by name, each at its
/// IPv4 address (else its first). Ones marked offline are included: that mark
/// lags behind a device that just woke up. Computers are left alone, as this
/// runs every few seconds. Nothing when Tailscale is not running.
fn peers(status_json: &str) -> serde_json::Result<Vec<Peer>> {
    let status: Status = serde_json::from_str(status_json)?;
    if status.backend_state != "Running" {
        return Ok(Vec::new());
    }
    let mut peers: Vec<Peer> = status
        .peer
        .unwrap_or_default()
        .into_values()
        .filter(|p| ["ios", "android"].contains(&p.os.to_lowercase().as_str()))
        .filter_map(|p| {
            let ip = p
                .ips
                .unwrap_or_default()
                .into_iter()
                .min_by_key(|a| if a.is_ipv4() { 0 } else { 1 })?;
            // An iPhone or iPad may call itself "localhost".
            let name = if p.host_name.is_empty() || p.host_name == "localhost" {
                p.dns_name.split('.').next().unwrap_or_default().to_string()
            } else {
                p.host_name
            };
            Some(Peer { name, ip })
        })
        .collect();
    peers.sort_by(|a, b| a.name.cmp(&b.name).then(a.ip.cmp(&b.ip)));
    peers.truncate(MAX_PEERS);
    Ok(peers)
}

/// The command line tool: where the installer puts it, else on the PATH.
fn cli() -> Command {
    let installed = std::env::var_os("ProgramFiles")
        .map(|p| std::path::PathBuf::from(p).join(r"Tailscale\tailscale.exe"))
        .filter(|p| p.is_file());
    #[allow(unused_mut)]
    let mut c = Command::new(installed.unwrap_or_else(|| "tailscale".into()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// `tailscale status --json`, or `None` when the tool is missing, fails or
/// hangs.
fn status() -> Option<String> {
    // Tests never look at this computer's own tailnet.
    if cfg!(test) {
        return None;
    }
    let mut child = match cli()
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            debug!("tailscale: not used ({e})");
            return None;
        }
    };
    // Read on a thread so a large status cannot fill the pipe and stall.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        stdout.read_to_string(&mut s).map(|_| s)
    });
    let deadline = Instant::now() + STATUS_TIMEOUT;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) | Err(_) => {
                debug!("tailscale: status did not answer within {STATUS_TIMEOUT:?}");
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()?.ok()?;
    if !exit.success() {
        debug!("tailscale: status exited with {exit}");
        return None;
    }
    Some(out)
}

/// The first message from a receiver, if it is a `hello`.
fn read_hello(r: &mut impl Read) -> Option<Hello> {
    let mut deframer = Deframer::for_sender();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(frame) = deframer.next_frame().ok()? {
            return match ControlMessage::parse(&frame).ok()? {
                ControlMessage::Hello(h) => Some(h),
                _ => None,
            };
        }
        let n = r.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        deframer.push(&buf[..n]);
    }
}

fn probe(name: String, addr: SocketAddr) -> Option<WifiReceiver> {
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROBE_TIMEOUT)).ok()?;
    let hello = read_hello(&mut stream)?;
    // Dropping the stream closes it before a byte is sent (see the module docs).
    Some(WifiReceiver {
        name,
        addr,
        id: hello.id,
        pv: hello.pv.unwrap_or(1),
    })
}

/// Every receiver app that runs on the tailnet right now.
pub fn receivers() -> Vec<WifiReceiver> {
    let peers = match status().as_deref().map(peers) {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            debug!("tailscale: unreadable status: {e}");
            return Vec::new();
        }
        None => return Vec::new(),
    };
    let probes: Vec<_> = peers
        .into_iter()
        .map(|p| std::thread::spawn(move || probe(p.name, SocketAddr::new(p.ip, DEFAULT_PORT))))
        .collect();
    probes
        .into_iter()
        .filter_map(|p| p.join().ok().flatten())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn phones_and_tablets_are_probed_even_when_marked_offline() {
        let json = r#"{"BackendState":"Running","Peer":{
            "a":{"HostName":"localhost","DNSName":"my-ipad.tail1.ts.net.","OS":"iOS",
                 "TailscaleIPs":["fd7a:115c:a1e0::1","100.64.0.2"],"Online":false},
            "b":{"HostName":"tower","DNSName":"tower.tail1.ts.net.","OS":"windows",
                 "TailscaleIPs":["100.64.0.3"],"Online":true},
            "c":{"HostName":"Tab","DNSName":"tab.tail1.ts.net.","OS":"android",
                 "TailscaleIPs":["100.64.0.4"],"Online":true},
            "d":{"HostName":"Gone","DNSName":"gone.tail1.ts.net.","OS":"iOS","TailscaleIPs":null}}}"#;
        let peer = |name: &str, ip: &str| Peer {
            name: name.into(),
            ip: ip.parse().unwrap(),
        };
        assert_eq!(
            peers(json).unwrap(),
            [peer("Tab", "100.64.0.4"), peer("my-ipad", "100.64.0.2")]
        );
        assert_eq!(
            peers(r#"{"BackendState":"Stopped","Peer":null}"#).unwrap(),
            []
        );
        assert_eq!(
            peers(r#"{"BackendState":"Running","Peer":null}"#).unwrap(),
            []
        );
        assert!(peers("not json").is_err());
    }

    #[test]
    fn a_probe_reads_the_hello_and_says_nothing() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let receiver = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let hello =
                br#"{"type":"hello","pixelsWide":2,"pixelsHigh":2,"scale":2,"id":"AAAA","pv":6}"#;
            s.write_all(&opendisplay_proto::encode_frame(hello))
                .unwrap();
            let mut said = Vec::new();
            s.read_to_end(&mut said).unwrap();
            said
        });
        let found = probe("iPad".into(), addr).unwrap();
        assert_eq!((found.id.as_deref(), found.pv), (Some("AAAA"), 6));
        assert!(receiver.join().unwrap().is_empty());
    }

    #[test]
    fn something_else_on_that_port_is_no_receiver() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        });
        assert!(probe("web".into(), addr).is_none());
        t.join().unwrap();
    }
}
