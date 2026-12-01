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

## TODO

- HDR verification on real hardware: Windows HDR desktop → NVENC Main10 (untested), and HDR on
  Windows/Linux clients (the FFmpeg decode path is 8-bit).
- Reference frame invalidation for AMF / QSV / x264 (needs their native APIs).
- Linux zero-copy capture (KMS / PipeWire DMA-BUF) and VAAPI encoding.
- Rumble from uinput pads on Linux and from the macOS HID pad (which itself needs Apple's
  virtual-HID entitlement).
- X11 text input: the first off-layout Latin-1 character (e.g. é) is occasionally reported as
  NoSymbol by some clients right after the keycode remap.
