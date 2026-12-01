# moonlight-rs

A high-performance [Moonlight](https://moonlight-stream.org) game-streaming client in Rust, with a
[gpui](https://gpui.rs) + [gpuikit](https://github.com/iamnbutler/gpuikit) desktop UI. It talks to
[Sunshine](https://github.com/LizardByte/Sunshine) (and legacy GeForce Experience) hosts — and
`moonlight-host` is a Sunshine-compatible host that any Moonlight client can stream from.

> **Status:** end-to-end streaming works on macOS against Sunshine: discovery, pairing, app list +
> box art, launch/resume/quit, encrypted RTSP + ENet control, H.264/HEVC/AV1 video with FEC recovery
> decoded by VideoToolbox and rendered zero-copy, Opus audio with FEC, keyboard/mouse (absolute and
> captured-relative)/gamepad input. See [ARCHITECTURE.md](ARCHITECTURE.md) for what's next.

## Build & run

```sh
cargo run -p moonlight-app                          # binary: target/debug/moonlight
cargo run -p moonlight-app -- stream Tanduv Desktop # stream straight away (host name/IP, app title)
cargo test --workspace

# Headless end-to-end check against your paired host (launches, streams N s, quits):
cargo run -p moonlight-stream --example stream_probe -- 8 Desktop
cargo run -p moonlight-client --example probe        # HTTP API / box art check
```

- The Rust toolchain is pinned in `rust-toolchain.toml`; rustup installs it automatically.
- macOS: shaders compile at runtime by default (`runtime_shaders` feature), so you don't need
  Xcode's Metal toolchain. To precompile them, run `xcodebuild -downloadComponent MetalToolchain`
  and build with `--no-default-features`.
- Set `RUST_LOG=moonlight_client=debug` to trace the HTTP API.

State (client identity, paired hosts, settings) is stored in
`~/Library/Application Support/com.moonlight-rs.Moonlight/state.json` (mode 0600).

## Workspace

| crate | role |
|---|---|
| `moonlight-common` | Sans-IO protocol pieces shared by client and future host: identity/certs, pairing state machines (**both** sides), XML models, stream config |
| `moonlight-client` | Async (tokio) NvHTTP client over pinned mutual TLS, pairing driver, mDNS discovery, persistence |
| `moonlight-stream` | Pure-Rust streaming engine (replaces moonlight-common-c): RTSP, ENet control, video FEC/depacketizer, Opus audio, input, VideoToolbox decoder |
| `moonlight-app` | gpui/gpuikit desktop app |
| `moonlight-host-app` | gpui desktop app for the host (pairing, clients, apps, live stats, start at login) |
| `moonlight-host` | Sunshine-compatible host (library + CLI): NvHTTP + pairing, RTSP, ENet control, capture → FFmpeg encode → FEC packetizer, Opus audio, input injection |

## Platforms

| | Video decode | Render | Input |
|---|---|---|---|
| macOS | VideoToolbox (H.264/HEVC/AV1), zero-copy | gpui `surface()` | keyboard, absolute + captured mouse, SDL3 gamepads + rumble |
| Linux | FFmpeg: VAAPI → software fallback (libdav1d for AV1) | NV12 planes, GPU colour conversion | keyboard, absolute + captured mouse (X11), SDL3 gamepads + rumble |
| Windows | FFmpeg: D3D11VA → software fallback | zero-copy D3D11 textures | keyboard, absolute + captured mouse, SDL3 gamepads + rumble |

Linux is type-checked and unit-tested in Docker (`scripts/linux-check.sh [test]`); it needs
FFmpeg dev packages (`libavcodec-dev libavformat-dev libavdevice-dev libswscale-dev`), ALSA,
libudev and libXtst. Windows is cross type-checked in Docker (`scripts/windows-check.sh`). On
macOS, `--features ffmpeg` plus `MOONLIGHT_DECODER=ffmpeg` exercises the FFmpeg path.

`cargo run -p moonlight-app --example gamepads` lists controllers and test-rumbles them.

## Host (`moonlight-host`)

**Desktop app:** `cargo run -p moonlight-host-app --release` — status, pairing (a PIN prompt
appears when a device asks to pair), paired devices, apps, live session stats (resolution, fps,
bitrate, encode time, recoveries) and *Start at login* (LaunchAgent / `Run` key / XDG autostart;
starts hidden with `--hidden`). The CLI below runs the same host headless.

```sh
cargo run -p moonlight-host --release                 # stream this machine's screen
cargo run -p moonlight-host -- --capture test --audio tone   # synthetic video + 440 Hz tone
```

Pair from any Moonlight client (it finds the host over mDNS, or add it by IP), then type the PIN
the client shows into the host's terminal — or run `moonlight-host pin 1234` from another shell.
`--pin NNNN` fixes the PIN for unattended pairing. `moonlight-host unpair-all` forgets clients.

| option | |
|---|---|
| `--capture screen\|test` | Screen capture or a test pattern sized to the client |
| `--display DEV` | Capture device override, e.g. `"Capture screen 1"` (macOS, AVFoundation) or `:1` (X11) |
| `--audio default\|silence\|tone\|NAME` | `default` = system mix on Windows (WASAPI loopback), silence elsewhere; or any input device whose name contains NAME (BlackHole, a PulseAudio monitor…) |
| `--name NAME` | Name shown in clients (defaults to the hostname) |

Use `--release` (or at least the default dev profile, which optimises the streaming crates) —
an unoptimised build can't keep up with 60 fps.

### Video pipeline per platform

| | capture | encode | GPU → encoder |
|---|---|---|---|
| macOS | ScreenCaptureKit: WindowServer scales and converts to NV12 IOSurfaces (AVFoundation fallback) | VideoToolbox, driven directly | zero-copy |
| Windows | DXGI desktop duplication (`ddagrab`) + `scale_d3d11` to NV12 on the GPU (`gdigrab` fallback) | NVENC / AMF take D3D11 textures; QSV and software download | zero-copy with NVENC/AMF |
| Linux | `x11grab` | NVENC, AMF, QSV, then x264 / x265 / SVT-AV1 (no VAAPI yet) | CPU colour conversion |

Capture runs on its own thread and only the newest frame is encoded; a static screen is re-sent
at 4 fps so clients never see a dead stream. Encoders are probed at startup and each codec found
is advertised (H.264, HEVC, AV1). Streams use Sunshine's wire format: 20 % Reed-Solomon FEC in up
to four blocks per frame, paced blocking UDP sends, Opus CBR with 4+2 audio FEC on a steady 5 ms
clock (high-priority thread, 1 ms timers on Windows), AES-GCM control and encrypted RTSP, AES-CBC
audio when the client asks for it.

**Loss recovery.** On macOS the host advertises reference-frame invalidation: VideoToolbox runs in
low-latency mode with long-term references, and when the client reports lost frames the next frame
predicts from a reference the client is known to have — a small P-frame instead of a keyframe.
(moonlight-qt and this client use it for HEVC/AV1 on VideoToolbox decoders.) Other encoders answer
invalidation requests with a keyframe.

The host logs a line every 5 s while streaming — `video fps=… encode_ms=… send_ms=… mbps=…
keyframes=… recoveries=…` — which is the first thing to check when a stream stutters.

### Input

CoreGraphics on macOS (grant Accessibility), `SendInput` on Windows, XTest on X11 (text input
included: characters missing from the layout are typed through temporarily remapped keycodes).

Gamepads:
- **Linux:** virtual Xbox 360 pads through uinput (needs `/dev/uinput` access).
- **Windows:** virtual Xbox 360 pads through [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases)
  (install the driver); game rumble is sent back to the client.
- **macOS:** a virtual HID gamepad through `IOHIDUserDevice`, which macOS only permits for binaries
  signed with Apple's `com.apple.developer.hid.virtual.device` entitlement. Unsigned builds log a
  warning and ignore gamepads.

Each extra display shows up as its own app ("Desktop 2 (2560×1440)"), so clients pick a
monitor by launching it. Apps live in the host state file (`host.json` in the platform config dir, or
`$MOONLIGHT_HOST_STATE`). The default is `Desktop`; add entries like
`{"id": 1001, "title": "Steam", "command": "steam -bigpicture"}`. The command starts on
launch and is killed on quit.

Testing: `cargo run -p moonlight-host --example e2e` pairs a throwaway client with a running host
(`--pin 1234`), streams and decodes for a few seconds, and quits. `scripts/linux-host-e2e.sh
[h264|hevc|av1]` runs the full screen-capture + input path on a virtual X display in Docker.
moonlight-qt also pairs and streams from it.

## While streaming

Move the pointer to the top edge for a toolbar (Disconnect, Quit app, Stats, Log, Capture
mouse, Full screen). Every command is also in the **Stream** menu, with its shortcut:

| Shortcut | Action |
|---|---|
| Ctrl+Alt+Shift+Q | Disconnect (app keeps running on the host) |
| Ctrl+Alt+Shift+E | Disconnect and quit the app on the host |
| Ctrl+Alt+Shift+S | Statistics overlay (top right, with frame-time / bitrate / RTT / fps graphs) |
| Ctrl+Alt+Shift+L | Start/stop logging statistics to `stats/stream-<time>.csv` in the app data dir |
| Ctrl+Alt+Shift+Z | Toggle mouse capture (relative mode) |
| Ctrl+Alt+Shift+X | Toggle fullscreen |

Settings → **Frame pacing** (on by default) queues one extra decoded frame so frames that arrive
in a jittery pair are shown on consecutive refreshes instead of one being dropped; it costs at most
one refresh of latency, only while frames arrive in bursts. **Log statistics to file** (or
`MOONLIGHT_STATS_LOG=1`) writes one CSV row per second: fps in/decoded/shown, frames not shown,
paints, Mbps, host encode and network+decode latency, RTT, frame-time p50/p99/max, loss and FEC
counters.

