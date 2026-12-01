//! Wake-on-LAN magic packets.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

/// Parse `aa:bb:cc:dd:ee:ff` (or `-` separated).
pub fn parse_mac(mac: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = mac
        .split([':', '-'])
        .map(|p| u8::from_str_radix(p, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    parts.try_into().ok()
}

pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut p = [0xFFu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(&mac);
    }
    p
}

/// Broadcast the magic packet, and also send it directly to `last_known` (works
/// across subnets when the router keeps an ARP entry). Ports mirror moonlight-qt:
/// 9 (discard), 7 (echo) and the GameStream ports some routers forward.
pub fn wake(mac: [u8; 6], last_known: Option<Ipv4Addr>) -> std::io::Result<()> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    let packet = magic_packet(mac);
    let mut targets = vec![Ipv4Addr::BROADCAST];
    targets.extend(last_known);
    let mut sent = false;
    for ip in targets {
        for port in [9, 7, 47998, 47999, 48000, 48002, 48010] {
            sent |= sock.send_to(&packet, SocketAddr::from((ip, port))).is_ok();
        }
    }
    if sent {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "could not send any Wake-on-LAN packet",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_magic_packet() {
        let mac = parse_mac("aa:bb:cc:dd:ee:ff").unwrap();
        let p = magic_packet(mac);
        assert_eq!(&p[..6], &[0xFF; 6]);
        assert_eq!(&p[96..], &mac);
        assert_eq!(
            parse_mac("00-11-22-33-44-55"),
            Some([0, 0x11, 0x22, 0x33, 0x44, 0x55])
        );
        assert_eq!(parse_mac("nope"), None);
    }
}
