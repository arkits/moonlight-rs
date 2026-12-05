# Architecture & protocol notes

These notes come from reading [moonlight-qt](https://github.com/moonlight-stream/moonlight-qt)
(`app/backend/*`, `app/streaming/*`) and its core library `moonlight-common-c`.

## How moonlight-qt is structured

- **Qt/QML UI** (`app/gui`): PcView → AppView → StreamSegue, plus SettingsView.
- **Backend** (`app/backend`): `NvHTTP` (GameStream HTTP API), `NvPairingManager`,
  `IdentityManager` (client cert), `ComputerManager` (mDNS through qmdnsengine, polling every few
  seconds, persistence), `BoxArtManager`.
- **Streaming** (`app/streaming`): `Session` sets up SDL, then the decoders (FFmpeg with
  VideoToolbox, D3D11VA, VAAPI or VDPAU; Vulkan/Metal/EGL renderers), Opus audio, and SDL input.
  All wire protocol after `/launch` lives in **moonlight-common-c**, which is C.

moonlight-rs replaces both layers with Rust: `moonlight-client` takes over from the backend, and
`moonlight-stream` will take over from moonlight-common-c. We don't link moonlight-common-c
because the planned host server needs the same protocol in Rust anyway.

## GameStream HTTP API (implemented: `moonlight-client::http`)

- HTTP on 47989 (no auth) serves `serverinfo` and `pair`. HTTPS on `HttpsPort` (47984) uses
  **mutual TLS**: the client presents its self-signed cert, and the server cert is **pinned**
  (no CA, no hostname check).
- Every request carries `uniqueid=<client id>&uuid=<random>`. GFE gets the fixed id
  `0123456789ABCDEF`; Sunshine gets our real id.
- Every response is `<root status_code="200">…`. `serverinfo` is tried over HTTPS first and falls
  back to HTTP on 401, the same way moonlight-qt does it.
- Endpoints: `serverinfo`, `pair`, `unpair`, `applist`, `appasset?appid&AssetType=2&AssetIdx=0`
  (PNG), `launch`/`resume` (`mode=WxHxFPS`, `rikey`/`rikeyid`, `surroundAudioInfo`, `corever=1`
  …, which returns `sessionUrl0`), and `cancel`.

## Pairing (implemented: `moonlight-common::pairing`)

Five round-trips, keyed by AES-128-ECB(`H(salt‖PIN)[..16]`), where H is SHA-256 for Gen 7+ and
SHA-1 before that. The full table is in the module docs. Both the client and server state
machines are sans-IO and tested end-to-end against each other, including the wrong-PIN case.

## Streaming pipeline (next: `moonlight-stream`)

1. **RTSP** (TCP 48010, encrypted with `corever=1`): OPTIONS → DESCRIBE → SETUP
   audio/video/control → ANNOUNCE (client SDP: bitrate, packet size, codecs, FEC, …) → PLAY.
2. **Control** (ENet over UDP 47999, AES-GCM): IDR requests, loss stats, HDR metadata, rumble,
   termination. Input packets also travel here.
3. **Video** (RTP over UDP 47998): Reed-Solomon FEC (nanors) → frame reassembly → Annex-B AUs →
   hardware decoder.
4. **Audio** (RTP over UDP 48000): FEC → Opus (multistream for 5.1/7.1) → output.

### Performance plan
- One dedicated OS thread per receive socket, with lock-free SPSC hand-off; no async executor on
  the hot path.
- Hardware decode: VideoToolbox (macOS), D3D11VA (Windows), VAAPI (Linux).
- Zero-copy present: decoded `CVPixelBuffer`/`IOSurface` (or the D3D/DMA-BUF equivalent) goes
  straight to the GPU compositor without a CPU readback. In gpui this means a custom surface
  element (gpui already supports `CVPixelBuffer` surfaces on macOS).
- Raw input (keyboard, mouse, controllers through SDL3 or gilrs) is sent from its own thread, not
  routed through UI events.

## Roadmap
1. ✅ Identity, pairing, discovery, app list + box art, launch/quit, settings UI
2. ✅ RTSP (encrypted) + ENet control stream (AES-GCM v2), periodic ping, IDR requests, termination
3. ✅ Video: RTP → Reed-Solomon FEC (nanors-compatible) → depacketizer → VideoToolbox → gpui `surface()` (zero copy)
4. ✅ Audio (Opus multistream + cpal), input (keyboard, absolute/relative mouse, scroll, gamepads via gilrs)
5. ✅ AV1 (VideoToolbox, `av1C` built from the sequence header), audio FEC (RS 4+2), Wake-on-LAN,
   box-art disk cache, ENet RTT in the stats overlay
6. ✅ Reference frame invalidation (recover from loss without an IDR), SDL3 gamepads with
   rumble, FFmpeg decoder for Windows/Linux (D3D11VA/VAAPI with software fallback)
7. ✅ Zero-copy rendering on Windows (D3D11 textures) and GPU NV12 on Linux via patched gpui;
   captured (relative) mouse on Windows and X11; Windows cross-check in Docker
8. ✅ `moonlight-host`: Sunshine-compatible server — NvHTTP + server-side pairing, encrypted RTSP,
   ENet control, capture (AVFoundation / x11grab / gdigrab or a test pattern) → FFmpeg encode
   (NVENC/AMF/QSV/VideoToolbox → x264/x265/SVT-AV1) → Sunshine-layout packetizer with RS FEC,
   Opus CBR with 4+2 FEC and optional AES-CBC, input injection (CoreGraphics, SendInput, XTest,
   uinput gamepads), mDNS. Verified with this repo's client and moonlight-qt.
9. ✅ Host performance: capture thread + latest-frame handoff, GPU capture (ScreenCaptureKit
   IOSurfaces → VideoToolbox on macOS; DXGI duplication + `scale_d3d11` → NVENC/AMF on Windows),
   direct VideoToolbox encoder with LTR-based reference frame invalidation, clock-driven audio,
   blocking paced UDP sends, real-time thread priorities; X11 text input; virtual gamepads on
   Windows (ViGEmBus, with rumble) and macOS (IOHIDUserDevice, entitlement required)

10. ✅ Client redesign (Raycast-style design system shared with the host app, bundled fonts, controller navigation), menu bar + in-stream
    toolbar, auto-reconnect, learned auto bitrate, AWDL pause, CSV stats with network/decoder/
    host gap metrics; host desktop app; per-display Desktop apps; direct NVENC with RFI; HDR10
    end to end (gpui EDR surfaces, VideoToolbox / NVENC Main10, HDR mode message); CI

11. ✅ Benchmarks (`moonlight-bench`, `scripts/bench.sh`) and the transport work they drove:
    vectorised Reed-Solomon (NEON / AVX2 / SSSE3), a packetizer that builds packets and parity
    in one buffer, a lazy vectorised start-code scan, video sends on their own thread, and a
    VideoToolbox fallback from low-latency to standard mode when the frame rate needs it
12. ✅ Host video encryption (`SS_ENC_VIDEO`): every packet AES-GCM sealed behind a 32-byte
    prefix, requested from clients outside the local network by default (`--encrypt-video`)
13. ✅ Direct AMF (Windows, `amfrt64.dll`) and Quick Sync (oneVPL / Media SDK, loaded at run time)
    encoders with long-term-reference loss recovery (`video::ltr`: mark a frame four times a
    second, predict from the newest one older than the loss); FFmpeg VAAPI encoders, with
    KMS capture mapped and scaled in VAAPI (zero-copy) on Linux; the macOS virtual pad as an
    Xbox Wireless Controller (Bluetooth layout) with rumble back to the client. Built against
    vendored AMF and oneVPL headers (MIT), type-checked for Windows and Linux, and not yet run
    on AMD / Intel / KMS hardware or an entitled Mac

13. ✅ Browser client: the host serves an HTTPS page (47990) and streams to it over WebRTC
    (str0m, sans-IO, on its own thread; UDP 47992). Same capture, encoders and audio source as
    GameStream, sent as H.264 / HEVC / AV1 + stereo Opus. Input over two data channels
    (reliable for keys and buttons, unreliable for pointer motion and controller state) maps
    straight onto the host's `InputEvent`s. Access-code auth. The encoder follows str0m's
    send-side bandwidth estimate (`web::rate`). Next: STUN/TURN for use outside the LAN,
    surround audio.

### Where the time goes

Measured on an M3 Pro with `scripts/bench.sh` (loopback, HEVC, noise source). These runs use
the null decoder, so latency ends when the frame reaches the decoder; hardware decode adds
1.3 ms (1080p), 2.3 ms (1440p) or 3.1 ms (4K):

| | before | after |
|---|---|---|
| Packetize + FEC, 4K60 frame at 80 Mbps | 4.3 ms | 0.10 ms |
| Packetize + FEC, 1 MB keyframe | 49 ms | 0.84 ms |
| Client reassembly, same 4K60 frame (5 % loss) | 0.12 ms (0.87 ms) | 0.010 ms (0.038 ms) |
| 4K60 stream: frame rate, capture → decoder | 34 fps, 29.5 ms | 60 fps, 17.9 ms |
| 1080p120 stream: frame rate, capture → decoder | 104 fps, 9.0 ms | 119 fps, 7.5 ms |
| 1440p60 at 80 Mbps: capture → decoder | 16.3 ms | 15.1 ms |

What is left is almost all hardware: the encoder takes 9 ms (1080p), 14 ms (1440p) or 16 ms
(4K, standard mode) per frame, however it is configured, and the paced send spreads a large
frame over about 2 ms (80 % of 1 Gbps, as Sunshine does). Packetizing and reassembly now cost
about 1 % of a core on the host and 0.1 % on the client at 4K120 / 150 Mbps; the UDP syscalls
cost more than that. On Linux the host sends each run of 32 packets with one UDP GSO
`sendmsg` (falling back to `sendmmsg`) and the client reads with `recvmmsg`; on loopback that
takes sends from 0.48 to 0.11 µs a packet and receives from 0.17 to 0.11 µs
(`moonlight-bench micro`, `udp/`). macOS and Windows still make one syscall per packet.

Input takes a median 0.3 ms from the client's send call to the host's input thread (it was
1.2 ms while the host's control thread polled on a 1 ms sleep; it now blocks on the socket).

## TODO

- Browser bitrate: starting on a link slower than the chosen bitrate is rough (a few
  seconds of loss and keyframe requests before the estimate catches up), because the
  estimate starts at the user's bitrate. After a cut, the estimate recovers only as fast as
  str0m's probes find spare capacity (about 8 s on an emulated link), since the encoder is
  then application-limited. Only VideoToolbox retargets live; NVENC could too
  (`nvEncReconfigureEncoder`), as could x264 through FFmpeg.
- Extended controller input on the host: the client sends touchpad, motion and battery events
  and applies LED colours and DualSense adaptive triggers (all working with Sunshine), but
  `moonlight-host`'s virtual pads are Xbox 360 pads, so it advertises none of it. It needs a
  virtual DualShock 4 / DualSense (ViGEm DS4, uhid on Linux).
- Touchscreen and pen input: the protocol encoders are in `moonlight-stream`, but the client
  app doesn't capture touch or pen events yet.
- Reed-Solomon allows 255 packets per FEC block and the protocol four blocks per frame, so
  parity thins out above ~1.2 MB and stops above ~1.4 MB (1392-byte packets); frames over
  ~5.6 MB don't fit the header and are dropped. Only extreme keyframes get that large.
- VideoToolbox: the low-latency → standard fallback is one-way and gives up LTR recovery.
  Submitting frames without waiting for each one does not help; the encoder does not
  overlap them (`pipelined_throughput` in `vt.rs` measures this).
  Encode time does not depend on bitrate or content (1440p takes 14 ms at 80, 20 and under
  1 Mbps), and raising `ExpectedFrameRate` above the real rate does not shorten it. The same
  resolution encodes faster at a higher frame rate (1080p: 9 ms at 60 fps, 6 ms at 120).

- Thread priorities: only the host's capture, encode, send and audio threads are raised. On a
  saturated machine (load average 50+) every latency p99 quantises to the 10 ms scheduler
  quantum; raising the control, input and client receive threads too made no measurable
  difference there, so it was not kept. Worth re-testing against a single CPU-bound game.
- The client's control thread still wakes every 1 ms to service ENet (about 1 % of a core);
  the host's now blocks on its socket.
- The AVX2 Reed-Solomon kernel is compiled and has a test (`x86_kernels_match_scalar`) but has
  only run where CI runs it; Rosetta offers SSSE3 at most. Benchmark numbers exist for Apple
  silicon only.
- Benchmark caveats: loopback p99s and frame-interval error vary run to run, and `host-video`
  CPU is not comparable across the send-thread change (sends moved to `host-video-send`).
- HDR verification on real hardware: Windows HDR desktop → NVENC Main10 (untested), and HDR on
  Windows/Linux clients (the FFmpeg decode path is 8-bit).
- Hardware verification of the direct AMF and Quick Sync encoders (including whether each
  GPU generation honours the LTR controls; they fall back to keyframes when the encoder
  refuses them), KMS → VAAPI capture, and the macOS Xbox pad (needs the entitlement).
- PipeWire capture without a patched FFmpeg: a portal + libpipewire DMA-BUF source of our own.
  KMS capture doesn't include the hardware cursor.
- Quick Sync takes system-memory frames, so on Windows it doesn't share the D3D11 capture
  surfaces the way NVENC and AMF do; HDR (P010) and AV1 still go through FFmpeg's QSV.
- X11 text input: the first off-layout Latin-1 character (e.g. é) is occasionally reported as
  NoSymbol by some clients right after the keycode remap.
