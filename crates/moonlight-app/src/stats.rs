//! Stream statistics: the overlay text, its graphs, and an optional CSV log.
//!
//! Per-second counters come from the session (`VideoStats`) and the frame sink;
//! per-frame present intervals are measured at paint time, which is what the
//! user actually sees (stutter shows up there even when "fps" looks fine).

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{Bounds, IntoElement, ParentElement, SharedString, Styled, canvas, div, point, px, rgb, rgba, size};
use moonlight_stream::Session;
use moonlight_stream::decoder::FrameSink;

/// Frames kept for the frame-time graph (~4 s at 60 fps).
const INTERVALS: usize = 240;
/// Seconds kept for the trend graphs.
const SECONDS: usize = 60;

#[derive(Clone, Copy, Default)]
struct Counters {
    received: u64,
    decoded: u64,
    presented: u64,
    replaced: u64,
    bytes: u64,
    decode_us: u64,
    host_latency: u64,
    dropped: u64,
    lost: u64,
    recovered: u64,
    idr: u64,
    rfi: u64,
    audio_recovered: u64,
    audio_concealed: u64,
}

impl Counters {
    fn read(session: &Session, sink: &FrameSink) -> Self {
        let s = &session.stats;
        Self {
            received: s.frames_received.load(Relaxed),
            decoded: s.frames_decoded.load(Relaxed),
            presented: sink.frames_presented.load(Relaxed),
            replaced: sink.frames_replaced.load(Relaxed),
            bytes: s.bytes_received.load(Relaxed),
            decode_us: s.decode_time_us_total.load(Relaxed),
            host_latency: s.host_latency_100us_total.load(Relaxed),
            dropped: s.frames_dropped.load(Relaxed),
            lost: s.frames_lost.load(Relaxed),
            recovered: s.packets_recovered.load(Relaxed),
            idr: s.idr_requests.load(Relaxed),
            rfi: s.rfi_requests.load(Relaxed),
            audio_recovered: s.audio_recovered.load(Relaxed),
            audio_concealed: s.audio_concealed.load(Relaxed),
        }
    }
}

/// One second of measurements.
#[derive(Clone, Copy, Default)]
struct Second {
    fps_in: f64,
    fps_decoded: f64,
    fps_shown: f64,
    not_shown: u64,
    paints: f64,
    mbps: f64,
    host_ms: f64,
    net_decode_ms: f64,
    rtt_ms: u32,
    rtt_var_ms: u32,
    frame_p50_ms: f32,
    frame_p99_ms: f32,
    frame_max_ms: f32,
    packet_gap_max_ms: f32,
    frame_gap_max_ms: f32,
    host_gap_max_ms: f32,
    decode_max_ms: f32,
}

struct CsvLog {
    path: PathBuf,
    file: std::io::BufWriter<std::fs::File>,
    started: Instant,
}

impl CsvLog {
    fn open() -> std::io::Result<Self> {
        let dir = moonlight_client::store::Store::stats_dir();
        std::fs::create_dir_all(&dir)?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let path = dir.join(format!("stream-{stamp}.csv"));
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
        writeln!(
            file,
            "t_s,width,height,codec,fps_in,fps_decoded,fps_shown,not_shown,paints,mbps,host_encode_ms,net_decode_ms,rtt_ms,rtt_var_ms,frame_p50_ms,frame_p99_ms,frame_max_ms,packet_gap_max_ms,frame_gap_max_ms,host_gap_max_ms,decode_max_ms,dropped_total,lost_total,fec_recovered_pkts_total,idr_requests_total,rfi_requests_total,audio_recovered_total,audio_concealed_total"
        )?;
        tracing::info!(path = %path.display(), "logging stream statistics");
        Ok(Self { path, file, started: Instant::now() })
    }
}

pub struct Stats {
    prev: Option<(Instant, Counters)>,
    pub text: SharedString,
    intervals: VecDeque<f32>,
    /// Intervals of the current second (for percentiles).
    second_intervals: Vec<f32>,
    last_present: Option<Instant>,
    paints: u64,
    history: VecDeque<Second>,
    log: Option<CsvLog>,
    target_ms: f32,
}

impl Stats {
    pub fn new(log: bool, fps: u32) -> Self {
        let mut s = Self {
            prev: None,
            text: SharedString::default(),
            intervals: VecDeque::with_capacity(INTERVALS),
            second_intervals: Vec::new(),
            last_present: None,
            paints: 0,
            history: VecDeque::with_capacity(SECONDS),
            log: None,
            target_ms: 1000.0 / fps.max(1) as f32,
        };
        if log {
            s.set_logging(true);
        }
        s
    }

    pub fn logging(&self) -> bool {
        self.log.is_some()
    }

    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_ref().map(|l| l.path.as_path())
    }

    pub fn set_logging(&mut self, on: bool) {
        if on && self.log.is_none() {
            match CsvLog::open() {
                Ok(l) => self.log = Some(l),
                Err(e) => tracing::warn!("cannot write statistics log: {e}"),
            }
        } else if !on && let Some(mut l) = self.log.take() {
            let _ = l.file.flush();
        }
    }

    /// Call on every paint; `new_frame` = a new video frame went on screen.
    pub fn on_paint(&mut self, new_frame: bool) {
        self.paints += 1;
        if !new_frame {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_present.replace(now) {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            if self.intervals.len() == INTERVALS {
                self.intervals.pop_front();
            }
            self.intervals.push_back(ms);
            self.second_intervals.push(ms);
        }
    }

    /// Sample counters; does real work once per second.
    pub fn tick(&mut self, session: &Session, sink: &FrameSink, size: (u32, u32), codec: &str) {
        let now = Instant::now();
        let c = Counters::read(session, sink);
        let Some((at, p)) = self.prev else {
            self.prev = Some((now, c));
            return;
        };
        let dt = now.duration_since(at).as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let per = |v: u64, n: u64| if n == 0 { 0.0 } else { v as f64 / n as f64 };
        // The frame-time reference follows the stream's actual rate.
        let rate = (c.received - p.received) as f64 / dt;
        if rate > 5.0 {
            self.target_ms = (1000.0 / rate.round()) as f32;
        }
        let d_recv = c.received - p.received;
        let d_dec = c.decoded - p.decoded;
        let mut iv = std::mem::take(&mut self.second_intervals);
        iv.sort_by(f32::total_cmp);
        let pct = |q: f32| iv.get(((iv.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
        let sec = Second {
            fps_in: d_recv as f64 / dt,
            fps_decoded: d_dec as f64 / dt,
            fps_shown: (c.presented - p.presented) as f64 / dt,
            not_shown: c.replaced - p.replaced,
            paints: self.paints as f64 / dt,
            mbps: (c.bytes - p.bytes) as f64 * 8.0 / dt / 1e6,
            host_ms: per(c.host_latency - p.host_latency, d_recv) / 10.0,
            net_decode_ms: per(c.decode_us - p.decode_us, d_dec) / 1000.0,
            rtt_ms: session.stats.rtt_ms.load(Relaxed),
            rtt_var_ms: session.stats.rtt_var_ms.load(Relaxed),
            frame_p50_ms: pct(0.5),
            frame_p99_ms: pct(0.99),
            frame_max_ms: iv.last().copied().unwrap_or(0.0),
            packet_gap_max_ms: session.stats.packet_gap_max_us.swap(0, Relaxed) as f32 / 1000.0,
            frame_gap_max_ms: session.stats.frame_gap_max_us.swap(0, Relaxed) as f32 / 1000.0,
            host_gap_max_ms: session.stats.host_gap_max_us.swap(0, Relaxed) as f32 / 1000.0,
            decode_max_ms: session.stats.decode_max_us.swap(0, Relaxed) as f32 / 1000.0,
        };
        self.paints = 0;
        if self.history.len() == SECONDS {
            self.history.pop_front();
        }
        self.history.push_back(sec);
        self.text = format!(
            "{}x{} {codec} · {:.0} fps in / {:.0} decoded / {:.0} shown{}\n\
             {:.1} Mbps · dropped {} · lost {} · host encode {:.1} ms · net+decode {:.1} ms\n\
             frame time p50 {:.1} / p99 {:.1} / max {:.1} ms · {:.0} paints/s\n\
             worst gap: host {:.0} ms · network {:.0} ms · frames {:.0} ms · decode {:.1} ms\n\
             RTT {} ms (±{} ms) · audio FEC-recovered {} / concealed {}{}",
            size.0,
            size.1,
            sec.fps_in,
            sec.fps_decoded,
            sec.fps_shown,
            if sec.not_shown > 0 { format!(" ({} not shown)", sec.not_shown) } else { String::new() },
            sec.mbps,
            c.dropped,
            c.lost,
            sec.host_ms,
            sec.net_decode_ms,
            sec.frame_p50_ms,
            sec.frame_p99_ms,
            sec.frame_max_ms,
            sec.paints,
            sec.host_gap_max_ms,
            sec.packet_gap_max_ms,
            sec.frame_gap_max_ms,
            sec.decode_max_ms,
            sec.rtt_ms,
            sec.rtt_var_ms,
            c.audio_recovered,
            c.audio_concealed,
            match self.log_path() {
                Some(p) => format!("\nlogging → {}", p.display()),
                None => String::new(),
            },
        )
        .into();
        if let Some(log) = &mut self.log {
            let _ = writeln!(
                log.file,
                "{:.1},{},{},{codec},{:.1},{:.1},{:.1},{},{:.0},{:.2},{:.2},{:.2},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},{},{},{},{},{},{}",
                log.started.elapsed().as_secs_f64(),
                size.0,
                size.1,
                sec.fps_in,
                sec.fps_decoded,
                sec.fps_shown,
                sec.not_shown,
                sec.paints,
                sec.mbps,
                sec.host_ms,
                sec.net_decode_ms,
                sec.rtt_ms,
                sec.rtt_var_ms,
                sec.frame_p50_ms,
                sec.frame_p99_ms,
                sec.frame_max_ms,
                sec.packet_gap_max_ms,
                sec.frame_gap_max_ms,
                sec.host_gap_max_ms,
                sec.decode_max_ms,
                c.dropped,
                c.lost,
                c.recovered,
                c.idr,
                c.rfi,
                c.audio_recovered,
                c.audio_concealed,
            );
            let _ = log.file.flush();
        }
        self.prev = Some((now, c));
    }

    /// Frame-time bars plus 60-second trends for bitrate, RTT and shown fps.
    pub fn graphs(&self) -> impl IntoElement {
        let target = self.target_ms;
        let frames: Vec<f32> = self.intervals.iter().copied().collect();
        let col = |f: fn(&Second) -> f32| -> Vec<f32> { self.history.iter().map(f).collect() };
        let mbps = col(|s| s.mbps as f32);
        let rtt = col(|s| s.rtt_ms as f32);
        let fps = col(|s| s.fps_shown as f32);
        let fps_max = self.history.iter().map(|s| s.fps_in as f32).fold(1.0, f32::max);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .mt_2()
            .child(label(format!("frame time (ms, line = {target:.1})")))
            .child(bars(frames, target * 3.0, Some(target), move |v| {
                if v <= target * 1.5 {
                    0x4ade80
                } else if v <= target * 2.5 {
                    0xfacc15
                } else {
                    0xf87171
                }
            }))
            .child(label("Mbps (60 s)".into()))
            .child(bars(mbps.clone(), mbps.iter().copied().fold(1.0, f32::max) * 1.1, None, |_| 0x60a5fa))
            .child(label("RTT ms (60 s)".into()))
            .child(bars(rtt.clone(), rtt.iter().copied().fold(10.0, f32::max) * 1.1, None, |v| if v > 40.0 { 0xf87171 } else { 0xc084fc }))
            .child(label("fps shown (60 s)".into()))
            .child(bars(fps, fps_max * 1.1, Some(fps_max), |_| 0x4ade80))
    }
}

impl Drop for Stats {
    fn drop(&mut self) {
        self.set_logging(false);
    }
}

fn label(text: String) -> impl IntoElement {
    div().text_color(rgb(0x9a9a9a)).text_xs().child(text)
}

/// A bar chart: one bar per value, newest on the right, scaled to `max`.
fn bars(values: Vec<f32>, max: f32, reference: Option<f32>, color: impl Fn(f32) -> u32 + 'static) -> impl IntoElement {
    const W: f32 = 360.0;
    const H: f32 = 40.0;
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<gpui::Pixels>, _, window, _| {
            window.paint_quad(gpui::fill(bounds, rgba(0xffffff10)));
            let n = values.len().max(1);
            let slot = W / n.max(60) as f32;
            let bar = (slot - 0.5).max(1.0);
            let x0 = bounds.origin.x + px(W - slot * n as f32);
            for (i, &v) in values.iter().enumerate() {
                let h = (v / max).clamp(0.0, 1.0) * H;
                if h <= 0.0 {
                    continue;
                }
                let origin = point(x0 + px(i as f32 * slot), bounds.origin.y + px(H - h));
                window.paint_quad(gpui::fill(Bounds::new(origin, size(px(bar), px(h))), rgb(color(v))));
            }
            if let Some(r) = reference {
                let y = H - (r / max).clamp(0.0, 1.0) * H;
                window.paint_quad(gpui::fill(Bounds::new(point(bounds.origin.x, bounds.origin.y + px(y)), size(px(W), px(1.0))), rgba(0xffffff60)));
            }
        },
    )
    .w(px(W))
    .h(px(H))
}
