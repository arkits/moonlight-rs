//! Control stream server (ENet on UDP 47999): IDR requests, input, pings,
//! and session termination, AES-GCM framed when control encryption v2 is on.

use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use moonlight_stream::crypto::{StreamCipher, TAG_LEN, tagged_iv};
use rusty_enet as enet;

use crate::host::LaunchSession;
use crate::input::{Feedback, InputEvent};
use crate::rtsp::SS_ENC_CONTROL_V2;
use crate::stream::{Shared, StreamParams};

const CHANNEL_COUNT: usize = 0x30;
const PTYPE_INVALIDATE_REFS: u16 = 0x0301;
const PTYPE_REQUEST_IDR: u16 = 0x0302;
const PTYPE_START_A: u16 = 0x0305;
const PTYPE_INPUT: u16 = 0x0206;
const PTYPE_TERMINATION: u16 = 0x0109;
const PTYPE_RUMBLE: u16 = 0x010b;
const PTYPE_HDR_MODE: u16 = 0x010e;

/// `enabled` + `SS_HDR_METADATA` (BT.2020 mastering display, 1000-nit peak).
fn hdr_mode_payload(enabled: bool) -> Vec<u8> {
    let mut p = vec![enabled as u8];
    // Primaries R, G, B and white point in 0.00002 units, then luminance values.
    for v in [35400u16, 14600, 8500, 39850, 6550, 2300, 15635, 16450, 1000, 1, 1000, 400, 1000] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p
}
const PTYPE_ENCRYPTED: u16 = 0x0001;
/// `0x80030023`: the host ended the session normally.
pub const TERM_GRACEFUL: u32 = 0x8003_0023;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest the control thread waits for the client before looking at everything else.
const IDLE_WAIT: Duration = Duration::from_millis(5);

/// Encodes/decodes control messages in the negotiated framing.
pub struct Framer {
    cipher: Option<StreamCipher>,
    seq: u32,
}

impl Framer {
    pub fn new(cipher: Option<StreamCipher>) -> Self {
        Self { cipher, seq: 0 }
    }

    /// Host → client message.
    pub fn seal(&mut self, ptype: u16, payload: &[u8]) -> Vec<u8> {
        let mut plain = Vec::with_capacity(4 + payload.len());
        plain.extend_from_slice(&ptype.to_le_bytes());
        plain.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        plain.extend_from_slice(payload);
        let Some(cipher) = &self.cipher else { return plain };
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let tag = cipher.seal(&tagged_iv(seq, b'H', b'C'), &mut plain);
        let mut out = Vec::with_capacity(8 + TAG_LEN + plain.len());
        out.extend_from_slice(&PTYPE_ENCRYPTED.to_le_bytes());
        out.extend_from_slice(&((4 + TAG_LEN + plain.len()) as u16).to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&tag);
        out.extend_from_slice(&plain);
        out
    }

    /// Client → host message: `(type, payload)`.
    pub fn open(&self, data: &[u8]) -> Option<(u16, Vec<u8>)> {
        let le16 = |b: &[u8], o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
        let kind = le16(data, 0)?;
        let plain = match &self.cipher {
            Some(cipher) if kind == PTYPE_ENCRYPTED => {
                let len = le16(data, 2)? as usize;
                let body = data.get(4..4 + len)?;
                let seq = u32::from_le_bytes(body.get(..4)?.try_into().ok()?);
                let tag = body.get(4..4 + TAG_LEN)?;
                let mut plain = body.get(4 + TAG_LEN..)?.to_vec();
                if !cipher.open(&tagged_iv(seq, b'C', b'C'), tag, &mut plain) {
                    return None;
                }
                plain
            }
            // Encryption negotiated: refuse anything unencrypted.
            Some(_) => return None,
            None => data.to_vec(),
        };
        let ptype = le16(&plain, 0)?;
        let len = (le16(&plain, 2)? as usize).min(plain.len().saturating_sub(4));
        Some((ptype, plain[4..4 + len].to_vec()))
    }
}

pub fn run(sock: UdpSocket, launch: LaunchSession, params: StreamParams, shared: Arc<Shared>, input: Sender<InputEvent>, feedback: crossbeam_channel::Receiver<Feedback>) {
    let cipher = (params.encryption & SS_ENC_CONTROL_V2 != 0).then(|| StreamCipher::new(launch.rikey));
    let mut framer = Framer::new(cipher);
    let mut host = match enet::Host::new(sock, enet::HostSettings { peer_limit: 4, channel_limit: CHANNEL_COUNT, ..Default::default() }) {
        Ok(h) => h,
        Err(e) => {
            tracing::error!("control: ENet host: {e:?}");
            shared.stop.store(true, Ordering::Relaxed);
            return;
        }
    };
    let mut peer: Option<enet::PeerID> = None;
    let started = Instant::now();

    loop {
        // A media thread failed, or the host is ending the session: tell the client.
        let fatal = *shared.fatal.lock().unwrap();
        if shared.stopping() || fatal.is_some() {
            if let Some(id) = peer {
                let code = fatal.unwrap_or(TERM_GRACEFUL);
                tracing::info!("ending session (0x{code:08x})");
                let msg = framer.seal(PTYPE_TERMINATION, &code.to_be_bytes());
                let _ = host.peer_mut(id).send(0, &enet::Packet::reliable(msg.as_slice()));
                host.flush();
                host.peer_mut(id).disconnect_later(0);
                let until = Instant::now() + Duration::from_millis(300);
                while Instant::now() < until {
                    if let Ok(Some(enet::Event::Disconnect { .. })) = host.service() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            shared.stop.store(true, Ordering::Relaxed);
            return;
        }
        if peer.is_none() && started.elapsed() > CONNECT_TIMEOUT {
            tracing::warn!("client never connected the control stream");
            shared.stop.store(true, Ordering::Relaxed);
            return;
        }

        let mut idle = true;
        if let Some(id) = peer {
            let mut sent = false;
            while let Ok(Feedback::Rumble { index, low, high }) = feedback.try_recv() {
                // 4 unused bytes, then controller, low-frequency and high-frequency motors (LE16).
                let mut p = vec![0u8; 4];
                for v in [index as u16, low, high] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                let msg = framer.seal(PTYPE_RUMBLE, &p);
                let _ = host.peer_mut(id).send(1, &enet::Packet::reliable(msg.as_slice()));
                sent = true;
            }
            if sent {
                host.flush();
            }
        }
        loop {
            let event = match host.service() {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!("control socket: {e}");
                    break;
                }
            };
            idle = false;
            match event {
                enet::Event::Connect { peer: p, data } => {
                    tracing::info!(addr = ?p.address(), data, "control stream connected");
                    p.set_timeout(2, 10_000, 10_000);
                    peer = Some(p.id());
                    if params.color.hdr {
                        let msg = framer.seal(PTYPE_HDR_MODE, &hdr_mode_payload(true));
                        let _ = p.send(0, &enet::Packet::reliable(msg.as_slice()));
                        tracing::info!("HDR stream: sent HDR mode to the client");
                    }
                }
                enet::Event::Disconnect { peer: p, .. } => {
                    if peer == Some(p.id()) {
                        tracing::info!("client disconnected the control stream");
                        shared.stop.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                enet::Event::Receive { packet, .. } => {
                    let Some((ptype, payload)) = framer.open(packet.data()) else {
                        tracing::debug!(len = packet.data().len(), "undecodable control packet");
                        continue;
                    };
                    handle(ptype, &payload, &shared, &input);
                }
            }
        }
        if idle {
            // Wake the moment the client sends something (input, an IDR request), not on
            // the next tick. The timeout bounds how late rumble and ENet's timers run.
            crate::rt::wait_readable(host.socket(), IDLE_WAIT);
        }
    }
}

fn handle(ptype: u16, payload: &[u8], shared: &Shared, input: &Sender<InputEvent>) {
    match ptype {
        PTYPE_REQUEST_IDR | PTYPE_START_A => {
            tracing::debug!("client requested an IDR frame");
            shared.idr.store(true, Ordering::Relaxed);
        }
        PTYPE_INVALIDATE_REFS => {
            // LE64 first, LE64 last, LE64 reserved. Merge with a pending request.
            let le = |o: usize| payload.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as u32);
            match (le(0), le(8)) {
                (Some(start), Some(end)) => {
                    tracing::debug!(start, end, "client asked to invalidate reference frames");
                    let mut rfi = shared.rfi.lock().unwrap();
                    *rfi = Some(match *rfi {
                        Some((s, e)) => (s.min(start), e.max(end)),
                        None => (start, end),
                    });
                }
                _ => shared.idr.store(true, Ordering::Relaxed),
            }
        }
        PTYPE_INPUT => {
            if let Some(ev) = InputEvent::parse(payload) {
                let _ = input.send(ev);
            }
        }
        _ => tracing::trace!(ptype, len = payload.len(), "control message"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_client_framing_and_seals_for_client() {
        let key = [3u8; 16];
        // Seal the way the client does: 'C','C' IV tags.
        let c = StreamCipher::new(key);
        let mut plain = Vec::new();
        plain.extend_from_slice(&PTYPE_REQUEST_IDR.to_le_bytes());
        plain.extend_from_slice(&2u16.to_le_bytes());
        plain.extend_from_slice(&[0, 0]);
        let tag = c.seal(&tagged_iv(9, b'C', b'C'), &mut plain);
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&1u16.to_le_bytes());
        pkt.extend_from_slice(&((4 + 16 + plain.len()) as u16).to_le_bytes());
        pkt.extend_from_slice(&9u32.to_le_bytes());
        pkt.extend_from_slice(&tag);
        pkt.extend_from_slice(&plain);
        let mut f = Framer::new(Some(StreamCipher::new(key)));
        assert_eq!(f.open(&pkt), Some((PTYPE_REQUEST_IDR, vec![0, 0])));
        // And our sealed output opens with the client's 'H','C' tags.
        let out = f.seal(PTYPE_TERMINATION, &TERM_GRACEFUL.to_be_bytes());
        let body = &out[4..];
        let seq = u32::from_le_bytes(body[..4].try_into().unwrap());
        let mut ct = body[20..].to_vec();
        assert!(c.open(&tagged_iv(seq, b'H', b'C'), &body[4..20], &mut ct));
        assert_eq!(&ct[..2], &PTYPE_TERMINATION.to_le_bytes());
    }
}
