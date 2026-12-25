//! What Windows' TCP stack says about a connection, for `link`.

use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;
use std::time::Duration;

use windows::Win32::Networking::WinSock::{SIO_TCP_INFO, SOCKET, TCP_INFO_v0, WSAIoctl};

use crate::link::Counters;

/// `None` before Windows 10 1703, which has no such thing.
pub fn counters(stream: &TcpStream) -> Option<Counters> {
    let version = 0u32;
    let mut info = TCP_INFO_v0::default();
    let mut returned = 0u32;
    let r = unsafe {
        WSAIoctl(
            SOCKET(stream.as_raw_socket() as usize),
            SIO_TCP_INFO,
            Some(&version as *const u32 as *const _),
            size_of::<u32>() as u32,
            Some(&mut info as *mut TCP_INFO_v0 as *mut _),
            size_of::<TCP_INFO_v0>() as u32,
            &mut returned,
            None,
            None,
        )
    };
    (r == 0).then(|| Counters {
        sent: info.BytesOut,
        rtt: Duration::from_micros(info.RttUs.into()),
        min_rtt: Duration::from_micros(info.MinRttUs.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn the_stack_counts_what_was_sent() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut tx = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut rx, _) = l.accept().unwrap();
        let before = counters(&tx).expect("SIO_TCP_INFO").sent;
        tx.write_all(&[7; 5000]).unwrap();
        rx.read_exact(&mut [0; 5000]).unwrap();
        assert_eq!(counters(&tx).unwrap().sent - before, 5000);
    }
}
