//! RTSP handshake (Sunshine / GFE 7.1.431+ dialect, TCP, optionally encrypted).
//!
//! Each request uses a fresh TCP connection; the host closes it after the
//! response. With `rtspenc://` session URLs every message is framed as
//! `BE32(0x80000000 | len) ‖ BE32(seq) ‖ tag[16] ‖ AES-GCM(ciphertext)`.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

use moonlight_common::stream_config::VideoFormats;

use crate::crypto::{StreamCipher, TAG_LEN, tagged_iv};
use crate::{Error, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(15);
const ENCRYPTED_BIT: u32 = 0x8000_0000;
const MAX_RESPONSE: usize = 1024 * 1024;
pub const RTSP_CLIENT_VERSION: u32 = 14;

#[derive(Debug, Clone)]
pub struct RtspResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub payload: String,
}

impl RtspResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn parse(raw: &[u8]) -> Result<Self> {
        let text = String::from_utf8_lossy(raw);
        let (head, payload) = match text.find("\r\n\r\n") {
            Some(i) => (&text[..i], text[i + 4..].to_string()),
            None => (&text[..], String::new()),
        };
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| Error::Protocol(format!("bad RTSP status line: {status_line:?}")))?;
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        Ok(Self {
            status,
            headers,
            payload,
        })
    }
}

pub struct RtspClient {
    addr: SocketAddr,
    /// e.g. `rtspenc://10.0.0.2:48010` — used as the request target for OPTIONS/DESCRIBE.
    pub target_url: String,
    host_header: String,
    cseq: u32,
    cipher: Option<StreamCipher>,
    enc_seq: u32,
    session: Option<String>,
}

impl RtspClient {
    /// `session_url` is `sessionUrl0` from `/launch` (may be empty).
    pub fn new(host: IpAddr, session_url: &str, key: [u8; 16]) -> Self {
        let (port, url_host) = parse_session_url(session_url).unwrap_or((48010, None));
        let addr = SocketAddr::new(host, port);
        let url_host = url_host.unwrap_or_else(|| match host {
            IpAddr::V6(v6) => format!("[{v6}]"),
            IpAddr::V4(v4) => v4.to_string(),
        });
        let target_url = if session_url.is_empty() {
            format!("rtsp://{url_host}:{port}")
        } else {
            session_url.to_string()
        };
        Self {
            addr,
            target_url,
            host_header: url_host,
            cseq: 1,
            cipher: session_url
                .starts_with("rtspenc://")
                .then(|| StreamCipher::new(key)),
            enc_seq: 0,
            session: None,
        }
    }

    pub fn set_session(&mut self, session: String) {
        self.session = Some(session);
    }

    pub fn request(
        &mut self,
        method: &str,
        target: &str,
        extra: &[(&str, &str)],
        payload: Option<&str>,
    ) -> Result<RtspResponse> {
        let mut msg = format!("{method} {target} RTSP/1.0\r\n");
        msg.push_str(&format!("CSeq: {}\r\n", self.cseq));
        self.cseq += 1;
        msg.push_str(&format!("X-GS-ClientVersion: {RTSP_CLIENT_VERSION}\r\n"));
        msg.push_str(&format!("Host: {}\r\n", self.host_header));
        if let Some(s) = &self.session {
            msg.push_str(&format!("Session: {s}\r\n"));
        }
        for (k, v) in extra {
            msg.push_str(&format!("{k}: {v}\r\n"));
        }
        msg.push_str("\r\n");
        if let Some(p) = payload {
            msg.push_str(p);
        }
        tracing::debug!(method, target, "RTSP request");
        let raw = self.transact(msg.as_bytes())?;
        let resp = RtspResponse::parse(&raw)?;
        tracing::debug!(method, status = resp.status, "RTSP response");
        if resp.status != 200 {
            return Err(Error::Protocol(format!(
                "RTSP {method} {target} failed with status {}",
                resp.status
            )));
        }
        Ok(resp)
    }

    fn transact(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        // The host may not be listening yet right after /launch; retry ECONNREFUSED.
        let deadline = std::time::Instant::now() + CONNECT_TIMEOUT;
        let mut sock = loop {
            match TcpStream::connect_timeout(&self.addr, CONNECT_TIMEOUT) {
                Ok(s) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::ConnectionRefused
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => return Err(Error::Io(e)),
            }
        };
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(RECEIVE_TIMEOUT))?;

        let wire = match &self.cipher {
            None => plaintext.to_vec(),
            Some(cipher) => {
                self.enc_seq += 1;
                let iv = tagged_iv(self.enc_seq, b'C', b'R');
                let mut body = plaintext.to_vec();
                let tag = cipher.seal(&iv, &mut body);
                let mut out = Vec::with_capacity(24 + body.len());
                out.extend_from_slice(&(ENCRYPTED_BIT | plaintext.len() as u32).to_be_bytes());
                out.extend_from_slice(&self.enc_seq.to_be_bytes());
                out.extend_from_slice(&tag);
                out.extend_from_slice(&body);
                out
            }
        };
        // Small writes avoid MTU issues on some VPNs (mirrors sendMtuSafe).
        for chunk in wire.chunks(1024) {
            sock.write_all(chunk)?;
        }

        let mut raw = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            let n = sock.read(&mut buf)?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.len() > MAX_RESPONSE {
                return Err(Error::Protocol("RTSP response too large".into()));
            }
            // Encrypted responses are length-prefixed; stop once complete instead of waiting for close.
            if self.cipher.is_some() && raw.len() >= 4 {
                let len =
                    (u32::from_be_bytes(raw[..4].try_into().unwrap()) & !ENCRYPTED_BIT) as usize;
                if raw.len() >= 8 + TAG_LEN + len {
                    break;
                }
            }
        }
        match &self.cipher {
            None => Ok(raw),
            Some(cipher) => {
                if raw.len() < 8 + TAG_LEN {
                    return Err(Error::Protocol("RTSP encrypted response too short".into()));
                }
                let type_len = u32::from_be_bytes(raw[..4].try_into().unwrap());
                if type_len & ENCRYPTED_BIT == 0 {
                    return Err(Error::Protocol(
                        "host sent unencrypted RTSP response".into(),
                    ));
                }
                let len = (type_len & !ENCRYPTED_BIT) as usize;
                let seq = u32::from_be_bytes(raw[4..8].try_into().unwrap());
                let tag = raw[8..8 + TAG_LEN].to_vec();
                let mut body = raw[8 + TAG_LEN..].to_vec();
                body.truncate(len);
                let iv = tagged_iv(seq, b'H', b'R');
                if !cipher.open(&iv, &tag, &mut body) {
                    return Err(Error::Protocol("RTSP response failed to decrypt".into()));
                }
                Ok(body)
            }
        }
    }
}

/// `rtspenc://10.0.0.1:48010` → (48010, Some("10.0.0.1")).
fn parse_session_url(url: &str) -> Option<(u16, Option<String>)> {
    let rest = url.split_once("://")?.1;
    let hostport = rest.split('/').next()?;
    if let Some(v6) = hostport.strip_prefix('[') {
        let (h, tail) = v6.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(48010);
        return Some((port, Some(format!("[{h}]"))));
    }
    match hostport.rsplit_once(':') {
        Some((h, p)) => Some((p.parse().ok()?, Some(h.to_string()))),
        None => Some((48010, Some(hostport.to_string()))),
    }
}

/// `Transport: unicast;server_port=48000-48001;...` → 48000
pub fn server_port(resp: &RtspResponse) -> Option<u16> {
    let t = resp.header("Transport")?;
    let start = t.find("server_port=")? + "server_port=".len();
    t[start..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// `a=x-ss-general.featureFlags:123` style attributes.
pub fn sdp_attr_u32(sdp: &str, name: &str) -> Option<u32> {
    let at = sdp.find(name)?;
    let rest = &sdp[at..];
    let v = rest[rest.find(':')? + 1..]
        .split(['\r', '\n', ' '])
        .next()?
        .trim();
    if let Some(h) = v.strip_prefix("0x") {
        u32::from_str_radix(h, 16).ok()
    } else {
        v.parse().ok()
    }
}

/// Pick the codec: host offers (DESCRIBE SDP + codec mode bits) ∩ what we decode.
pub fn choose_video_format(
    supported: VideoFormats,
    server_scm: u32,
    sdp: &str,
) -> Option<VideoFormats> {
    use moonlight_common::stream_config::ServerCodecModeSupport as S;
    let scm = S::from_bits_retain(server_scm);
    let has = |f: VideoFormats, s: S| supported.contains(f) && (scm.is_empty() || scm.contains(s));
    if sdp.contains("AV1/90000") {
        if has(VideoFormats::AV1_MAIN10, S::AV1_MAIN10)
            && supported.intersects(VideoFormats::MASK_10BIT)
        {
            return Some(VideoFormats::AV1_MAIN10);
        }
        if has(VideoFormats::AV1_MAIN8, S::AV1_MAIN8) {
            return Some(VideoFormats::AV1_MAIN8);
        }
    }
    if sdp.contains("sprop-parameter-sets=AAAAAU") {
        if has(VideoFormats::H265_MAIN10, S::HEVC_MAIN10) {
            return Some(VideoFormats::H265_MAIN10);
        }
        if has(VideoFormats::H265, S::HEVC) {
            return Some(VideoFormats::H265);
        }
    }
    has(VideoFormats::H264, S::H264).then_some(VideoFormats::H264)
}

/// Opus layout for a channel count, parsed from `a=fmtp:97 surround-params=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub streams: u8,
    pub coupled_streams: u8,
    pub mapping: Vec<u8>,
    pub samples_per_frame: u32,
}

pub fn parse_opus_config(sdp: &str, channels: u8, high_quality: bool) -> Result<OpusConfig> {
    let mut cfg = OpusConfig {
        sample_rate: 48000,
        channels,
        streams: 1,
        coupled_streams: 1,
        mapping: vec![0, 1],
        samples_per_frame: 240,
    };
    if channels == 2 {
        return Ok(cfg);
    }
    let prefix = format!("a=fmtp:97 surround-params={channels}");
    let mut found: Vec<&str> = sdp
        .match_indices(&prefix)
        .map(|(i, _)| &sdp[i + prefix.len()..])
        .collect();
    if found.is_empty() {
        if channels == 6 {
            cfg.streams = 4;
            cfg.coupled_streams = 2;
            cfg.mapping = vec![0, 4, 1, 5, 2, 3];
            return Ok(cfg);
        }
        return Err(Error::Protocol(format!(
            "host has no Opus config for {channels} channels"
        )));
    }
    let hq = high_quality && found.len() > 1;
    let params = if hq {
        found.swap_remove(1)
    } else {
        found.swap_remove(0)
    };
    let digits: Vec<u8> = params
        .bytes()
        .take_while(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect();
    if digits.len() < 2 + channels as usize {
        return Err(Error::Protocol("malformed surround-params".into()));
    }
    cfg.streams = digits[0];
    cfg.coupled_streams = digits[1];
    cfg.mapping = digits[2..2 + channels as usize].to_vec();
    if !hq && (channels == 6 || channels == 8) {
        // GFE orders FL FR C RL RR SL SR LFE; clients expect FL FR C LFE RL RR SL SR.
        let orig = cfg.mapping.clone();
        cfg.mapping[3] = orig[channels as usize - 1];
        cfg.mapping[4..channels as usize].copy_from_slice(&orig[3..channels as usize - 1]);
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_session_urls() {
        assert_eq!(
            parse_session_url("rtspenc://10.0.0.175:48010"),
            Some((48010, Some("10.0.0.175".into())))
        );
        assert_eq!(
            parse_session_url("rtsp://[fe80::1]:5000"),
            Some((5000, Some("[fe80::1]".into())))
        );
    }

    #[test]
    fn parses_response() {
        let r = RtspResponse::parse(b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nTransport: server_port=48000;source=x\r\nSession: DEADBEEF;timeout = 90\r\n\r\nv=0\r\n").unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(server_port(&r), Some(48000));
        assert_eq!(r.payload, "v=0\r\n");
        assert_eq!(
            sdp_attr_u32(
                "a=x-ss-general.featureFlags:7\r\na=b:1",
                "x-ss-general.featureFlags"
            ),
            Some(7)
        );
    }

    #[test]
    fn opus_surround_mapping() {
        let sdp = "a=fmtp:97 surround-params=642014235\r\n";
        let cfg = parse_opus_config(sdp, 6, false).unwrap();
        assert_eq!((cfg.streams, cfg.coupled_streams), (4, 2));
        assert_eq!(cfg.mapping, vec![0, 1, 4, 5, 2, 3]);
    }
}
