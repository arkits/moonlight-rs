//! UDP socket helpers.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

use crate::Result;

const PING_INTERVAL: Duration = Duration::from_millis(500);

/// Bind an ephemeral UDP socket for receiving from `host`, with a large
/// receive buffer (bursty I-frames easily exceed the default 256 KB).
pub fn bind(host: IpAddr, recv_buffer: usize) -> Result<UdpSocket> {
    let (domain, any) = match host {
        IpAddr::V4(_) => (
            Domain::IPV4,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        ),
        IpAddr::V6(_) => (
            Domain::IPV6,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        ),
    };
    let s = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if recv_buffer > 0 {
        // Best effort: the OS may clamp this (kern.ipc.maxsockbuf on macOS).
        let mut size = recv_buffer;
        while size >= 256 * 1024 && s.set_recv_buffer_size(size).is_err() {
            size /= 2;
        }
    }
    s.bind(&any.into())?;
    Ok(s.into())
}

/// Periodically send the Sunshine ping payload (or legacy `PING`) so the host
/// learns where to send the stream.
pub fn start_pinger(
    name: &str,
    socket: UdpSocket,
    remote: SocketAddr,
    payload: Option<[u8; 16]>,
    stop: Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>> {
    Ok(std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut seq: u32 = 0;
            while !stop.load(Ordering::Relaxed) {
                seq = seq.wrapping_add(1);
                let res = match payload {
                    Some(p) => {
                        let mut msg = [0u8; 20];
                        msg[..16].copy_from_slice(&p);
                        msg[16..].copy_from_slice(&seq.to_be_bytes());
                        socket.send_to(&msg, remote)
                    }
                    None => socket.send_to(b"PING", remote),
                };
                if let Err(e) = res {
                    tracing::debug!("ping to {remote} failed: {e}");
                }
                // Sleep in small steps so stop is prompt.
                for _ in 0..10 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(PING_INTERVAL / 10);
                }
            }
        })?)
}
