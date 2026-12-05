//! Generate NVENC bindings (Windows / Linux) from the vendored, MIT-licensed
//! `third_party/nv-codec-headers/nvEncodeAPI.h`, AMF bindings (Windows) from
//! `third_party/amf`, oneVPL / Quick Sync bindings (Windows / Linux) from
//! `third_party/vpl`, and libx264 bindings from the
//! system's `x264.h` where `pkg-config` finds one (sets `cfg(has_x264)`). Uses
//! libclang, which the FFmpeg bindings already need.

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(has_x264)");
    x264();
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
    if os == "windows" {
        amf();
    }
    vpl();
}

fn third_party(dir: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party").join(dir);
    println!("cargo:rerun-if-changed={}", path.display());
    path
}

/// AMD AMF (the runtime ships with the AMD driver as `amfrt64.dll`), for the direct
/// AMF encoder with long-term-reference loss recovery. C interfaces (vtables).
fn amf() {
    let dir = third_party("amf");
    let bindings = bindgen::Builder::default()
        .header_contents(
            "amf_wrapper.h",
            "#include \"core/Factory.h\"\n#include \"core/Buffer.h\"\n#include \"components/VideoEncoderVCE.h\"\n#include \"components/VideoEncoderHEVC.h\"\n#include \"components/VideoEncoderAV1.h\"\n",
        )
        .clang_arg(format!("-I{}", dir.display()))
        .allowlist_type("AMF.*|amf_.*|AMF_.*")
        .allowlist_var("AMF_.*")
        .prepend_enum_name(false)
        .derive_default(false)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("AMF bindings");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("amf.rs");
    bindings.write_to_file(out).expect("write AMF bindings");
}

/// Intel oneVPL (Quick Sync), for the direct QSV encoder with long-term-reference
/// loss recovery. The library is loaded at run time (`libvpl` or the GPU runtime).
fn vpl() {
    let dir = third_party("vpl");
    let bindings = bindgen::Builder::default()
        .header_contents("vpl_wrapper.h", "#include \"vpl/mfxstructures.h\"\n#include \"vpl/mfxsession.h\"\n#include \"vpl/mfxvideo.h\"\n")
        .clang_arg(format!("-I{}", dir.display()))
        .allowlist_type("mfx.*|_mfx.*|MFX.*")
        .allowlist_var("MFX_.*")
        .prepend_enum_name(false)
        .derive_default(false)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("oneVPL bindings");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("vpl.rs");
    bindings.write_to_file(out).expect("write oneVPL bindings");
}

/// libx264, for the direct H.264 encoder with reference invalidation. Optional:
/// without it (or with `MOONLIGHT_NO_X264` set) H.264 software encoding goes
/// through FFmpeg as before.
fn x264() {
    println!("cargo:rerun-if-env-changed=MOONLIGHT_NO_X264");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    // Windows builds use a prebuilt FFmpeg without x264 headers; nothing to look for.
    if std::env::var_os("MOONLIGHT_NO_X264").is_some() || std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        return;
    }
    // Look again when a package appears in (or leaves) pkg-config's search path, so
    // installing libx264 after a first build turns the direct encoder on.
    let default_path = std::process::Command::new("pkg-config").args(["--variable", "pc_path", "pkg-config"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let extra_path = std::env::var("PKG_CONFIG_PATH").unwrap_or_default();
    for dir in default_path.split(':').chain(extra_path.split(':')).filter(|d| !d.is_empty() && std::path::Path::new(d).is_dir()) {
        println!("cargo:rerun-if-changed={dir}");
    }
    let pkg = |arg: &str| {
        std::process::Command::new("pkg-config")
            .args([arg, "x264"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(str::to_string).collect::<Vec<_>>())
    };
    let (Some(cflags), Some(libs)) = (pkg("--cflags"), pkg("--libs")) else {
        println!("cargo:warning=libx264 not found (pkg-config x264): H.264 software encoding has no reference frame invalidation");
        return;
    };
    let bindings = bindgen::Builder::default()
        .header_contents("x264_wrapper.h", "#include <stdint.h>\n#include <x264.h>\n")
        .clang_args(cflags.iter().filter(|f| f.starts_with("-I") || f.starts_with("-D")))
        .allowlist_function("x264_.*")
        .allowlist_type("x264_.*")
        .allowlist_var("X264_.*")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate();
    let Ok(bindings) = bindings else {
        println!("cargo:warning=x264.h failed to parse: H.264 software encoding has no reference frame invalidation");
        return;
    };
    // `x264_encoder_open` is a macro for `x264_encoder_open_<X264_BUILD>`.
    let mut code = bindings.to_string();
    let Some(open) = code.split("pub fn ").find_map(|rest| rest.strip_prefix("x264_encoder_open_").map(|r| r.chars().take_while(char::is_ascii_digit).collect::<String>())) else {
        println!("cargo:warning=x264.h has no x264_encoder_open_<build>");
        return;
    };
    code.push_str(&format!("\npub use self::x264_encoder_open_{open} as x264_encoder_open;\n"));
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("x264.rs");
    std::fs::write(out, code).expect("write x264 bindings");
    for l in &libs {
        if let Some(dir) = l.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        } else if let Some(lib) = l.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
    println!("cargo:rustc-cfg=has_x264");
}
