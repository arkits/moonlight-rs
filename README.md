# moonlight-rs

A high-performance [Moonlight](https://moonlight-stream.org) game-streaming client in Rust, with a
[gpui](https://gpui.rs) + [gpuikit](https://github.com/iamnbutler/gpuikit) desktop UI. It talks to
[Sunshine](https://github.com/LizardByte/Sunshine) (and legacy GeForce Experience) hosts.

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

A `moonlight-host` crate (a Sunshine-compatible server) is planned. It will reuse
`moonlight-common`, which already contains the server half of pairing.

## Platforms

| | Video decode | Render | Input |
|---|---|---|---|
| macOS | VideoToolbox (H.264/HEVC/AV1), zero-copy | gpui `surface()` | keyboard, absolute + captured mouse, SDL3 gamepads + rumble |
| Linux | FFmpeg: VAAPI → software fallback (libdav1d for AV1) | BGRA texture | keyboard, absolute mouse, SDL3 gamepads + rumble |
| Windows | FFmpeg: D3D11VA → software fallback | BGRA texture | keyboard, absolute mouse, SDL3 gamepads + rumble |

Linux is type-checked and unit-tested in Docker (`scripts/linux-check.sh [test]`); it needs
FFmpeg dev packages (`libavcodec-dev libswscale-dev`), ALSA and libudev. Windows is not yet
built in CI. On macOS, `--features ffmpeg` plus `MOONLIGHT_DECODER=ffmpeg` exercises the
FFmpeg path. Relative (captured) mouse is macOS-only for now.

`cargo run -p moonlight-app --example gamepads` lists controllers and test-rumbles them.

## While streaming

| Shortcut | Action |
|---|---|
| Ctrl+Alt+Shift+Q | Disconnect (app keeps running on the host) |
| Ctrl+Alt+Shift+S | Statistics overlay |
| Ctrl+Alt+Shift+Z | Toggle mouse capture (relative mode) |
| Ctrl+Alt+Shift+X | Toggle fullscreen |
