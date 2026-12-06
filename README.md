<p align="center">
  <img src="crates/moonlight-app/assets/icons/tide.svg" alt="moonlight-rs icon" width="128" height="128">
</p>

# moonlight-rs

A [Moonlight](https://moonlight-stream.org) game-streaming client and a
[Sunshine](https://github.com/LizardByte/Sunshine)-compatible host, both written in Rust.

- **`moonlight` (client):** a [gpui](https://gpui.rs) desktop app. It streams from Sunshine,
  legacy GeForce Experience, or `moonlight-host`. Video is hardware-decoded and rendered
  zero-copy.
- **`moonlight-host` (host):** streams this machine's screen, audio and input to any Moonlight
  client, including moonlight-qt and the mobile apps, and to any web browser over WebRTC. It
  comes as a headless CLI and as a desktop app.

The whole GameStream protocol is reimplemented in Rust: pairing, encrypted RTSP, ENet control,
RTP video/audio with Reed-Solomon FEC, and input. There's no moonlight-common-c, so the client and
host share one implementation. Protocol notes and the roadmap are in
[ARCHITECTURE.md](ARCHITECTURE.md).

**Website and docs:** https://arkits.github.io/moonlight-rs/

## Screenshots

<p align="center">
  <img src="docs/screenshots/client-hosts.png" alt="The Moonlight client listing a host that's ready to pair and an offline one it can wake" width="800">
</p>
<p align="center"><em>Client: computers found on the network, with pairing and Wake-on-LAN</em></p>

<p align="center">
  <img src="docs/screenshots/client-settings.png" alt="Client settings for resolution, frame rate, bitrate, codecs, HDR and frame pacing" width="800">
</p>
<p align="center"><em>Client: stream settings</em></p>

<p align="center">
  <img src="docs/screenshots/host-app.png" alt="The host desktop app showing its address, encoders and the browser client's access code" width="800">
</p>
<p align="center"><em>Host: desktop app with detected encoders and the browser client's address and code</em></p>

## Status

| | macOS | Windows | Linux |
|---|---|---|---|
| Client | Streams end to end from Sunshine | Cross type-checked in CI; zero-copy D3D11 path | Type-checked and unit-tested in CI |
| Host | Streams end to end (ScreenCaptureKit + VideoToolbox) | Builds natively; NVENC tested on an RTX 4070 Ti | End-to-end tested on Xvfb in CI |

HDR10 works end to end on macOS (VideoToolbox Main10 in both directions, EDR rendering). HDR on
Windows/Linux clients and NVENC Main10 on a real HDR desktop haven't been verified yet.

## Install

Every green build of `main` is published as the
[nightly release](https://github.com/arkits/moonlight-rs/releases/tag/nightly), for macOS
(Apple silicon), Windows (x86_64) and Linux (x86_64). To install it, or update an existing install:

```sh
curl -fsSL https://arkits.github.io/moonlight-rs/install.sh | sh     # macOS, Linux
```

```powershell
irm https://arkits.github.io/moonlight-rs/install.ps1 | iex          # Windows (PowerShell)
```

This installs `moonlight` (client), `moonlight-host-app` (host desktop app) and `moonlight-host`
(headless host). Manual downloads, runtime requirements and uninstalling are covered in the
[installation docs](https://arkits.github.io/moonlight-rs/docs/installation/).

## Build from source

The Rust toolchain is pinned in `rust-toolchain.toml`; rustup installs it automatically.

```sh
# Client
cargo run -p moonlight-app --release                       # binary: target/release/moonlight
cargo run -p moonlight-app --release -- stream MyPC Desktop  # skip the UI: host name/IP, app title

# Host
cargo run -p moonlight-host-app --release                  # desktop app
cargo run -p moonlight-host --release                      # headless CLI

cargo test --workspace
```

Use `--release` for streaming. The dev profile optimises the streaming crates and all
dependencies, but a release build has more headroom at high frame rates.

### Platform requirements

- **macOS:** no extra dependencies. Metal shaders compile at runtime (the default
  `runtime_shaders` feature), so Xcode's Metal toolchain isn't needed. To precompile them, run
  `xcodebuild -downloadComponent MetalToolchain` and build with `--no-default-features`. The
  host needs Screen Recording and Accessibility permissions.
- **Windows:** FFmpeg 7.1 or newer (FFmpeg 9 supported) development libraries, found through
  `FFMPEG_DIR` or pkg-config. Virtual gamepads on the host need
  [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases).
- **Linux:** FFmpeg dev packages (`libavcodec-dev libavformat-dev libavdevice-dev
  libswscale-dev`), ALSA, libudev and libXtst. Host gamepads need write access to `/dev/uinput`.

## Workspace

| Crate | Role |
|---|---|
| `moonlight-common` | Sans-IO protocol pieces shared by client and host: identity and certificates, pairing state machines for **both** sides, XML models, stream config |
| `moonlight-client` | Async (tokio) NvHTTP client over pinned mutual TLS, pairing driver, mDNS discovery, Wake-on-LAN, box-art cache, persistence |
| `moonlight-stream` | Streaming engine: RTSP, ENet control, video FEC and depacketizer, Opus audio with FEC, input, VideoToolbox and FFmpeg decoders |
| `moonlight-app` | Client desktop app (gpui) |
| `moonlight-host` | Host library + CLI: NvHTTP and pairing, RTSP, control, capture → encode → FEC packetizer, audio, input injection, mDNS, and the WebRTC browser client |
| `moonlight-host-app` | Host desktop app (gpui + gpuikit) |
| `moonlight-bench` | Performance benchmarks: transport micro-benchmarks and an in-process host → client loopback stream |
| `third_party/` | Patched gpui crates for video surfaces and HDR, plus NVENC headers. See [third_party/README.md](third_party/README.md) |

## Client

### Features

- mDNS discovery, manual add by IP, Wake-on-LAN, pairing, app list with cached box art,
  launch/resume/quit
- H.264, HEVC and AV1 with FEC recovery and reference frame invalidation, so a lost packet
  costs a small P-frame instead of a keyframe
- HDR10 (HEVC/AV1 Main10) on macOS, rendered with extended dynamic range and tone-mapped to
  the display's headroom
- Opus stereo and surround with audio FEC
- Keyboard; absolute and captured (relative) mouse; SDL3 gamepads with rumble and trigger rumble,
  touchpads, motion sensors, battery state, LED colour and DualSense adaptive triggers (with hosts
  that support them, such as Sunshine)
- Auto-reconnect, and an auto bitrate that learns from previous sessions
- Frame pacing, V-Sync, a stats overlay with graphs, and per-second CSV stats logs
- Couch mode: arrow keys, D-pad or left stick move focus; A/Enter opens, B/Esc goes back,
  Start opens settings. Hold Start + Back + LB + RB to end a stream.
- macOS: optionally pauses AWDL (AirDrop/Continuity) while streaming to avoid periodic Wi-Fi
  stalls. Asks for admin rights once per stream.

| | Video decode | Render | Input |
|---|---|---|---|
| macOS | VideoToolbox (H.264/HEVC/AV1, 8- and 10-bit) | zero-copy `CVPixelBuffer` surface, EDR for HDR | keyboard, absolute + captured mouse, SDL3 gamepads |
| Windows | FFmpeg: D3D11VA, software fallback | zero-copy D3D11 textures | keyboard, absolute + captured mouse, SDL3 gamepads |
| Linux | FFmpeg: VAAPI, software fallback (libdav1d for AV1) | NV12 planes, GPU colour conversion | keyboard, absolute + captured mouse (X11), SDL3 gamepads |

### While streaming

Move the pointer to the top edge to show a toolbar (Disconnect, Quit app, Stats, Log, Capture
mouse, Full screen). Every command is also in the **Stream** menu:

| Shortcut | Action |
|---|---|
| Ctrl+Alt+Shift+Q | Disconnect (the app keeps running on the host) |
| Ctrl+Alt+Shift+E | Disconnect and quit the app on the host |
| Ctrl+Alt+Shift+S | Statistics overlay (frame time, bitrate, RTT and fps graphs) |
| Ctrl+Alt+Shift+L | Start/stop logging stats to `stats/stream-<time>.csv` in the app data dir |
| Ctrl+Alt+Shift+Z | Toggle mouse capture (relative mode) |
| Ctrl+Alt+Shift+X | Toggle full screen |

**Frame pacing** (on by default) holds one extra decoded frame, so two frames that arrive
together are shown on consecutive refreshes instead of one being dropped. It adds at most one
refresh of latency, and only while frames are arriving in bursts.

The **stats log** (Settings, or `MOONLIGHT_STATS_LOG=1`) writes one CSV row per second with
received/decoded/shown fps, Mbps, host encode time, network + decode latency, RTT, frame-time
p50/p99/max, and loss/FEC counters. It also records host-side frame gaps, which tell an idle
host apart from a network stall.

Client state (identity, paired hosts, settings) is in `state.json` in the platform data dir,
e.g. `~/Library/Application Support/com.moonlight-rs.Moonlight/` (mode 0600).

## Host

### Desktop app

`cargo run -p moonlight-host-app --release` shows host status, a pairing PIN prompt when a device
asks to pair, paired devices, apps, and live session stats (resolution, fps, bitrate, encode
time, recoveries). **Start at login** installs a LaunchAgent, a `Run` key, or an XDG autostart
entry, and starts the app hidden.

### CLI

```sh
moonlight-host                                   # stream this machine's screen
moonlight-host --capture test --audio tone       # test pattern + 440 Hz tone
moonlight-host --pin 1234                        # fixed PIN for unattended pairing
moonlight-host --encrypt-video always            # encrypt video on the LAN too (default: remote clients only)
moonlight-host pin 1234                          # enter a PIN into a running host
moonlight-host unpair-all                        # forget every client
```

| Option | |
|---|---|
| `--capture screen\|test\|noise` | Screen capture, a test pattern sized to the client, or the pattern with a strip of noise (incompressible, so the encoder uses its whole bitrate; for benchmarks) |
| `--display DEV` | Capture device override, e.g. `"Capture screen 1"` (macOS AVFoundation) or `:1` (X11) |
| `--audio default\|silence\|tone\|NAME` | `default` is the system mix on Windows (WASAPI loopback) and silence elsewhere; `NAME` picks any input device whose name contains it (BlackHole, a PulseAudio monitor, …) |
| `--name NAME` | Name shown to clients (defaults to the hostname) |

Clients find the host over mDNS, or you can add it by IP. When a client asks to pair, type the
PIN it shows into the host terminal or the desktop app.

### Browser client

Any device with a browser can stream without installing Moonlight. Open
`https://<host-ip>:47990`, accept the certificate warning (the page uses the host's
self-signed GameStream certificate; HTTPS is needed for gamepad access), and enter the access
code. The desktop app shows the address and code under **Play in a browser**, and the CLI logs
the code at startup. The code is generated once and kept in `host.json` (`web_code`); delete
the field to get a new one.

- **Transport:** WebRTC via [str0m](https://github.com/algesten/str0m) on UDP 47992; the page
  and signaling are on TCP 47990. Open both in the host firewall. LAN only for now: there's
  no STUN/TURN.
- **Video:** the same capture and encoders as GameStream, sent as H.264 (default), HEVC or AV1.
  The page offers the codecs that both the host can encode and the browser can decode. AV1
  falls back to SVT-AV1 on the CPU where there's no hardware encoder. The page asks the
  browser to play frames as soon as they decode (`jitterBufferTarget = 0`).
- **Bitrate:** the bitrate you pick is a ceiling. The host estimates the bandwidth to the
  browser from its congestion feedback (Google congestion control over TWCC, in str0m) and
  gives the encoder 80 % of it, so a stream that slows down (busy Wi-Fi, a long hallway)
  drops quality instead of stalling. Cuts apply within about half a second; raises come in
  25 % steps every 2 s. VideoToolbox changes rate mid-stream; other encoders are reopened
  (one keyframe each), and raise at most every 10 s. To try it, set
  `MOONLIGHT_HOST_WEB_LINK` to send through an emulated link: `8000` caps it at 8 Mbps, and
  `0@0,12000@6,0@20` is unlimited, then 12 Mbps from 6 s, then unlimited from 20 s.
- **Audio:** stereo Opus, 10 ms packets.
- **Input:** keys, mouse buttons, scroll and text go over a reliable data channel; pointer
  motion and controller state over an unreliable one, so a lost packet never delays later
  input. The mouse is absolute over the picture until **Capture mouse** locks it for games.
  Fullscreen in Chromium also captures Esc, Alt+Tab and similar shortcuts (Keyboard Lock).
  Controllers use the Gamepad API's standard mapping, with rumble sent back to the browser.
  Touch taps and drags act as the left mouse button. **Paste text** types this device's
  clipboard on the host.
- **One stream at a time:** starting a browser session ends a Moonlight client's stream, and
  the reverse. Picking the app that's already running keeps it running.

### Video pipeline

| | Capture | Encode | Path to encoder |
|---|---|---|---|
| macOS | ScreenCaptureKit, scaled and converted to NV12/10-bit IOSurfaces by WindowServer (AVFoundation fallback) | VideoToolbox, driven directly | zero-copy |
| Windows | DXGI desktop duplication + `scale_d3d11` on the GPU (`gdigrab` fallback) | direct NVENC, AMF and Quick Sync; FFmpeg for the rest | zero-copy with NVENC and AMF |
| Linux | `x11grab`; KMS (`--capture kms`, or by default on Wayland) mapped into VAAPI | direct NVENC (CUDA) and Quick Sync; FFmpeg VAAPI / x264 / x265 / SVT-AV1 | zero-copy from KMS to VAAPI; otherwise CPU colour conversion |

- Capture runs on its own thread and only the newest frame is encoded. When the screen doesn't
  change, the last frame is re-sent at 4 fps so clients never see a dead stream.
- Encoders are probed at startup, and every codec found (H.264, HEVC, AV1, HEVC Main10) is
  advertised.
- Streams use Sunshine's wire format: 20 % Reed-Solomon FEC in up to four blocks per frame,
  paced UDP sends, Opus CBR with 4+2 audio FEC on a steady 5 ms clock, AES-GCM control,
  encrypted RTSP, AES-CBC audio when the client asks for it, and AES-GCM video for clients
  outside the local network (`--encrypt-video`).
- **Loss recovery:** VideoToolbox (long-term references), direct NVENC
  (`NvEncInvalidateRefFrames`), direct AMF and Quick Sync (long-term references, marked
  four times a second) and software H.264 through libx264 directly
  (`x264_encoder_invalidate_reference`) support reference frame invalidation. When a client
  reports lost frames, the next frame predicts from a reference the client is known to have. The
  other encoders (FFmpeg's, VAAPI) answer with a keyframe.
- **Linux capture:** `x11grab` by default on X11 (it draws the cursor). `--capture kms` reads
  the scan-out buffer with `kmsgrab` and maps it into VAAPI, where it is scaled and converted
  to NV12 for a VAAPI encoder without touching the CPU. KMS needs `CAP_SYS_ADMIN`
  (`sudo setcap cap_sys_admin+ep moonlight-host`) and doesn't capture the hardware cursor.
  On Wayland, `screen` tries PipeWire (only with an FFmpeg build that has `pipewiregrab`), then
  KMS, then `x11grab`. `MOONLIGHT_HOST_RENDER_NODE` and `MOONLIGHT_HOST_KMS_DEVICE` (or
  `--display /dev/dri/cardN`) pick the GPU.
- **HDR:** HEVC Main10 with BT.2020/PQ from VideoToolbox (ScreenCaptureKit HDR on macOS 15+)
  and NVENC (10-bit desktop duplication). The host sends the HDR mode and metadata to the
  client.

While streaming, the host logs `video fps=… encode_ms=… packetize_ms=… send_ms=… mbps=…
keyframes=… recoveries=…` every 5 s. Check that line first when a stream stutters.

VideoToolbox's low-latency mode (the one with long-term references) takes longer per frame
than its standard mode. If it can't keep up with the frame rate (4K60 or 1080p120 on an
M3 Pro), the host switches to standard mode mid-stream and logs a warning; loss is then
repaired with keyframes.

### Input

- **Keyboard and mouse:** CoreGraphics on macOS (grant Accessibility), `SendInput` on Windows,
  XTest on X11. On X11, characters missing from the keyboard layout are typed through
  temporarily remapped keycodes.
- **Gamepads:** virtual Xbox 360 pads through uinput on Linux and through ViGEmBus on Windows,
  both with rumble sent back to the client. On macOS each pad presents as an Xbox Wireless
  Controller over Bluetooth, in the report layout SDL and the GameController framework read,
  and its rumble goes back to the client (`MOONLIGHT_HOST_MAC_PAD=generic` makes a plain HID
  pad instead, without rumble). Virtual HID devices need Apple's
  `com.apple.developer.hid.virtual.device` entitlement; unsigned builds ignore gamepads and
  log a warning.

### Apps and displays

Every display shows up as its own app ("Desktop 2 (2560×1440)"), so clients pick a monitor by
launching it. Custom apps go in `host.json` in the platform config dir (or
`$MOONLIGHT_HOST_STATE`):

```json
{"id": 1001, "title": "Steam", "command": "steam -bigpicture"}
```

The command starts when the app is launched and is killed when it's quit.

## Testing

```sh
cargo test --workspace

scripts/linux-check.sh [check|test]          # Linux check/test in Docker
scripts/windows-check.sh                     # Windows cross type-check in Docker
scripts/linux-host-e2e.sh [h264|hevc|av1]    # host capture + input + streaming on Xvfb, in Docker

cargo run -p moonlight-host --example e2e              # pair with a running host (--pin 1234), stream, quit
cargo run -p moonlight-stream --example stream_probe -- 8 Desktop   # headless stream from a paired host
cargo run -p moonlight-client --example probe          # HTTP API and box-art check
cargo run -p moonlight-app --example gamepads          # list controllers and test rumble
cargo run -p moonlight-app --example video_surface     # colour bars through the patched gpui surface
```

### Benchmarks

```sh
scripts/bench.sh run base          # micro-benchmarks + five loopback streams, saved as "base"
# …change something…
scripts/bench.sh run try
scripts/bench.sh compare base try  # per-metric change, + better / - worse
```

`moonlight-bench micro` times the transport on synthetic frames: the host's packetizer and
Reed-Solomon parity, and the client's reassembly with and without loss. It is deterministic
enough to show small changes.

`moonlight-bench e2e` runs the real host and client in one process over loopback: the noise
test source → hardware encoder → FEC → UDP → reassembly → decoder (`--decoder null` for the
transport alone, `--decoder hw` for the platform decoder). Both ends share a clock, so it
reports capture → decoded latency per frame, frame pacing, and CPU time per thread. It needs
the GameStream ports free, so stop any running host first. Loopback numbers have run-to-run
noise of a few percent, and more in the p99s; interleave runs before trusting a small change.

Results are saved to `target/bench/`.

CI (`.github/workflows/ci.yml`) builds and tests on macOS, tests on Linux in Docker, runs the
Xvfb host end-to-end test, and cross-checks Windows.

### Environment variables

| Variable | Effect |
|---|---|
| `RUST_LOG` | Log filter, e.g. `moonlight_client=debug` to trace the HTTP API |
| `MOONLIGHT_STATS_LOG=1` | Client: log stats to CSV |
| `MOONLIGHT_DECODER=ffmpeg` | Client on macOS: use FFmpeg instead of VideoToolbox (build with `--features ffmpeg`) |
| `MOONLIGHT_SIM_VIDEO_LOSS=<percent>` | Client: drop that share of video packets |
| `MOONLIGHT_REDUCE_MOTION=1` | Client: turn off UI animations |
| `MOONLIGHT_STATE`, `MOONLIGHT_OPEN`, `MOONLIGHT_WINDOW_SIZE`, `MOONLIGHT_FLOATING`, `MOONLIGHT_NO_ACTIVATE` | Client: alternate state file, window and activation control for screenshots and automation |
| `MOONLIGHT_HOST_STATE` | Host: state file path |
| `MOONLIGHT_HOST_FFMPEG_ENCODER=1` | Host: skip the direct VideoToolbox/NVENC encoders and use FFmpeg |
| `MOONLIGHT_HOST_CPU_FRAMES=1` | Host on macOS: test pattern as CPU frames instead of IOSurfaces |
| `MOONLIGHT_HOST_NO_INPUT=1` | Host: don't inject input |

## License

GPL-3.0-or-later. The vendored gpui crates are Apache-2.0; the NVENC headers are MIT.
