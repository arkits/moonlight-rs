//! Transport stages on synthetic frames, with no sockets, encoder or decoder:
//! the host's packetizer (+ FEC parity) and the client's queue → FEC recovery →
//! depacketizer. Deterministic, so small changes show up. The `udp/` metrics are
//! the exception: loopback syscall cost, one per packet vs. batched.

use std::hint::black_box;
use std::time::{Duration, Instant};

use moonlight_host::video::packetizer::{FRAME_IDR, FRAME_P, Packetizer};
use moonlight_stream::VideoFormats;
use moonlight_stream::fec;
use moonlight_stream::handshake::AppVersion;
use moonlight_stream::video::depacketizer::{Depacketizer, nal_units};
use moonlight_stream::video::queue::{AddResult, VideoQueue};

use crate::Report;

/// Video payload bytes per packet on a LAN (what the client negotiates by default).
const PACKET_SIZE: usize = 1392;
const FEC_PERCENT: usize = 20;

struct Scenario {
    name: &'static str,
    /// Bytes per frame at this bitrate and frame rate.
    frame_bytes: usize,
    fps: f64,
}

const SCENARIOS: &[Scenario] = &[
    Scenario { name: "1080p60_20M", frame_bytes: 20_000_000 / 8 / 60, fps: 60.0 },
    Scenario { name: "4k60_80M", frame_bytes: 80_000_000 / 8 / 60, fps: 60.0 },
    Scenario { name: "4k120_150M", frame_bytes: 150_000_000 / 8 / 120, fps: 120.0 },
    // A keyframe: several FEC blocks.
    Scenario { name: "idr_1MB", frame_bytes: 1_000_000, fps: 0.0 },
];

/// An Annex-B-shaped frame: a start code, a slice NAL header, then bytes with no
/// zeros (so no accidental start codes and no trailing padding to strip).
fn frame(len: usize, seed: u64) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 1, 0x65];
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    v.extend((0..len.saturating_sub(5)).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 24) as u8 | 1
    }));
    v
}

fn median(samples: &mut [Duration]) -> f64 {
    samples.sort();
    samples[samples.len() / 2].as_secs_f64() * 1e6
}

/// Push one frame's packets through the client's receive path, as the socket
/// loop does. Returns the bytes handed to the decoder.
fn receive(queue: &mut VideoQueue, depack: &mut Depacketizer, packets: &[u8], packet_len: usize, lose: impl Fn(usize) -> bool) -> usize {
    let mut delivered = 0;
    for (n, packet) in packets.chunks_exact(packet_len).enumerate() {
        if lose(n) {
            continue;
        }
        // The copy stands in for the kernel filling the receive buffer.
        let mut buf = queue.take_buffer();
        buf.extend_from_slice(packet);
        if let AddResult::Frame(f) = queue.add_packet(buf) {
            let lost = std::mem::take(&mut queue.lost_frame_pending);
            let outcome = depack.process(&f, lost);
            for p in f.packets {
                queue.recycle(p);
            }
            if let Some((au, _)) = outcome.frame {
                delivered += au.data.len();
                black_box(&au);
            }
        }
    }
    delivered
}

/// One scenario: packetize every frame once, receive it twice (clean and lossy).
fn transport(s: &Scenario, budget: Duration, report: &mut Report) {
    let mut packetizer = Packetizer::new(PACKET_SIZE, FEC_PERCENT, 2);
    let version = AppVersion::parse("7.1.431.-1");
    let mut clean = (VideoQueue::new(PACKET_SIZE), Depacketizer::new(VideoFormats::H264, version, false));
    let mut lossy = (VideoQueue::new(PACKET_SIZE), Depacketizer::new(VideoFormats::H264, version, false));
    let frames: Vec<Vec<u8>> = (0..8).map(|i| frame(s.frame_bytes, i)).collect();
    let (mut t_pack, mut t_clean, mut t_lossy) = (Vec::new(), Vec::new(), Vec::new());
    let mut packets = Vec::new();
    let started = Instant::now();
    let mut n = 0usize;
    while started.elapsed() < budget || n < 20 {
        let au = &frames[n % frames.len()];
        packets.clear();
        let t = Instant::now();
        assert!(packetizer.packetize(au, if n == 0 { FRAME_IDR } else { FRAME_P }, 10, n as u32 * 1500, &mut packets));
        t_pack.push(t.elapsed());

        let t = Instant::now();
        let got = receive(&mut clean.0, &mut clean.1, &packets, packetizer.blocksize(), |_| false);
        t_clean.push(t.elapsed());
        assert_eq!(got, au.len(), "clean receive must deliver the frame");

        // 5 % loss, spread evenly: always within what 20 % parity recovers.
        let t = Instant::now();
        let got = receive(&mut lossy.0, &mut lossy.1, &packets, packetizer.blocksize(), |i| i % 20 == 7);
        t_lossy.push(t.elapsed());
        assert_eq!(got, au.len(), "lossy receive must recover the frame");
        n += 1;
    }
    let (pack, clean, lossy) = (median(&mut t_pack), median(&mut t_clean), median(&mut t_lossy));
    report.insert(format!("{}/host_packetize_us", s.name), pack);
    report.insert(format!("{}/client_receive_us", s.name), clean);
    report.insert(format!("{}/client_receive_loss5_us", s.name), lossy);
    if s.fps > 0.0 {
        // Share of one core the transport needs at this frame rate.
        let frame_us = 1e6 / s.fps;
        report.insert(format!("{}/host_cpu_pct", s.name), pack / frame_us * 100.0);
        report.insert(format!("{}/client_cpu_pct", s.name), clean / frame_us * 100.0);
        report.insert(format!("{}/client_loss5_cpu_pct", s.name), lossy / frame_us * 100.0);
    }
}

/// Raw Reed-Solomon throughput on one full-size block.
fn reed_solomon(budget: Duration, report: &mut Report) {
    const DS: usize = 200;
    const PS: usize = 40;
    let len = PACKET_SIZE + 16;
    let mut shards: Vec<Vec<u8>> = (0..DS + PS).map(|i| frame(len, i as u64)).collect();
    let megabytes = (DS * len) as f64 / 1e6;

    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < budget || times.len() < 10 {
        let t = Instant::now();
        fec::encode(black_box(&mut shards), DS, PS).unwrap();
        times.push(t.elapsed());
    }
    report.insert("fec/encode_200+40_mbps".into(), megabytes * 8.0 / (median(&mut times) / 1e6));

    // Worst case: as many data shards missing as there is parity.
    let mut present = vec![true; DS + PS];
    present.iter_mut().take(PS).for_each(|p| *p = false);
    let original = shards.clone();
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < budget || times.len() < 10 {
        // Decoding uses the parity shards as scratch space, so start from a fresh copy.
        shards.clone_from(&original);
        for s in shards.iter_mut().take(PS) {
            s.fill(0);
        }
        let t = Instant::now();
        fec::decode(black_box(&mut shards), &present, DS, PS).unwrap();
        times.push(t.elapsed());
    }
    assert!(shards[..DS] == original[..DS], "FEC decode must restore the data");
    report.insert("fec/decode_40_missing_mbps".into(), megabytes * 8.0 / (median(&mut times) / 1e6));
}

/// Start-code scanning, which the depacketizer and the decoder both do per frame.
fn nal_scan(budget: Duration, report: &mut Report) {
    let au = frame(1_000_000, 3);
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < budget || times.len() < 10 {
        let t = Instant::now();
        black_box(nal_units(black_box(&au)).map(<[u8]>::len).sum::<usize>());
        times.push(t.elapsed());
    }
    report.insert("nal/scan_gbps".into(), au.len() as f64 * 8.0 / 1e3 / median(&mut times));
}

/// Loopback UDP cost per packet: one syscall each vs. [`BatchSender`] /
/// [`BatchReceiver`] (UDP GSO + recvmmsg on Linux; the same per-packet calls elsewhere).
fn udp(budget: Duration, report: &mut Report) {
    use moonlight_stream::udp::{BatchReceiver, BatchSender};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

    // One burst fits a default receive buffer, so nothing is dropped.
    const N: usize = 64;
    let seg = PACKET_SIZE + 16;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let rx = moonlight_stream::udp::bind(lo, 4 << 20).unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let to = SocketAddr::new(lo, rx.local_addr().unwrap().port());
    let tx = UdpSocket::bind((lo, 0)).unwrap();
    let burst = frame(N * seg, 9);
    let mut buf = vec![0u8; seg + 64];
    let drain = |rx: &UdpSocket, buf: &mut Vec<u8>| {
        for _ in 0..N {
            rx.recv(buf).unwrap();
        }
    };
    let per_packet_us = |times: &mut Vec<Duration>| median(times) / N as f64;
    let mut sender = BatchSender::new();
    let mut receiver = BatchReceiver::new();

    for batched in [false, true] {
        let name = if batched { "batched" } else { "per_packet" };
        let mut times = Vec::new();
        let started = Instant::now();
        while started.elapsed() < budget || times.len() < 10 {
            let t = Instant::now();
            if batched {
                sender.send(&tx, to, &burst, seg).unwrap();
            } else {
                for p in burst.chunks_exact(seg) {
                    tx.send_to(p, to).unwrap();
                }
            }
            times.push(t.elapsed());
            drain(&rx, &mut buf);
        }
        report.insert(format!("udp/send_{name}_us"), per_packet_us(&mut times));

        let mut times = Vec::new();
        let started = Instant::now();
        while started.elapsed() < budget || times.len() < 10 {
            for p in burst.chunks_exact(seg) {
                tx.send_to(p, to).unwrap();
            }
            let t = Instant::now();
            if batched {
                for _ in 0..N {
                    receiver.recv(&rx, &mut buf).unwrap();
                }
            } else {
                drain(&rx, &mut buf);
            }
            times.push(t.elapsed());
        }
        report.insert(format!("udp/recv_{name}_us"), per_packet_us(&mut times));
    }
    report.insert("udp/gso".into(), if sender.uses_gso() { 1.0 } else { 0.0 });
}

pub fn run(quick: bool) -> Report {
    let budget = Duration::from_millis(if quick { 150 } else { 1000 });
    let mut report = Report::new();
    for s in SCENARIOS {
        eprintln!("micro: {}", s.name);
        transport(s, budget, &mut report);
    }
    eprintln!("micro: fec, nal scan");
    reed_solomon(budget, &mut report);
    nal_scan(budget, &mut report);
    eprintln!("micro: udp");
    udp(budget, &mut report);
    report
}
