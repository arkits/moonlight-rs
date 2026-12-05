//! RTSP server (TCP 48010): session negotiation before streaming starts.
//!
//! Like Sunshine, every request arrives on its own TCP connection and the
//! connection is closed after the response. With `rtspenc://` session URLs the
//! messages are AES-GCM framed with the launch's `rikey`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use moonlight_stream::crypto::{StreamCipher, TAG_LEN, tagged_iv};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::host::{Host, LaunchSession};
use crate::stream::StreamParams;

pub const RTSP_PORT: u16 = 48010;
pub const VIDEO_PORT: u16 = 47998;
pub const CONTROL_PORT: u16 = 47999;
pub const AUDIO_PORT: u16 = 48000;

const ENCRYPTED_BIT: u32 = 0x8000_0000;
pub const SS_ENC_CONTROL_V2: u32 = 0x01;
pub const SS_ENC_VIDEO: u32 = 0x02;
pub const SS_ENC_AUDIO: u32 = 0x04;

/// Opus layouts advertised in DESCRIBE, in Sunshine's order:
/// stereo, HQ stereo, 5.1, HQ 5.1, 7.1, HQ 7.1. `(channels, streams, coupled, mapping)`.
pub const OPUS_LAYOUTS: [(u8, u8, u8, &[u8]); 6] = [
    (2, 1, 1, &[0, 1]),
    (2, 1, 1, &[0, 1]),
    (6, 4, 2, &[0, 1, 2, 3, 4, 5]),
    (6, 6, 0, &[0, 1, 2, 3, 4, 5]),
    (8, 5, 3, &[0, 1, 2, 3, 4, 5, 6, 7]),
    (8, 8, 0, &[0, 1, 2, 3, 4, 5, 6, 7]),
];

static RESPONSE_SEQ: AtomicU32 = AtomicU32::new(0);

pub async fn serve(host: Arc<Host>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("::", RTSP_PORT)).await.or(TcpListener::bind(("0.0.0.0", RTSP_PORT)).await)?;
    tracing::info!("RTSP on :{RTSP_PORT}");
    loop {
        let Ok((stream, peer)) = listener.accept().await else { continue };
        let host = host.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(host, stream, peer.ip()).await {
                tracing::debug!(%peer, "RTSP: {e}");
            }
        });
    }
}

struct Request {
    method: String,
    target: String,
    cseq: String,
    headers: Vec<(String, String)>,
    payload: String,
}

fn parse(raw: &[u8]) -> anyhow::Result<Request> {
    let text = String::from_utf8_lossy(raw);
    let (head, payload) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    let cseq = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("CSeq")).map(|(_, v)| v.clone()).unwrap_or_else(|| "0".into());
    Ok(Request { method, target, cseq, headers, payload: payload.to_string() })
}

async fn read_message(stream: &mut TcpStream, cipher: Option<&StreamCipher>) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk)).await??;
        if n == 0 {
            anyhow::bail!("connection closed mid-request");
        }
        buf.extend_from_slice(&chunk[..n]);
        // Encrypted framing: BE32(0x80000000 | len) ‖ BE32(seq) ‖ tag[16] ‖ ciphertext
        if buf.len() >= 4 && u32::from_be_bytes(buf[..4].try_into().unwrap()) & ENCRYPTED_BIT != 0 {
            let len = (u32::from_be_bytes(buf[..4].try_into().unwrap()) & !ENCRYPTED_BIT) as usize;
            if buf.len() < 8 + TAG_LEN + len {
                continue;
            }
            let cipher = cipher.ok_or_else(|| anyhow::anyhow!("encrypted RTSP without a launch key"))?;
            let seq = u32::from_be_bytes(buf[4..8].try_into().unwrap());
            let tag = buf[8..8 + TAG_LEN].to_vec();
            let mut body = buf[8 + TAG_LEN..8 + TAG_LEN + len].to_vec();
            if !cipher.open(&tagged_iv(seq, b'C', b'R'), &tag, &mut body) {
                anyhow::bail!("RTSP request failed to decrypt");
            }
            return Ok(body);
        }
        // Plain text: headers, then Content-length bytes of payload.
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let len = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
            if buf.len() >= end + 4 + len {
                return Ok(buf);
            }
        }
        if buf.len() > 1 << 20 {
            anyhow::bail!("RTSP request too large");
        }
    }
}

async fn handle_connection(host: Arc<Host>, mut stream: TcpStream, peer: std::net::IpAddr) -> anyhow::Result<()> {
    stream.set_nodelay(true)?;
    let launch = host.launch.lock().unwrap().clone();
    let cipher = launch.as_ref().filter(|l| l.encrypted_rtsp).map(|l| StreamCipher::new(l.rikey));
    let raw = read_message(&mut stream, cipher.as_ref()).await?;
    let req = parse(&raw)?;
    tracing::debug!(method = %req.method, target = %req.target, "RTSP");

    let (status, headers, payload) = match launch {
        None => (454, vec![], String::new()),
        Some(launch) => respond_to(&host, &launch, &req, peer),
    };

    let mut msg = format!("RTSP/1.0 {status} {}\r\nCSeq: {}\r\n", if status == 200 { "OK" } else { "Error" }, req.cseq);
    for (k, v) in headers {
        msg.push_str(&format!("{k}: {v}\r\n"));
    }
    if !payload.is_empty() {
        msg.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    msg.push_str("\r\n");
    msg.push_str(&payload);

    let wire = match &cipher {
        None => msg.into_bytes(),
        Some(c) => {
            let seq = RESPONSE_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut body = msg.into_bytes();
            let len = body.len() as u32;
            let tag = c.seal(&tagged_iv(seq, b'H', b'R'), &mut body);
            let mut out = Vec::with_capacity(24 + body.len());
            out.extend_from_slice(&(ENCRYPTED_BIT | len).to_be_bytes());
            out.extend_from_slice(&seq.to_be_bytes());
            out.extend_from_slice(&tag);
            out.extend_from_slice(&body);
            out
        }
    };
    stream.write_all(&wire).await?;
    stream.shutdown().await?;
    Ok(())
}

fn respond_to(host: &Arc<Host>, launch: &LaunchSession, req: &Request, peer: std::net::IpAddr) -> (u16, Vec<(&'static str, String)>, String) {
    match req.method.as_str() {
        "OPTIONS" => (200, vec![], String::new()),
        "DESCRIBE" => (200, vec![], describe(host, host.options.encrypt_video.wanted_for(peer))),
        "SETUP" => {
            let kind = req.target.split('=').nth(1).and_then(|t| t.split('/').next()).unwrap_or_default();
            let port = match kind {
                "audio" => AUDIO_PORT,
                "video" => VIDEO_PORT,
                "control" => CONTROL_PORT,
                _ => return (404, vec![], String::new()),
            };
            let mut h = vec![("Session", "DEADBEEFCAFE;timeout = 90".to_string()), ("Transport", format!("server_port={port}"))];
            if kind == "control" {
                h.push(("X-SS-Connect-Data", launch.connect_data.to_string()));
            } else {
                h.push(("X-SS-Ping-Payload", String::from_utf8_lossy(&launch.ping_payload).into_owned()));
            }
            (200, h, String::new())
        }
        "ANNOUNCE" => {
            let params = StreamParams::from_sdp(&req.payload, launch);
            tracing::info!(?params, "client stream parameters");
            *host.announced.lock().unwrap() = Some(params);
            (200, vec![], String::new())
        }
        "PLAY" => {
            let params = host.announced.lock().unwrap().clone();
            let Some(params) = params else { return (400, vec![], String::new()) };
            // The old stream must release its UDP ports first.
            host.stop_stream();
            match crate::stream::start(host.clone(), launch.clone(), params) {
                Ok(handle) => {
                    *host.stream.lock().unwrap() = Some(handle);
                    (200, vec![], String::new())
                }
                Err(e) => {
                    tracing::error!("could not start stream: {e:#}");
                    (500, vec![], String::new())
                }
            }
        }
        _ => {
            let _ = &req.headers;
            (501, vec![], String::new())
        }
    }
}

/// Host capabilities, in the attribute format clients `strstr()` for.
fn describe(host: &Host, encrypt_video: bool) -> String {
    use moonlight_common::stream_config::ServerCodecModeSupport as S;
    let scm = S::from_bits_retain(host.codec_support);
    let mut sdp = String::new();
    sdp.push_str("a=x-ss-general.featureFlags:0\r\n");
    sdp.push_str(&format!("a=x-ss-general.encryptionSupported:{}\r\n", SS_ENC_CONTROL_V2 | SS_ENC_VIDEO | SS_ENC_AUDIO));
    let requested = if encrypt_video { SS_ENC_CONTROL_V2 | SS_ENC_VIDEO } else { SS_ENC_CONTROL_V2 };
    sdp.push_str(&format!("a=x-ss-general.encryptionRequested:{requested}\r\n"));
    if host.rfi {
        sdp.push_str("a=x-nv-video[0].refPicInvalidation:1\r\n");
    }
    if scm.intersects(S::HEVC | S::HEVC_MAIN10) {
        sdp.push_str("sprop-parameter-sets=AAAAAU\r\n");
    }
    if scm.intersects(S::AV1_MAIN8 | S::AV1_MAIN10) {
        sdp.push_str("a=rtpmap:98 AV1/90000\r\n");
    }
    for (i, (ch, streams, coupled, mapping)) in OPUS_LAYOUTS.iter().enumerate() {
        let mut m: Vec<u8> = mapping.to_vec();
        // Clients rotate normal-quality surround mappings right from index 3
        // (a GFE quirk); pre-rotate left so they end up where we encode them.
        if i == 2 || i == 4 {
            m[3..].rotate_left(1);
        }
        let digits: String = m.iter().map(|d| char::from(b'0' + d)).collect();
        sdp.push_str(&format!("a=fmtp:97 surround-params={ch}{streams}{coupled}{digits}\r\n"));
    }
    sdp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_announce() {
        let r = parse(b"ANNOUNCE streamid=control/13/0 RTSP/1.0\r\nCSeq: 6\r\nContent-length: 5\r\n\r\nv=0\r\n").unwrap();
        assert_eq!((r.method.as_str(), r.cseq.as_str()), ("ANNOUNCE", "6"));
        assert_eq!(r.payload, "v=0\r\n");
    }

    #[test]
    fn client_parses_our_surround_params() {
        // Our DESCRIBE must round-trip through the client's parser to the layout we encode.
        let mut sdp = String::new();
        for (i, (ch, streams, coupled, mapping)) in OPUS_LAYOUTS.iter().enumerate() {
            let mut m: Vec<u8> = mapping.to_vec();
            if i == 2 || i == 4 {
                m[3..].rotate_left(1);
            }
            let digits: String = m.iter().map(|d| char::from(b'0' + d)).collect();
            sdp.push_str(&format!("a=fmtp:97 surround-params={ch}{streams}{coupled}{digits}\r\n"));
        }
        let cfg = moonlight_stream::rtsp::parse_opus_config(&sdp, 6, false).unwrap();
        assert_eq!((cfg.streams, cfg.coupled_streams), (4, 2));
        assert_eq!(cfg.mapping, vec![0, 1, 2, 3, 4, 5]);
        let hq = moonlight_stream::rtsp::parse_opus_config(&sdp, 8, true).unwrap();
        assert_eq!((hq.streams, hq.coupled_streams), (8, 0));
    }
}
