//! A browser stream: one WebRTC peer connection (H.264 video, Opus audio and an
//! `input` data channel) over a single UDP socket, driven by str0m on its own thread.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::channel::ChannelId;
use str0m::format::Codec as RtcCodec;
use str0m::media::{MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use super::media::{self, AudioPacket, VideoFrame};
use super::rate::RateControl;
use crate::host::{Host, LaunchSession};
use crate::input::{Feedback, InputEvent};
use crate::stream::{Shared, StreamHandle, StreamParams};
use crate::video::encoder::{Codec, Colorimetry};

/// UDP port for browser media (ICE, DTLS, SRTP and SCTP all share it).
pub const WEB_UDP_PORT: u16 = 47992;
/// Give up if the browser never completes ICE + DTLS.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// ... or goes quiet after connecting (str0m reports Disconnected sooner on its own).
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// What the page asks for.
#[derive(Debug, serde::Deserialize)]
pub struct Request {
    pub offer: SdpOffer,
    pub app_id: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// `h264` (default), `h265` or `av1`.
    #[serde(default)]
    pub codec: Option<String>,
}

/// Video codecs this host can stream to a browser, as the page names them.
pub fn host_codecs(host: &Host) -> Vec<(&'static str, Codec)> {
    use moonlight_common::stream_config::ServerCodecModeSupport as Scm;
    let scm = Scm::from_bits_truncate(host.codec_support);
    let mut out = vec![("h264", Codec::H264)];
    if scm.contains(Scm::HEVC) {
        out.push(("h265", Codec::Hevc));
    }
    if scm.contains(Scm::AV1_MAIN8) {
        out.push(("av1", Codec::Av1));
    }
    out
}

/// Start (or take over) the session for this browser and return the SDP answer.
/// `local_ip` is the address the browser reached us on — the one it can route media to.
pub fn start(host: &Arc<Host>, req: Request, local_ip: IpAddr) -> anyhow::Result<SdpAnswer> {
    let app = host.apps().into_iter().find(|a| a.id == req.app_id).ok_or_else(|| anyhow::anyhow!("no such app"))?;
    let wanted = req.codec.as_deref().unwrap_or("h264");
    let codec = host_codecs(host).into_iter().find(|(name, _)| *name == wanted).map(|(_, c)| c).ok_or_else(|| anyhow::anyhow!("this host can't encode {wanted}"))?;
    let params = StreamParams {
        width: req.width.clamp(320, 7680) & !1,
        height: req.height.clamp(240, 4320) & !1,
        fps: req.fps.clamp(10, 240),
        bitrate_kbps: req.bitrate_kbps.clamp(1_000, 150_000),
        packet_size: 1024,
        min_fec_packets: 0,
        codec,
        // BT.709 limited range: what browsers assume for untagged video.
        color: Colorimetry::from_csc_mode(2),
        max_ref_frames: 0,
        audio_channels: 2,
        audio_high_quality: true,
        audio_packet_ms: media::AUDIO_PACKET_MS,
        encryption: 0,
    };

    // Two starts at once (a double click) must not both take over the stream.
    static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());

    // Browsers never use loopback for ICE: a page opened as https://localhost has to be
    // offered one of this computer's LAN addresses instead.
    let local_ip = match local_ip.to_canonical() {
        ip if ip.is_loopback() => super::lan_addresses().into_iter().next().ok_or_else(|| anyhow::anyhow!("no network address to stream on; open the page by this computer's LAN address"))?,
        ip => ip,
    };
    let local = SocketAddr::new(local_ip, WEB_UDP_PORT);
    let mut rtc = RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .set_ice_lite(true)
        // Offer only the chosen video codec, so the answer can't pick another.
        .clear_codecs()
        .enable_h264(codec == Codec::H264)
        .enable_h265(codec == Codec::Hevc)
        .enable_av1(codec == Codec::Av1)
        .enable_opus(true, false)
        // Estimate the send bandwidth from the browser's TWCC feedback, starting
        // optimistic (this is a LAN client) and probing well above the user's
        // bitrate: str0m paces at 1.1× the estimate, so headroom keeps frames from
        // queueing in the pacer. Unsmoothed, so cuts react at once; `RateControl`
        // adds the hysteresis.
        .enable_bwe(Some(Bitrate::kbps(params.bitrate_kbps as u64)))
        .set_bwe_smoothing(false)
        .build(Instant::now());
    rtc.bwe().set_bitrate(Bitrate::ZERO, Bitrate::kbps(params.bitrate_kbps as u64 * 3));
    rtc.add_local_candidate(Candidate::host(local, "udp")?);
    // Accept the offer before touching the current stream, so a bad request can't end it.
    let answer = rtc.sdp_api().accept_offer(req.offer)?;

    // One stream at a time: a browser session replaces whatever is streaming, and
    // keeps the app running if it's the same one.
    if host.current_app() == app.id {
        host.stop_stream();
    } else {
        host.end_session();
        host.start_app(app.id)?;
    }
    *host.launch.lock().unwrap() = Some(LaunchSession {
        app_id: app.id,
        rikey: [0; 16],
        rikeyid: 0,
        width: params.width,
        height: params.height,
        fps: params.fps,
        surround_info: 0x30002,
        encrypted_rtsp: false,
        ping_payload: [b'0'; 16],
        connect_data: 0,
        client_unique_id: "web".into(),
        video_nonce: Default::default(),
    });

    // The previous stream (stopped above) has released the port.
    let sock = crate::stream::bind_udp(WEB_UDP_PORT, 4 << 20)?;

    let shared = Arc::new(Shared::new(params.width, params.height));
    let (video_tx, video_rx) = crossbeam_channel::bounded::<VideoFrame>(8);
    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<AudioPacket>(32);
    let (input_tx, input_rx) = crossbeam_channel::unbounded();
    let (feedback_tx, feedback_rx) = crossbeam_channel::unbounded();
    // Encoder target, set by the WebRTC thread from the bandwidth estimate.
    let target_kbps = Arc::new(AtomicU32::new(params.bitrate_kbps));
    let mut opts = host.options.clone();
    if opts.display.is_none() {
        opts.display = app.display.clone();
    }
    let mut threads = Vec::new();
    let mut spawn = |name: &str, f: Box<dyn FnOnce() + Send>| -> anyhow::Result<()> {
        match std::thread::Builder::new().name(name.into()).spawn(f) {
            Ok(t) => {
                threads.push(t);
                Ok(())
            }
            Err(e) => {
                // Don't leave the threads already started running unowned.
                shared.stop.store(true, Ordering::Relaxed);
                for t in threads.drain(..) {
                    let _ = t.join();
                }
                Err(e.into())
            }
        }
    };
    {
        let shared = shared.clone();
        let io = RtcIo { sock, local, video: video_rx, audio: audio_rx, input: input_tx, feedback: feedback_rx, target_kbps: target_kbps.clone(), max_kbps: params.bitrate_kbps };
        spawn("web-rtc", Box::new(move || run(rtc, io, &shared)))?;
    }
    {
        let (shared, params, opts) = (shared.clone(), params.clone(), opts.clone());
        spawn("web-video", Box::new(move || media::video(params, opts, shared, target_kbps, video_tx)))?;
    }
    {
        let (shared, opts) = (shared.clone(), opts.clone());
        spawn("web-audio", Box::new(move || media::audio(opts, shared, audio_tx)))?;
    }
    {
        let shared = shared.clone();
        spawn("host-input", Box::new(move || crate::input::run(input_rx, shared, feedback_tx)))?;
    }
    // A GameStream client may have started meanwhile: replace (and stop) its stream.
    let previous = host.stream.lock().unwrap().replace(StreamHandle::new(shared, threads));
    if let Some(previous) = previous {
        previous.stop();
    }
    tracing::info!(app = %app.title, ?codec, width = params.width, height = params.height, fps = params.fps, kbps = params.bitrate_kbps, %local, "browser session starting");
    Ok(answer)
}

struct RtcIo {
    sock: UdpSocket,
    local: SocketAddr,
    video: Receiver<VideoFrame>,
    audio: Receiver<AudioPacket>,
    input: Sender<InputEvent>,
    feedback: Receiver<Feedback>,
    target_kbps: Arc<AtomicU32>,
    max_kbps: u32,
}

/// Negotiated outputs, known once the browser's media sections are added.
#[derive(Default)]
struct Tracks {
    video: Option<(Mid, Pt)>,
    audio: Option<(Mid, Pt)>,
    /// Reliable, ordered: keys, buttons, scroll, text. Feedback goes back on it.
    input: Option<ChannelId>,
    /// Unreliable, unordered: pointer motion and controller state, which the next
    /// message supersedes anyway, so a lost packet never delays the ones after it.
    motion: Option<ChannelId>,
    connected: bool,
    /// Follows the bandwidth estimate (set in `run`).
    rate: Option<RateControl>,
    /// Video starts at a keyframe; frames before the connection was up are skipped.
    video_started: bool,
}

fn run(mut rtc: Rtc, io: RtcIo, shared: &Shared) {
    crate::rt::set_thread_priority(crate::rt::Priority::High);
    // A blocking reader thread turns datagrams into channel messages, so this
    // thread can wait on the network, media and its own timer at once.
    let (net_tx, net_rx) = crossbeam_channel::bounded::<(Vec<u8>, SocketAddr, Instant)>(1024);
    let reader = io.sock.try_clone().ok().and_then(|sock| {
        let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let h = std::thread::Builder::new()
            .name("web-rtc-recv".into())
            .spawn(move || {
                let mut buf = vec![0u8; 2048];
                while !flag.load(Ordering::Relaxed) {
                    match sock.recv_from(&mut buf) {
                        Ok((n, from)) => {
                            if net_tx.send((buf[..n].to_vec(), canonical(from), Instant::now())).is_err() {
                                break;
                            }
                        }
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                        Err(e) => {
                            tracing::debug!("web recv: {e}");
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            })
            .ok()?;
        Some((h, done))
    });
    let v6 = io.sock.local_addr().is_ok_and(|a| a.is_ipv6());
    let started = Instant::now();
    let mut last_rx = Instant::now();
    // Testing aid: send through an emulated bottleneck link, to watch the bitrate adapt.
    let mut link = std::env::var("MOONLIGHT_HOST_WEB_LINK").ok().and_then(|v| Link::parse(&v));
    // Channels whose producer may finish early without ending the stream: the input
    // injector drops the feedback sender where it has no rumble to report, and video
    // carries on if audio fails.
    let mut audio_rx = io.audio.clone();
    let mut feedback_rx = io.feedback.clone();
    let mut t = Tracks { rate: Some(RateControl::new(io.max_kbps, Instant::now())), ..Default::default() };

    let result: anyhow::Result<()> = (|| {
        loop {
            // Drain everything str0m wants to do, up to its next timer.
            let deadline = loop {
                match rtc.poll_output()? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(tx) => {
                        let to = if v6 { mapped(tx.destination) } else { tx.destination };
                        if let Some(link) = &mut link {
                            link.push(Instant::now(), &tx.contents, to, started);
                            continue;
                        }
                        if let Err(e) = io.sock.send_to(&tx.contents, to) {
                            tracing::debug!("web send: {e}");
                        }
                    }
                    Output::Event(ev) => {
                        if !handle_event(&mut rtc, ev, &mut t, &io, shared) {
                            return Ok(());
                        }
                    }
                }
            };
            if shared.stopping() {
                // Ended on this side (another stream took over, or /api/end): tell the
                // page, which would otherwise sit on a frozen frame until ICE gives up.
                if let Some(id) = t.input
                    && let Some(mut ch) = rtc.channel(id)
                {
                    let _ = ch.write(true, &[0x82]);
                }
                for _ in 0..64 {
                    match rtc.poll_output() {
                        Ok(Output::Transmit(tx)) => {
                            let to = if v6 { mapped(tx.destination) } else { tx.destination };
                            let _ = io.sock.send_to(&tx.contents, to);
                        }
                        Ok(Output::Event(_)) => {}
                        _ => break,
                    }
                }
                return Ok(());
            }
            if !rtc.is_alive() {
                return Ok(());
            }
            if !t.connected && started.elapsed() > CONNECT_TIMEOUT {
                anyhow::bail!("the browser never connected");
            }
            if last_rx.elapsed() > IDLE_TIMEOUT {
                anyhow::bail!("the browser went quiet");
            }
            // Wake for the timer at the latest, and at least every 100 ms to notice `stop`.
            let mut wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(100));
            if let Some(link) = &mut link {
                link.flush(&io.sock);
                if let Some(due) = link.next_due() {
                    wait = wait.min(due.saturating_duration_since(Instant::now()));
                }
            }
            select! {
                recv(net_rx) -> m => {
                    let (data, source, at) = m?;
                    let Ok(contents) = data.as_slice().try_into() else { continue };
                    let input = Input::Receive(at, Receive { proto: Protocol::Udp, source, destination: io.local, contents });
                    // Anyone on the network can send to this port: drop what isn't from
                    // our peer, and don't let one bad packet end the session.
                    if !rtc.accepts(&input) {
                        continue;
                    }
                    last_rx = at;
                    if let Err(e) = rtc.handle_input(input) {
                        tracing::debug!("web packet from {source}: {e}");
                    }
                }
                recv(io.video) -> m => {
                    let frame = m?;
                    write_video(&mut rtc, &mut t, frame, shared)?;
                }
                recv(audio_rx) -> m => {
                    let Ok(pkt) = m else {
                        audio_rx = crossbeam_channel::never();
                        continue;
                    };
                    if let (true, Some((mid, pt))) = (t.connected, t.audio)
                        && let Some(w) = rtc.writer(mid)
                    {
                        w.write(pt, pkt.captured, MediaTime::new(pkt.samples, str0m::media::Frequency::FORTY_EIGHT_KHZ), pkt.data)?;
                    }
                }
                recv(feedback_rx) -> m => {
                    let Ok(f) = m else {
                        feedback_rx = crossbeam_channel::never();
                        continue;
                    };
                    if let Some(id) = t.input
                        && let Some(mut ch) = rtc.channel(id)
                    {
                        let _ = ch.write(true, &super::input::encode_feedback(&f));
                    }
                }
                default(wait) => {
                    rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
            }
            if let Some(next) = t.rate.as_mut().and_then(|r| r.poll(Instant::now())) {
                set_target(&io, next);
            }
        }
    })();
    match result {
        Ok(()) => tracing::info!("browser session ended"),
        Err(e) => tracing::warn!("browser session ended: {e:#}"),
    }
    shared.stop.store(true, Ordering::Relaxed);
    if let Some((h, flag)) = reader {
        flag.store(true, Ordering::Relaxed);
        let _ = h.join();
    }
}

fn write_video(rtc: &mut Rtc, t: &mut Tracks, frame: VideoFrame, shared: &Shared) -> anyhow::Result<()> {
    let Some((mid, pt)) = t.video else { return Ok(()) };
    if !t.connected {
        return Ok(());
    }
    if !t.video_started {
        if !frame.keyframe {
            shared.idr.store(true, Ordering::Relaxed);
            return Ok(());
        }
        t.video_started = true;
    }
    let Some(w) = rtc.writer(mid) else { return Ok(()) };
    let at = frame.captured.duration_since(shared.started);
    w.write(pt, frame.captured, MediaTime::from_micros(at.as_micros() as u64).rebase(str0m::media::Frequency::NINETY_KHZ), frame.data)?;
    Ok(())
}

fn set_target(io: &RtcIo, kbps: u32) {
    tracing::info!(kbps, "browser stream bitrate");
    io.target_kbps.store(kbps, Ordering::Relaxed);
}

/// Returns `false` when the session is over.
fn handle_event(rtc: &mut Rtc, ev: Event, t: &mut Tracks, io: &RtcIo, shared: &Shared) -> bool {
    match ev {
        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return false,
        Event::IceConnectionStateChange(s) => tracing::debug!(?s, "ICE"),
        Event::Connected => {
            tracing::info!("browser connected");
            t.connected = true;
            shared.idr.store(true, Ordering::Relaxed);
        }
        Event::MediaAdded(m) => {
            let Some(w) = rtc.writer(m.mid) else { return true };
            match m.kind {
                MediaKind::Video => {
                    // Only one video codec is enabled. For H.264 prefer packetization-mode 1
                    // (fragmented NALs), then High, then constrained baseline.
                    let pick = w
                        .payload_params()
                        .filter(|p| matches!(p.spec().codec, RtcCodec::H264 | RtcCodec::H265 | RtcCodec::Av1))
                        .max_by_key(|p| {
                            let f = p.spec().format;
                            (f.packetization_mode == Some(1), f.profile_level_id.map(|id| id >> 16 == 0x64).unwrap_or(false), f.profile_level_id.map(|id| id >> 8 == 0x42e0).unwrap_or(false))
                        })
                        .map(|p| p.pt());
                    match pick {
                        Some(pt) => t.video = Some((m.mid, pt)),
                        None => tracing::warn!("the browser can't decode the chosen codec"),
                    }
                }
                MediaKind::Audio => {
                    t.audio = w.payload_params().find(|p| p.spec().codec == RtcCodec::Opus).map(|p| (m.mid, p.pt()));
                }
            }
        }
        Event::KeyframeRequest(_) => shared.idr.store(true, Ordering::Relaxed),
        Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
            let kbps = estimate.as_u64() / 1000;
            tracing::debug!(kbps, "bandwidth estimate");
            if let Some(next) = t.rate.as_mut().and_then(|r| r.on_estimate(kbps, Instant::now())) {
                set_target(io, next);
            }
        }
        Event::ChannelOpen(id, label) => {
            match label.as_str() {
                "input" => t.input = Some(id),
                "motion" => t.motion = Some(id),
                _ => {}
            }
        }
        Event::ChannelData(d) => {
            if (Some(d.id) == t.input || Some(d.id) == t.motion)
                && let Some(ev) = super::input::parse(&d.data)
            {
                let _ = io.input.send(ev);
            }
        }
        Event::ChannelClose(id) if Some(id) == t.input => return false,
        _ => {}
    }
    true
}

/// A bottleneck link for testing: packets leave at the link's rate after those
/// queued ahead of them, and are dropped once the queue holds more than 100 ms,
/// like a router's buffer. `MOONLIGHT_HOST_WEB_LINK` is a schedule of
/// `kbps@seconds` steps from the start of the session (0 kbps: unlimited), e.g.
/// `0@0,6000@10,0@25`; a bare number is a fixed rate.
struct Link {
    schedule: Vec<(Duration, u64)>,
    free_at: Instant,
    queue: std::collections::VecDeque<(Instant, Vec<u8>, SocketAddr)>,
}

impl Link {
    const BUFFER: Duration = Duration::from_millis(100);

    fn parse(spec: &str) -> Option<Self> {
        let mut schedule = Vec::new();
        for step in spec.split(',') {
            let (kbps, at) = step.split_once('@').unwrap_or((step, "0"));
            schedule.push((Duration::from_secs_f64(at.trim().parse().ok()?), kbps.trim().parse().ok()?));
        }
        schedule.sort();
        tracing::warn!(?schedule, "browser stream through an emulated link");
        Some(Self { schedule, free_at: Instant::now(), queue: Default::default() })
    }

    fn push(&mut self, now: Instant, data: &[u8], to: SocketAddr, started: Instant) {
        let elapsed = now - started;
        let kbps = self.schedule.iter().rev().find(|(at, _)| *at <= elapsed).map_or(0, |s| s.1);
        let start = self.free_at.max(now);
        if kbps == 0 {
            // Unlimited, but behind whatever is still queued.
            self.free_at = start;
            self.queue.push_back((start, data.to_vec(), to));
            return;
        }
        if start - now > Self::BUFFER {
            return;
        }
        self.free_at = start + Duration::from_micros(data.len() as u64 * 8 * 1000 / kbps);
        self.queue.push_back((self.free_at, data.to_vec(), to));
    }

    fn flush(&mut self, sock: &UdpSocket) {
        let now = Instant::now();
        while self.queue.front().is_some_and(|(due, ..)| *due <= now) {
            let (_, data, to) = self.queue.pop_front().unwrap();
            let _ = sock.send_to(&data, to);
        }
    }

    fn next_due(&self) -> Option<Instant> {
        self.queue.front().map(|(due, ..)| *due)
    }
}

/// `::ffff:a.b.c.d` → `a.b.c.d`, so addresses match the browser's candidates.
fn canonical(a: SocketAddr) -> SocketAddr {
    SocketAddr::new(a.ip().to_canonical(), a.port())
}

/// A dual-stack socket sends to IPv4 peers by their mapped IPv6 address.
fn mapped(a: SocketAddr) -> SocketAddr {
    match a.ip() {
        IpAddr::V4(v4) => SocketAddr::new(IpAddr::V6(v4.to_ipv6_mapped()), a.port()),
        IpAddr::V6(_) => a,
    }
}
