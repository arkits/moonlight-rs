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

/// Packets per batched send or receive.
pub const BATCH: usize = 32;
/// UDP GSO limits: segments per send, and bytes (a datagram's 16-bit length, less headers).
#[cfg(target_os = "linux")]
const GSO_MAX_SEGMENTS: usize = 64;
#[cfg(target_os = "linux")]
const GSO_MAX_BYTES: usize = 65_000;

/// Sends runs of equal-sized datagrams with as few syscalls as the OS allows:
/// one `sendmsg` with UDP GSO on Linux (the kernel splits it), `sendmmsg` where GSO
/// is unavailable, one `send_to` per datagram elsewhere.
pub struct BatchSender {
    #[cfg(target_os = "linux")]
    gso: bool,
}

impl Default for BatchSender {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchSender {
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            gso: std::env::var_os("MOONLIGHT_NO_GSO").is_none(),
        }
    }

    /// Whether sends currently go through UDP GSO.
    pub fn uses_gso(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.gso;
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Send `buf` as consecutive datagrams of `seg` bytes each (`buf.len()` must be a
    /// multiple of `seg`).
    pub fn send(&mut self, sock: &UdpSocket, to: SocketAddr, buf: &[u8], seg: usize) -> std::io::Result<()> {
        debug_assert!(seg > 0 && buf.len().is_multiple_of(seg));
        #[cfg(target_os = "linux")]
        {
            // Keep going past a failed run or datagram, like separate sends would.
            let mut first_err = None;
            let per_send = (GSO_MAX_BYTES / seg).clamp(1, GSO_MAX_SEGMENTS);
            for run in buf.chunks(per_send * seg) {
                if self.gso {
                    match linux::send_gso(sock, to, run, seg) {
                        Ok(()) => continue,
                        // No GSO here (old kernel, or a device without checksum offload).
                        Err(e) if matches!(e.raw_os_error(), Some(libc::EIO | libc::EINVAL | libc::ENOPROTOOPT | libc::EOPNOTSUPP)) => {
                            tracing::info!("UDP GSO unavailable ({e}); using sendmmsg");
                            self.gso = false;
                        }
                        // Something else (a full buffer, no route): retry this run's
                        // datagrams one by one below, and report the error.
                        Err(e) => {
                            first_err.get_or_insert(e);
                        }
                    }
                }
                if let Err(e) = linux::send_mmsg(sock, to, run, seg) {
                    first_err.get_or_insert(e);
                }
            }
            first_err.map_or(Ok(()), Err)
        }
        #[cfg(not(target_os = "linux"))]
        {
            // Keep going past a failed datagram, like separate sends would.
            let mut first_err = None;
            for p in buf.chunks_exact(seg) {
                if let Err(e) = sock.send_to(p, to) {
                    first_err.get_or_insert(e);
                }
            }
            first_err.map_or(Ok(()), Err)
        }
    }
}

/// Receives datagrams in batches (`recvmmsg` on Linux) and hands them out one at a
/// time by swapping buffers, so nothing is copied. Elsewhere it is a plain `recv`.
#[derive(Default)]
pub struct BatchReceiver {
    #[cfg(target_os = "linux")]
    slots: Vec<Vec<u8>>,
    #[cfg(target_os = "linux")]
    lens: Vec<usize>,
    #[cfg(target_os = "linux")]
    next: usize,
}

impl BatchReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Receive one datagram into `buf`, returning its length. `buf` may be replaced by
    /// another buffer of the same length. Honors the socket's read timeout.
    // A `Vec`, not a slice: on Linux the buffer itself is swapped out.
    #[allow(clippy::ptr_arg)]
    pub fn recv(&mut self, sock: &UdpSocket, buf: &mut Vec<u8>) -> std::io::Result<usize> {
        #[cfg(target_os = "linux")]
        {
            if self.next == self.lens.len() {
                self.lens.clear();
                self.next = 0;
                self.slots.resize_with(BATCH, Vec::new);
                for s in &mut self.slots {
                    s.resize(buf.len(), 0);
                }
                let n = linux::recv_mmsg(sock, &mut self.slots, &mut self.lens)?;
                debug_assert_eq!(n, self.lens.len());
            }
            let i = self.next;
            self.next += 1;
            // The slot's length matched `buf`'s when it was filled.
            self.slots[i].resize(buf.len(), 0);
            std::mem::swap(buf, &mut self.slots[i]);
            Ok(self.lens[i])
        }
        #[cfg(not(target_os = "linux"))]
        sock.recv(buf)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::mem::{MaybeUninit, size_of};
    use std::net::{SocketAddr, UdpSocket};
    use std::os::fd::AsRawFd;

    use socket2::SockAddr;

    /// `UDP_SEGMENT` (linux/udp.h); not exported by every libc target.
    const UDP_SEGMENT: libc::c_int = 103;

    fn cvt(r: libc::c_int) -> io::Result<usize> {
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
    }

    fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        loop {
            match f() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => return r,
            }
        }
    }

    pub fn send_gso(sock: &UdpSocket, to: SocketAddr, buf: &[u8], seg: usize) -> io::Result<()> {
        let addr = SockAddr::from(to);
        let mut iov = libc::iovec { iov_base: buf.as_ptr() as *mut _, iov_len: buf.len() };
        // u64s keep the control buffer aligned for cmsghdr.
        let mut control = [0u64; 4];
        // SAFETY: plain C structs, zero is a valid starting state.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_name = addr.as_ptr() as *mut _;
        msg.msg_namelen = addr.len();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        // SAFETY: CMSG_* only compute sizes and offsets inside `control`, which is
        // larger than CMSG_SPACE(2).
        unsafe {
            msg.msg_controllen = libc::CMSG_SPACE(size_of::<u16>() as _) as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_UDP;
            (*c).cmsg_type = UDP_SEGMENT;
            (*c).cmsg_len = libc::CMSG_LEN(size_of::<u16>() as _) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<u16>(), seg as u16);
        }
        // SAFETY: every pointer in `msg` is valid for the call.
        let sent = retry(|| cvt(unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) } as libc::c_int))?;
        if sent != buf.len() {
            return Err(io::Error::other(format!("GSO send wrote {sent} of {} bytes", buf.len())));
        }
        Ok(())
    }

    pub fn send_mmsg(sock: &UdpSocket, to: SocketAddr, buf: &[u8], seg: usize) -> io::Result<()> {
        let addr = SockAddr::from(to);
        let mut iovs: Vec<libc::iovec> =
            buf.chunks_exact(seg).map(|p| libc::iovec { iov_base: p.as_ptr() as *mut _, iov_len: p.len() }).collect();
        let mut msgs: Vec<libc::mmsghdr> = iovs
            .iter_mut()
            .map(|iov| {
                // SAFETY: plain C struct.
                let mut m: libc::mmsghdr = unsafe { std::mem::zeroed() };
                m.msg_hdr.msg_name = addr.as_ptr() as *mut _;
                m.msg_hdr.msg_namelen = addr.len();
                m.msg_hdr.msg_iov = iov;
                m.msg_hdr.msg_iovlen = 1;
                m
            })
            .collect();
        let (mut done, mut first_err) = (0, None);
        while done < msgs.len() {
            let rest = &mut msgs[done..];
            // SAFETY: `rest` points at initialised headers whose buffers outlive the call.
            match retry(|| cvt(unsafe { libc::sendmmsg(sock.as_raw_fd(), rest.as_mut_ptr(), rest.len() as _, 0) })) {
                Ok(n) => done += n,
                // The datagram at `done` failed: skip it and send the rest.
                Err(e) => {
                    first_err.get_or_insert(e);
                    done += 1;
                }
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Fill `slots` with up to `slots.len()` datagrams, blocking (per the socket's
    /// read timeout) only for the first. Their lengths go in `lens`.
    pub fn recv_mmsg(sock: &UdpSocket, slots: &mut [Vec<u8>], lens: &mut Vec<usize>) -> io::Result<usize> {
        let mut iovs: Vec<libc::iovec> =
            slots.iter_mut().map(|s| libc::iovec { iov_base: s.as_mut_ptr().cast(), iov_len: s.len() }).collect();
        let mut msgs: Vec<MaybeUninit<libc::mmsghdr>> = iovs
            .iter_mut()
            .map(|iov| {
                // SAFETY: plain C struct.
                let mut m: libc::mmsghdr = unsafe { std::mem::zeroed() };
                m.msg_hdr.msg_iov = iov;
                m.msg_hdr.msg_iovlen = 1;
                MaybeUninit::new(m)
            })
            .collect();
        // SAFETY: headers point into `slots`, which outlive the call.
        let n = retry(|| {
            cvt(unsafe {
                libc::recvmmsg(sock.as_raw_fd(), msgs.as_mut_ptr().cast(), msgs.len() as _, libc::MSG_WAITFORONE as _, std::ptr::null_mut())
            })
        })?;
        // SAFETY: all entries were initialised above; the kernel filled `msg_len` of the first `n`.
        lens.extend(msgs[..n].iter().map(|m| unsafe { m.assume_init_ref() }.msg_len as usize));
        Ok(n)
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    fn pair() -> (UdpSocket, UdpSocket) {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        (tx, rx)
    }

    #[test]
    fn batches_arrive_whole_and_in_order() {
        let (tx, rx) = pair();
        let to = rx.local_addr().unwrap();
        let seg = 1408;
        // More than one GSO run (46 per 65 KB) and more than one receive batch, but
        // within a default Linux receive buffer (~90 such packets).
        let n = 64;
        let buf: Vec<u8> = (0..n * seg).map(|i| ((i / seg) as u8) ^ (i as u8)).collect();
        let mut sender = BatchSender::new();
        sender.send(&tx, to, &buf, seg).unwrap();
        #[cfg(target_os = "linux")]
        assert!(sender.uses_gso(), "loopback supports UDP GSO");
        let mut receiver = BatchReceiver::new();
        for k in 0..n {
            let mut b = vec![0u8; seg + 64];
            let len = receiver.recv(&rx, &mut b).unwrap_or_else(|e| panic!("packet {k}: {e}"));
            assert_eq!(len, seg, "packet {k}");
            assert_eq!(&b[..len], &buf[k * seg..(k + 1) * seg], "packet {k}");
            assert_eq!(b.len(), seg + 64, "buffer length is kept");
        }
        let mut b = vec![0u8; seg];
        let err = receiver.recv(&rx, &mut b).unwrap_err();
        assert!(matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "{err}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sendmmsg_fallback_matches() {
        let (tx, rx) = pair();
        let seg = 600;
        let buf: Vec<u8> = (0..40 * seg).map(|i| i as u8).collect();
        linux::send_mmsg(&tx, rx.local_addr().unwrap(), &buf, seg).unwrap();
        let mut receiver = BatchReceiver::new();
        for k in 0..40 {
            let mut b = vec![0u8; 2000];
            let len = receiver.recv(&rx, &mut b).unwrap();
            assert_eq!(&b[..len], &buf[k * seg..(k + 1) * seg]);
        }
    }
}
