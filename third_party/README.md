# Vendored, patched gpui crates

Copies of `gpui-unofficial`, `gpui-wgpu-gpui-unofficial` and
`gpui-windows-gpui-unofficial` 1.14.2 (Apache-2.0), wired in via
`[patch.crates-io]` in the workspace `Cargo.toml`. Changes (search for
"moonlight-rs patch"):

- **gpui-unofficial**: `VideoFrame` / `VideoFrameData` (NV12 CPU planes, or a
  D3D11 texture slice on Windows), `surface()` usable on every platform,
  `Window::paint_video_frame`, and `d3d11_device()` so decoders can create
  textures on the renderer's device.
- **gpui-wgpu** (Linux): implements the previously stubbed surface draw —
  uploads NV12 planes into R8/RG8 textures (only when the frame changes) and
  converts to RGB in the existing `fs_surface` shader.
- **gpui-windows**: publishes its `ID3D11Device` (multithread-protected), adds
  an NV12 surface pipeline (`surface_vertex` / `surface_fragment` in
  `shaders.hlsl`) that samples decoder textures in place (zero-copy) or
  uploads CPU planes.

Status: type-checked for Linux and Windows (`scripts/*-check.sh`); not yet
exercised on real Windows/Linux GPUs. `cargo run -p moonlight-app --example
video_surface` renders animated colour bars through the patched path.
