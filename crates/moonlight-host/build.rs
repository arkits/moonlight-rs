//! Generate NVENC bindings (Windows / Linux) from the vendored, MIT-licensed
//! `third_party/nv-codec-headers/nvEncodeAPI.h`. Uses libclang, which the
//! FFmpeg bindings already need.

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rerun-if-changed=build.rs");
    if os != "windows" && os != "linux" {
        return;
    }
    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/nv-codec-headers/nvEncodeAPI.h");
    println!("cargo:rerun-if-changed={}", header.display());
    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .allowlist_type("NV_.*|_NV_.*|NVENCSTATUS|GUID|PNVENC.*")
        .allowlist_var("NVENCAPI_.*|NV_ENC_.*|NVENC_.*")
        .prepend_enum_name(false)
        .derive_default(false)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("NVENC bindings");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("nvenc.rs");
    bindings.write_to_file(out).expect("write NVENC bindings");
}
