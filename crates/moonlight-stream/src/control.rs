//! Control stream: ENet (reliable UDP) with AES-GCM framed messages.
//!
//! One dedicated thread owns the ENet host. Other threads talk to it through a
//! channel of [`ControlCommand`]s; it wakes at least every millisecond, so
//! input latency added here is < 1 ms.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use rusty_enet as enet;

use crate::crypto::{StreamCipher, TAG_LEN, tagged_iv};
use crate::handshake::{Negotiated, SS_ENC_CONTROL_V2};
use crate::session::{AdaptiveTriggers, SessionEvent, TerminationReason};
use crate::{Error, Result};

pub const CHANNEL_GENERIC: u8 = 0x00;
pub const CHANNEL_URGENT: u8 = 0x01;
pub const CHANNEL_KEYBOARD: u8 = 0x02;
pub const CHANNEL_MOUSE: u8 = 0x03;
pub const CHANNEL_PEN: u8 = 0x04;
pub const CHANNEL_TOUCH: u8 = 0x05;
pub const CHANNEL_GAMEPAD_BASE: u8 = 0x10;
pub const CHANNEL_SENSOR_BASE: u8 = 0x20;
const CHANNEL_COUNT: usize = 0x30;

// Gen 7 encrypted packet types.
const PTYPE_REQUEST_IDR: u16 = 0x0302;
const PTYPE_INVALIDATE_REFS: u16 = 0x0301;
const PTYPE_LTR_ACK: u16 = 0x0350;
const PTYPE_START_B: u16 = 0x0307;
const PTYPE_PERIODIC_PING: u16 = 0x0200;
pub const PTYPE_INPUT: u16 = 0x0206;
const PTYPE_RUMBLE: u16 = 0x010b;
const PTYPE_TERMINATION: u16 = 0x0109;
const PTYPE_HDR: u16 = 0x010e;
const PTYPE_RUMBLE_TRIGGERS: u16 = 0x5500;
const PTYPE_SET_MOTION_EVENT: u16 = 0x5501;
const PTYPE_SET_RGB_LED: u16 = 0x5502;
const PTYPE_SET_ADAPTIVE_TRIGGERS: u16 = 0x5503;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PERIODIC_PING_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reliability {
    Reliable,
    /// Unreliable but sequenced: dropped if it arrives after a later packet on its
    /// channel, reliable ones included.
    Unreliable,
    Unsequenced,
}

#[derive(Debug)]
pub enum ControlCommand {
    Send {
        ptype: u16,
        payload: Vec<u8>,
        channel: u8,
        reliability: Reliability,
    },
    RequestIdr,
    InvalidateRefs {
        start: u32,
        end: u32,
    },
    AckLtr(u32),
    Stop,
}

#[derive(Clone)]
pub struct ControlHandle {
    tx: Sender<ControlCommand>,
}

impl ControlHandle {
    pub fn send(&self, ptype: u16, payload: Vec<u8>, channel: u8, reliability: Reliability) {
        let _ = self.tx.send(ControlCommand::Send {
            ptype,
            payload,
            channel,
            reliability,
        });
    }
    pub fn request_idr(&self) {
        let _ = self.tx.send(ControlCommand::RequestIdr);
    }
    /// Ask the host to stop referencing frames `start..=end` (lighter than an IDR).
    pub fn invalidate_refs(&self, start: u32, end: u32) {
        let _ = self.tx.send(ControlCommand::InvalidateRefs { start, end });
    }
    /// Acknowledge a long-term reference frame so the host may use it for recovery.
    pub fn ack_ltr(&self, frame: u32) {
        let _ = self.tx.send(ControlCommand::AckLtr(frame));
    }
    pub fn stop(&self) {
        let _ = self.tx.send(ControlCommand::Stop);
    }
}

struct Framer {
    cipher: StreamCipher,
    v2: bool,
    seq: u32,
}

impl Framer {
    /// `0x0001 ‖ LE16(len) ‖ LE32(seq) ‖ tag ‖ E(LE16 type ‖ LE16 paylen ‖ payload)`
    fn seal(&mut self, ptype: u16, payload: &[u8]) -> Vec<u8> {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let mut plain = Vec::with_capacity(4 + payload.len());
        plain.extend_from_slice(&ptype.to_le_bytes());
        plain.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        plain.extend_from_slice(payload);
        let tag = if self.v2 {
            self.cipher.seal(&tagged_iv(seq, b'C', b'C'), &mut plain)
        } else {
            let mut iv = [0u8; 16];
            iv[0] = seq as u8;
            self.cipher.seal(&iv, &mut plain)
        };
        let mut out = Vec::with_capacity(8 + TAG_LEN + plain.len());
        out.extend_from_slice(&0x0001u16.to_le_bytes());
        out.extend_from_slice(&((4 + TAG_LEN + plain.len()) as u16).to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&tag);
        out.extend_from_slice(&plain);
        out
    }

    /// Returns `(type, payload)`.
    fn open(&self, data: &[u8]) -> Option<(u16, Vec<u8>)> {
        let kind = u16::from_le_bytes(data.get(..2)?.try_into().ok()?);
        let (len, hdr) = match kind {
            0x0001 => (
                u16::from_le_bytes(data.get(2..4)?.try_into().ok()?) as usize,
                4,
            ),
            0x0002 => (
                u32::from_le_bytes(data.get(2..6)?.try_into().ok()?) as usize,
                6,
            ),
            _ => return None,
        };
        let body = data.get(hdr..hdr + len)?;
        let seq = u32::from_le_bytes(body.get(..4)?.try_into().ok()?);
        let tag = body.get(4..4 + TAG_LEN)?;
        let mut plain = body.get(4 + TAG_LEN..)?.to_vec();
        let ok = if self.v2 {
            self.cipher
                .open(&tagged_iv(seq, b'H', b'C'), tag, &mut plain)
        } else {
            let mut iv = [0u8; 16];
            iv[0] = seq as u8;
            self.cipher.open(&iv, tag, &mut plain)
        };
        if !ok {
            return None;
        }
        let ptype = u16::from_le_bytes(plain.get(..2)?.try_into().ok()?);
        // Normal frames carry a V2 header (type + length); jumbo frames a V1 header (type only).
        let payload = if kind == 0x0001 {
            plain.get(4..)?
        } else {
            plain.get(2..)?
        };
        Some((ptype, payload.to_vec()))
    }
}

/// Connect and start the control thread. Blocks until the ENet connection is
/// established (or fails).
pub fn start(
    host: IpAddr,
    neg: &Negotiated,
    key: [u8; 16],
    events: Sender<SessionEvent>,
    saw_video: Arc<AtomicBool>,
    stats: Arc<crate::video::VideoStats>,
) -> Result<(ControlHandle, std::thread::JoinHandle<()>)> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<()>>(1);
    let remote = SocketAddr::new(host, neg.control_port);
    let framer = Framer {
        cipher: StreamCipher::new(key),
        v2: neg.encryption & SS_ENC_CONTROL_V2 != 0,
        seq: 0,
    };
    let connect_data = neg.control_connect_data;

    let thread = std::thread::Builder::new()
        .name("ml-control".into())
        .spawn(move || {
            if let Err(e) = run(
                remote,
                connect_data,
                framer,
                rx,
                ready_tx.clone(),
                events.clone(),
                saw_video,
                &stats,
            ) {
                tracing::error!("control stream: {e}");
                let _ = ready_tx.send(Err(e));
                let _ = events.send(SessionEvent::Terminated(TerminationReason::ConnectionLost));
            }
        })?;

    match ready_rx.recv_timeout(CONNECT_TIMEOUT + Duration::from_secs(1)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(Error::Timeout("control stream connect")),
    }
    let handle = ControlHandle { tx };
    // Start A (IDR request) and Start B kick off encoding on the host.
    handle.request_idr();
    handle.send(
        PTYPE_START_B,
        vec![0],
        CHANNEL_GENERIC,
        Reliability::Reliable,
    );
    Ok((handle, thread))
}

fn run(
    remote: SocketAddr,
    connect_data: u32,
    mut framer: Framer,
    rx: Receiver<ControlCommand>,
    ready: Sender<Result<()>>,
    events: Sender<SessionEvent>,
    saw_video: Arc<AtomicBool>,
    stats: &crate::video::VideoStats,
) -> Result<()> {
    let bind: SocketAddr = if remote.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let socket = UdpSocket::bind(bind)?;
    let mut host = enet::Host::new(
        socket,
        enet::HostSettings {
            peer_limit: 1,
            channel_limit: CHANNEL_COUNT,
            ..Default::default()
        },
    )
    .map_err(|e| Error::Protocol(format!("ENet host: {e:?}")))?;
    let peer_id = host
        .connect(remote, CHANNEL_COUNT, connect_data)
        .map_err(|_| Error::Protocol("ENet connect failed".into()))?
        .id();

    // Wait for CONNECT.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        match host.service().map_err(Error::Io)? {
            Some(enet::Event::Connect { .. }) => break,
            Some(enet::Event::Disconnect { .. }) => {
                return Err(Error::Protocol("control stream refused".into()));
            }
            Some(_) => {}
            None if Instant::now() > deadline => {
                return Err(Error::Timeout("control stream connect"));
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    host.peer_mut(peer_id).set_timeout(2, 10_000, 10_000);
    host.flush();
    let _ = ready.send(Ok(()));
    tracing::info!(%remote, "control stream connected");

    let mut last_ping = Instant::now() - PERIODIC_PING_INTERVAL;
    let ping_payload = {
        let mut p = Vec::with_capacity(8);
        p.extend_from_slice(&4u32.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p
    };

    let send = |host: &mut enet::Host<UdpSocket>,
                framer: &mut Framer,
                ptype: u16,
                payload: &[u8],
                channel: u8,
                rel: Reliability| {
        let data = framer.seal(ptype, payload);
        let packet = match rel {
            Reliability::Reliable => enet::Packet::reliable(data.as_slice()),
            Reliability::Unreliable => enet::Packet::unreliable(data.as_slice()),
            Reliability::Unsequenced => enet::Packet::unreliable_unsequenced(data.as_slice()),
        };
        let channel = if (channel as usize) < CHANNEL_COUNT {
            channel
        } else {
            0
        };
        if let Err(e) = host.peer_mut(peer_id).send(channel, &packet) {
            tracing::warn!("control send failed: {e:?}");
        }
    };

    loop {
        // Drain commands (wait up to 1 ms so we keep servicing ENet).
        let mut stop = false;
        let mut sent = false;
        let first = rx.recv_timeout(Duration::from_millis(1));
        let mut pending_rfi: Option<(u32, u32)> = None;
        let mut handle_cmd = |cmd: ControlCommand,
                              host: &mut enet::Host<UdpSocket>,
                              framer: &mut Framer| match cmd {
            ControlCommand::Send {
                ptype,
                payload,
                channel,
                reliability,
            } => {
                send(host, framer, ptype, &payload, channel, reliability);
                sent = true;
            }
            ControlCommand::RequestIdr => {
                tracing::debug!("requesting IDR frame");
                send(
                    host,
                    framer,
                    PTYPE_REQUEST_IDR,
                    &[0, 0],
                    CHANNEL_URGENT,
                    Reliability::Reliable,
                );
                sent = true;
            }
            ControlCommand::InvalidateRefs { start, end } => {
                // Coalesce bursts (one per dropped frame) into a single request.
                pending_rfi = Some(match pending_rfi {
                    Some((s, _)) => (s, end),
                    None => (start, end),
                });
            }
            ControlCommand::AckLtr(frame) => {
                let mut p = frame.to_le_bytes().to_vec();
                p.extend_from_slice(&[0; 4]);
                send(
                    host,
                    framer,
                    PTYPE_LTR_ACK,
                    &p,
                    CHANNEL_URGENT,
                    Reliability::Reliable,
                );
                sent = true;
            }
            ControlCommand::Stop => stop = true,
        };
        match first {
            Ok(cmd) => {
                handle_cmd(cmd, &mut host, &mut framer);
                while let Ok(cmd) = rx.try_recv() {
                    handle_cmd(cmd, &mut host, &mut framer);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => stop = true,
        }
        if let Some((start, end)) = pending_rfi {
            tracing::debug!(start, end, "requesting reference frame invalidation");
            // SS_RFI_REQUEST: first, reserved, last, reserved[3] (all LE32)
            let mut p = Vec::with_capacity(24);
            p.extend_from_slice(&start.to_le_bytes());
            p.extend_from_slice(&[0; 4]);
            p.extend_from_slice(&end.to_le_bytes());
            p.extend_from_slice(&[0; 12]);
            send(
                &mut host,
                &mut framer,
                PTYPE_INVALIDATE_REFS,
                &p,
                CHANNEL_URGENT,
                Reliability::Reliable,
            );
            sent = true;
        }
        if stop {
            host.peer_mut(peer_id).disconnect_now(0);
            host.flush();
            return Ok(());
        }
        if last_ping.elapsed() >= PERIODIC_PING_INTERVAL {
            send(
                &mut host,
                &mut framer,
                PTYPE_PERIODIC_PING,
                &ping_payload,
                CHANNEL_GENERIC,
                Reliability::Reliable,
            );
            last_ping = Instant::now();
            sent = true;
            let peer = host.peer(peer_id);
            stats
                .rtt_ms
                .store(peer.round_trip_time().as_millis() as u32, Ordering::Relaxed);
            stats.rtt_var_ms.store(
                peer.round_trip_time_variance().as_millis() as u32,
                Ordering::Relaxed,
            );
        }
        if sent {
            host.flush();
        }

        while let Some(event) = host.service().map_err(Error::Io)? {
            match event {
                enet::Event::Receive { packet, .. } => {
                    let Some((ptype, payload)) = framer.open(packet.data()) else {
                        tracing::debug!(
                            "undecryptable control packet ({} bytes)",
                            packet.data().len()
                        );
                        continue;
                    };
                    if let Some(reason) = handle_message(ptype, &payload, &events, &saw_video) {
                        host.peer_mut(peer_id).disconnect_now(0);
                        host.flush();
                        let _ = events.send(SessionEvent::Terminated(reason));
                        return Ok(());
                    }
                }
                enet::Event::Disconnect { .. } => {
                    tracing::warn!("control stream disconnected by host");
                    let _ =
                        events.send(SessionEvent::Terminated(TerminationReason::ConnectionLost));
                    return Ok(());
                }
                enet::Event::Connect { .. } => {}
            }
        }
    }
}

/// Handle a host → client control message. Returns a termination reason when the session ends.
fn handle_message(
    ptype: u16,
    p: &[u8],
    events: &Sender<SessionEvent>,
    saw_video: &AtomicBool,
) -> Option<TerminationReason> {
    let le16 = |o: usize| p.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    match ptype {
        PTYPE_TERMINATION => {
            let reason = if p.len() >= 4 {
                let code = u32::from_be_bytes(p[..4].try_into().unwrap());
                tracing::info!("host terminated session: 0x{code:08x}");
                match code {
                    0x8003_0023 if saw_video.load(Ordering::Relaxed) => TerminationReason::Graceful,
                    0x8003_0023 => TerminationReason::EarlyTermination,
                    0x800e_9302 => TerminationReason::ProtectedContent,
                    0x800e_9403 => TerminationReason::FrameConversion,
                    c => TerminationReason::HostError(c),
                }
            } else {
                match le16(0) {
                    Some(0x0100) if saw_video.load(Ordering::Relaxed) => {
                        TerminationReason::Graceful
                    }
                    Some(0x0100) => TerminationReason::EarlyTermination,
                    c => TerminationReason::HostError(c.unwrap_or(0) as u32),
                }
            };
            Some(reason)
        }
        PTYPE_RUMBLE => {
            // 4 unused bytes, then controller, low, high (LE16 each)
            if let (Some(c), Some(lo), Some(hi)) = (le16(4), le16(6), le16(8)) {
                let _ = events.send(SessionEvent::Rumble {
                    controller: c,
                    low_freq: lo,
                    high_freq: hi,
                });
            }
            None
        }
        PTYPE_RUMBLE_TRIGGERS => {
            if let (Some(c), Some(l), Some(r)) = (le16(0), le16(2), le16(4)) {
                let _ = events.send(SessionEvent::RumbleTriggers {
                    controller: c,
                    left: l,
                    right: r,
                });
            }
            None
        }
        PTYPE_HDR => {
            let _ = events.send(SessionEvent::HdrMode(p.first().copied().unwrap_or(0) != 0));
            None
        }
        PTYPE_SET_MOTION_EVENT => {
            // LE16 controller, LE16 report rate (0 = off), u8 motion type
            if let (Some(c), Some(rate), Some(&kind)) = (le16(0), le16(2), p.get(4)) {
                let _ = events.send(SessionEvent::SetMotionEvent {
                    controller: c,
                    motion_type: kind,
                    report_rate_hz: rate,
                });
            }
            None
        }
        PTYPE_SET_RGB_LED => {
            if let (Some(c), Some(rgb)) = (le16(0), p.get(2..5)) {
                let _ = events.send(SessionEvent::SetLed {
                    controller: c,
                    rgb: [rgb[0], rgb[1], rgb[2]],
                });
            }
            None
        }
        PTYPE_SET_ADAPTIVE_TRIGGERS => {
            // LE16 controller, flags, type left, type right, left[10], right[10]
            if let (Some(c), Some(h), Some(l), Some(r)) =
                (le16(0), p.get(2..5), p.get(5..15), p.get(15..25))
            {
                let _ = events.send(SessionEvent::AdaptiveTriggers(AdaptiveTriggers {
                    controller: c,
                    flags: h[0],
                    left_type: h[1],
                    right_type: h[2],
                    left: l.try_into().unwrap(),
                    right: r.try_into().unwrap(),
                }));
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sunshine_controller_messages() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let saw = AtomicBool::new(true);
        // Gyro at 100 Hz for controller 1.
        handle_message(PTYPE_SET_MOTION_EVENT, &[1, 0, 100, 0, 2], &tx, &saw);
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionEvent::SetMotionEvent { controller: 1, motion_type: 2, report_rate_hz: 100 })
        ));
        handle_message(PTYPE_SET_RGB_LED, &[0, 0, 255, 16, 32], &tx, &saw);
        assert!(matches!(rx.try_recv(), Ok(SessionEvent::SetLed { controller: 0, rgb: [255, 16, 32] })));

        let mut p = vec![2, 0, AdaptiveTriggers::LEFT | AdaptiveTriggers::RIGHT, 0x21, 0x26];
        p.extend(1..=10u8);
        p.extend(11..=20u8);
        handle_message(PTYPE_SET_ADAPTIVE_TRIGGERS, &p, &tx, &saw);
        let Ok(SessionEvent::AdaptiveTriggers(t)) = rx.try_recv() else { panic!() };
        assert_eq!((t.controller, t.left_type, t.right_type, t.left[0], t.right[9]), (2, 0x21, 0x26, 1, 20));
        // In SDL's DS5EffectsState_t: enable bits, right effect at 10, left at 21.
        let e = t.ds5_effect();
        assert_eq!(e[0], 0x0C);
        assert_eq!((e[10], e[11], e[20]), (0x26, 11, 20));
        assert_eq!((e[21], e[22], e[31]), (0x21, 1, 10));
        assert!(e[32..].iter().all(|&b| b == 0), "lightbar and other fields untouched");

        // Truncated messages are ignored.
        handle_message(PTYPE_SET_ADAPTIVE_TRIGGERS, &p[..20], &tx, &saw);
        handle_message(PTYPE_SET_RGB_LED, &[0, 0, 1], &tx, &saw);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn frame_roundtrip_via_host_iv() {
        // Seal as the "host" would (H/C tags) and open with the client framer.
        let key = [9u8; 16];
        let cipher = StreamCipher::new(key);
        let mut plain = vec![];
        plain.extend_from_slice(&PTYPE_HDR.to_le_bytes());
        plain.extend_from_slice(&1u16.to_le_bytes());
        plain.push(1);
        let seq = 5u32;
        let tag = cipher.seal(&tagged_iv(seq, b'H', b'C'), &mut plain);
        let mut pkt = vec![];
        pkt.extend_from_slice(&1u16.to_le_bytes());
        pkt.extend_from_slice(&((4 + 16 + plain.len()) as u16).to_le_bytes());
        pkt.extend_from_slice(&seq.to_le_bytes());
        pkt.extend_from_slice(&tag);
        pkt.extend_from_slice(&plain);
        let framer = Framer {
            cipher,
            v2: true,
            seq: 0,
        };
        assert_eq!(framer.open(&pkt), Some((PTYPE_HDR, vec![1])));
    }
}
