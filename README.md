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
| `moonlight-host` | Sunshine-compatible host: NvHTTP + pairing, RTSP, ENet control, capture → FFmpeg encode → FEC packetizer, Opus audio, input injection |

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

```sh
cargo run -p moonlight-host --release                 # stream this machine's screen
cargo run -p moonlight-host -- --capture test --audio tone   # synthetic video + 440 Hz tone
```

Pair from any Moonlight client (it finds the host over mDNS, or add it by IP), then type the PIN
the client shows into the host's terminal — or run `moonlight-host pin 1234` from another shell.
`--pin NNNN` fixes the PIN for unattended pairing. `moonlight-host unpair-all` forgets clients.

| option | |
|---|---|
| `--capture screen\|test` | Screen capture (AVFoundation / x11grab / gdigrab) or a test pattern sized to the client |
| `--display DEV` | Capture device override, e.g. `"Capture screen 1"` (macOS) or `:1` (X11) |
| `--audio default\|silence\|tone\|NAME` | `default` = system mix on Windows (WASAPI loopback), silence elsewhere; or any input device whose name contains NAME (BlackHole, a PulseAudio monitor…) |
| `--name NAME` | Name shown in clients (defaults to the hostname) |

Encoders are probed at startup, hardware first: NVENC, AMF, Quick Sync, VideoToolbox, then
x264 / x265 / SVT-AV1. Each codec found is advertised (H.264, HEVC, AV1). Streams use Sunshine's
wire format: 20 % Reed-Solomon FEC in up to four blocks per frame, paced sending, Opus CBR with
4+2 audio FEC, AES-GCM control and encrypted RTSP, AES-CBC audio when the client asks for it.
Keyframes are produced on demand (the client's IDR and RFI requests).

Input: CoreGraphics on macOS (grant Accessibility), `SendInput` on Windows, XTest on X11.
Gamepads become virtual Xbox 360 pads through uinput on Linux (needs `/dev/uinput` access);
macOS and Windows hosts ignore gamepads for now (Windows needs ViGEmBus).

Apps live in the host state file (`host.json` in the platform config dir, or
`$MOONLIGHT_HOST_STATE`). The default is `Desktop`; add entries like
`{"id": 1001, "title": "Steam", "command": "steam -bigpicture"}`. The command starts on
launch and is killed on quit.

Testing: `cargo run -p moonlight-host --example e2e` pairs a throwaway client with a running host
(`--pin 1234`), streams and decodes for a few seconds, and quits. `scripts/linux-host-e2e.sh
[h264|hevc|av1]` runs the full screen-capture + input path on a virtual X display in Docker.
moonlight-qt also pairs and streams from it.

## While streaming

| Shortcut | Action |
|---|---|
| Ctrl+Alt+Shift+Q | Disconnect (app keeps running on the host) |
| Ctrl+Alt+Shift+S | Statistics overlay |
| Ctrl+Alt+Shift+Z | Toggle mouse capture (relative mode) |
| Ctrl+Alt+Shift+X | Toggle fullscreen |
