# Vendored, patched gpui crates

Copies of `gpui-unofficial`, `gpui-wgpu-gpui-unofficial`,
`gpui-windows-gpui-unofficial` and `gpui-macos-gpui-unofficial` 1.14.2
(Apache-2.0), wired in via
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

- **gpui-macos**: video surfaces accept 8- and 10-bit biplanar YCbCr
  (`420f`/`420v`/`xf20`/`x420`) and convert using the buffer's colour
  attachments (BT.601/709/2020 matrix, full/video range). PQ and HLG surfaces
  switch the layer to extended dynamic range (RGBA16Float, extended sRGB,
  `wantsExtendedDynamicRangeContent`) and are tone-mapped into the screen's
  EDR headroom; it switches back when no HDR surface is visible.
- **nv-codec-headers**: `nvEncodeAPI.h` from FFmpeg's nv-codec-headers
  n12.0.16.1 (MIT), used to generate NVENC bindings for the host.
- **amf**: AMD AMF public headers (`amf/public/include` `core/` and the encoder
  components) from GPUOpen-LibrariesAndSDKs/AMF at 57ee0cf (MIT, `amf/LICENSE.txt`),
  used to generate the Windows AMF bindings for the host's direct AMF encoder.
- **vpl**: Intel oneVPL API headers (`api/vpl`, without `mfxvideo++.h` and
  `preview/`) from intel/libvpl at ec718e8 (MIT, `vpl/LICENSE`), used to generate the
  Quick Sync bindings for the host's direct QSV encoder.

Status: type-checked for Linux and Windows (`scripts/*-check.sh`); not yet
exercised on real Windows/Linux GPUs. `cargo run -p moonlight-app --example
video_surface` renders animated colour bars through the patched path.
