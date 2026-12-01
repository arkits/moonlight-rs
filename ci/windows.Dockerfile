# Windows (x86_64-pc-windows-gnu) cross type-check environment: `scripts/windows-check.sh`.
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl unzip build-essential cmake ninja-build pkg-config clang libclang-dev git \
      mingw-w64 xz-utils \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.1 \
    && rustup target add x86_64-pc-windows-gnu
# FFmpeg headers + import libraries for Windows (BtbN shared LGPL build).
RUN curl -sSL -o /tmp/ff.zip https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip \
    && unzip -q /tmp/ff.zip -d /opt && mv /opt/ffmpeg-n8.1-* /opt/ffmpeg-win64 && rm /tmp/ff.zip
ENV FFMPEG_DIR=/opt/ffmpeg-win64 \
    CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix \
    CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix \
    AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc-posix \
    BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu="--target=x86_64-w64-mingw32 -I/usr/x86_64-w64-mingw32/include -D__AMXINTRIN_H -D__AMX_COMPLEXINTRIN_H -D__AMX_FP16INTRIN_H"
WORKDIR /src
