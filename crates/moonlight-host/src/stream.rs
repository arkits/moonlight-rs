//! A running stream: the video, audio, control and input threads started by
//! RTSP PLAY, and the parameters the client announced.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::host::{Host, LaunchSession};
use crate::rtsp::{AUDIO_PORT, CONTROL_PORT, VIDEO_PORT};
use crate::video::encoder::{Codec, Colorimetry};

/// What the client asked for in ANNOUNCE.
#[derive(Debug, Clone)]
pub struct StreamParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub packet_size: usize,
    pub min_fec_packets: usize,
    pub codec: Codec,
    pub color: Colorimetry,
    /// `x-nv-video[0].maxNumReferenceFrames` (0 = any; clients without RFI ask for 1).
    pub max_ref_frames: u32,
    pub audio_channels: u8,
    pub audio_high_quality: bool,
    pub audio_packet_ms: u32,
    /// `SS_ENC_*` flags in force.
    pub encryption: u32,
}

impl StreamParams {
    /// Parse the client's ANNOUNCE SDP (`a=name:value` lines), with Sunshine's defaults.
    pub fn from_sdp(sdp: &str, launch: &LaunchSession) -> Self {
        let attr = |name: &str| -> Option<u32> {
            sdp.lines().find_map(|l| {
                let rest = l.trim().strip_prefix("a=")?;
                let (k, v) = rest.split_once(':')?;
                (k == name).then(|| v.trim().parse().ok()).flatten()
            })
        };
        let width = attr("x-nv-video[0].clientViewportWd").unwrap_or(launch.width);
        let height = attr("x-nv-video[0].clientViewportHt").unwrap_or(launch.height);
        let fps = attr("x-nv-video[0].maxFPS").unwrap_or(launch.fps).clamp(1, 480);
        let bitrate = attr("x-ml-video.configuredBitrateKbps")
            .filter(|&b| b > 0)
            .or_else(|| attr("x-nv-vqos[0].bw.maximumBitrateKbps"))
            .unwrap_or(20_000)
            .clamp(500, 500_000);
        let mut encryption = attr("x-ss-general.encryptionEnabled").unwrap_or(0);
        if attr("x-nv-general.featureFlags").unwrap_or(0) & 0x20 != 0 {
            encryption |= crate::rtsp::SS_ENC_AUDIO;
        }
        let channels = attr("x-nv-audio.surround.numChannels").unwrap_or(2) as u8;
        let mut color = Colorimetry::from_csc_mode(attr("x-nv-video[0].encoderCscMode").unwrap_or(0));
        if attr("x-nv-video[0].dynamicRangeMode").unwrap_or(0) == 1 {
            // HDR10 is always BT.2020 + PQ, limited range.
            color = Colorimetry { full_range: false, space: 2, hdr: true };
        }
        Self {
            width: width & !1,
            height: height & !1,
            fps,
            bitrate_kbps: bitrate,
            // Clients take the 32-byte encryption prefix off the packet size they announce;
            // raising that back up would make our FEC shards bigger than theirs.
            packet_size: attr("x-nv-video[0].packetSize").unwrap_or(1024).clamp(if encryption & crate::rtsp::SS_ENC_VIDEO != 0 { 224 } else { 256 }, 9000) as usize,
            min_fec_packets: attr("x-nv-vqos[0].fec.minRequiredFecPackets").unwrap_or(0) as usize,
            codec: Codec::from_bitstream_format(attr("x-nv-vqos[0].bitStreamFormat").unwrap_or(0)),
            color,
            max_ref_frames: attr("x-nv-video[0].maxNumReferenceFrames").unwrap_or(0),
            audio_channels: if matches!(channels, 2 | 6 | 8) { channels } else { 2 },
            audio_high_quality: attr("x-nv-audio.surround.AudioQuality").unwrap_or(0) != 0,
            audio_packet_ms: attr("x-nv-aqos.packetDuration").unwrap_or(5).clamp(5, 20),
            encryption,
        }
    }
}

/// State shared by a stream's threads.
pub struct Shared {
    pub stop: AtomicBool,
    /// The client wants a keyframe.
    pub idr: AtomicBool,
    /// The client lost frames `start..=end` and asks the encoder to stop referencing them.
    pub rfi: Mutex<Option<(u32, u32)>>,
    /// Set by a media thread that failed: the control thread reports it and ends the session.
    pub fatal: Mutex<Option<u32>>,
    /// Captured surface size, for absolute mouse positions.
    pub capture_size: Mutex<(u32, u32)>,
    pub started: Instant,
    /// Latest video statistics (refreshed every second) for UIs.
    pub live: Mutex<LiveStats>,
    /// Receives a copy of every input event as the input thread picks it up, so the
    /// benchmark can time client → host input delivery.
    pub input_tap: Mutex<Option<crossbeam_channel::Sender<crate::input::InputEvent>>>,
}

/// A snapshot of how the stream is doing.
#[derive(Debug, Clone, Default)]
pub struct LiveStats {
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Capture → packets ready, per frame (includes `packetize_ms`).
    pub encode_ms: f64,
    /// Packetizing + FEC, per frame.
    pub packetize_ms: f64,
    /// Paced UDP send, per frame.
    pub send_ms: f64,
    pub mbps: f64,
    pub keyframes: u32,
    pub recoveries: u32,
}

impl Shared {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            stop: AtomicBool::new(false),
            idr: AtomicBool::new(true),
            rfi: Mutex::new(None),
            fatal: Mutex::new(None),
            capture_size: Mutex::new((width, height)),
            started: Instant::now(),
            live: Mutex::new(LiveStats::default()),
            input_tap: Mutex::new(None),
        }
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    pub fn fail(&self, code: u32) {
        self.fatal.lock().unwrap().get_or_insert(code);
    }
}

pub struct StreamHandle {
    pub shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl StreamHandle {
    pub fn new(shared: Arc<Shared>, threads: Vec<JoinHandle<()>>) -> Self {
        Self { shared, threads }
    }

    /// Stop all threads and wait for them (frees the UDP ports).
    pub fn stop(mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Bind a dual-stack UDP socket on `port` (falls back to IPv4 only).
pub fn bind_udp(port: u16, send_buffer: usize) -> std::io::Result<UdpSocket> {
    let make = |v6: bool| -> std::io::Result<Socket> {
        let s = Socket::new(if v6 { Domain::IPV6 } else { Domain::IPV4 }, Type::DGRAM, Some(Protocol::UDP))?;
        if v6 {
            s.set_only_v6(false)?;
        }
        s.set_reuse_address(true)?;
        if send_buffer > 0 {
            let _ = s.set_send_buffer_size(send_buffer);
        }
        let addr: SocketAddr = if v6 { (Ipv6Addr::UNSPECIFIED, port).into() } else { (Ipv4Addr::UNSPECIFIED, port).into() };
        s.bind(&addr.into())?;
        Ok(s)
    };
    let s = make(true).or_else(|_| make(false))?;
    Ok(s.into())
}

/// Wait for the client's UDP ping (`payload ‖ BE32 seq`, or legacy `PING`) and
/// return its address. `None` if the stream stopped first or nobody pinged.
pub fn wait_for_ping(sock: &UdpSocket, payload: &[u8; 16], shared: &Shared, timeout: Duration) -> Option<SocketAddr> {
    sock.set_read_timeout(Some(Duration::from_millis(100))).ok()?;
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 64];
    while !shared.stopping() && Instant::now() < deadline {
        if let Ok((n, from)) = sock.recv_from(&mut buf)
            && is_ping(&buf[..n], payload)
        {
            return Some(from);
        }
    }
    None
}

pub fn is_ping(data: &[u8], payload: &[u8; 16]) -> bool {
    (data.len() >= 16 && &data[..16] == payload) || data == b"PING"
}

/// Start the stream threads for an announced session.
pub fn start(host: Arc<Host>, launch: LaunchSession, params: StreamParams) -> anyhow::Result<StreamHandle> {
    tracing::info!(client = %launch.client_unique_id, app = launch.app_id, surround = format!("0x{:x}", launch.surround_info), ?params.codec, "starting stream");
    let video_sock = bind_udp(VIDEO_PORT, 4 << 20)?;
    let audio_sock = bind_udp(AUDIO_PORT, 0)?;
    let control_sock = bind_udp(CONTROL_PORT, 0)?;
    let shared = Arc::new(Shared::new(params.width, params.height));
    let (input_tx, input_rx) = crossbeam_channel::unbounded();
    let (feedback_tx, feedback_rx) = crossbeam_channel::unbounded();
    let mut threads = Vec::new();
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name.into()).spawn(f);

    {
        let (shared, launch, params, mut opts) = (shared.clone(), launch.clone(), params.clone(), host.options.clone());
        // The app picks the display unless --display overrides it.
        if opts.display.is_none() {
            opts.display = host.apps().into_iter().find(|a| a.id == launch.app_id).and_then(|a| a.display);
        }
        threads.push(spawn("host-video", Box::new(move || crate::video::run(video_sock, launch, params, opts, shared)))?);
    }
    {
        let (shared, launch, params, opts) = (shared.clone(), launch.clone(), params.clone(), host.options.clone());
        threads.push(spawn("host-audio", Box::new(move || crate::audio::run(audio_sock, launch, params, opts, shared)))?);
    }
    {
        let (shared, launch, params) = (shared.clone(), launch.clone(), params.clone());
        threads.push(spawn("host-control", Box::new(move || crate::control::run(control_sock, launch, params, shared, input_tx, feedback_rx)))?);
    }
    {
        let shared = shared.clone();
        threads.push(spawn("host-input", Box::new(move || crate::input::run(input_rx, shared, feedback_tx)))?);
    }
    Ok(StreamHandle { shared, threads })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> LaunchSession {
        LaunchSession {
            app_id: 1,
            rikey: [0; 16],
            rikeyid: 0,
            width: 1280,
            height: 720,
            fps: 60,
            surround_info: 0,
            encrypted_rtsp: true,
            ping_payload: *b"0123456789ABCDEF",
            connect_data: 0,
            client_unique_id: "x".into(),
            video_nonce: Default::default(),
        }
    }

    #[test]
    fn encrypted_packet_size_is_not_raised() {
        // A client configured for 256-byte packets announces 224 with video encryption.
        let sdp = "a=x-ss-general.encryptionEnabled:3\r\na=x-nv-video[0].packetSize:224\r\n";
        assert_eq!(StreamParams::from_sdp(sdp, &launch()).packet_size, 224);
        let sdp = "a=x-ss-general.encryptionEnabled:1\r\na=x-nv-video[0].packetSize:224\r\n";
        assert_eq!(StreamParams::from_sdp(sdp, &launch()).packet_size, 256);
    }

    #[test]
    fn parses_client_announce() {
        let sdp = "v=0\r\na=x-ss-general.encryptionEnabled:1 \r\na=x-nv-video[0].clientViewportWd:1920 \r\na=x-nv-video[0].clientViewportHt:1080 \r\na=x-nv-video[0].maxFPS:120 \r\na=x-nv-video[0].packetSize:1392 \r\na=x-ml-video.configuredBitrateKbps:40000 \r\na=x-nv-vqos[0].bitStreamFormat:1 \r\na=x-nv-audio.surround.numChannels:6 \r\na=x-nv-video[0].encoderCscMode:1 \r\nt=0 0\r\n";
        let p = StreamParams::from_sdp(sdp, &launch());
        assert_eq!((p.width, p.height, p.fps, p.packet_size), (1920, 1080, 120, 1392));
        assert_eq!((p.bitrate_kbps, p.codec, p.audio_channels, p.encryption), (40000, Codec::Hevc, 6, 1));
        assert!(p.color.full_range);
    }
}
