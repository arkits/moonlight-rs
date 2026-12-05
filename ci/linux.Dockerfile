# Linux build environment: `scripts/linux-check.sh` (needs Docker).
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl build-essential cmake pkg-config clang libclang-dev git \
      libavcodec-dev libx264-dev libavutil-dev libswscale-dev libavformat-dev libavdevice-dev libva-dev \
      libasound2-dev libopus-dev libudev-dev \
      libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libx11-xcb-dev libxcb1-dev libxtst-dev \
      libxext-dev libxcursor-dev libxi-dev libxfixes-dev libxrandr-dev libxss-dev \
      xvfb xdotool x11-apps x11-utils libavfilter-dev \
      libvulkan-dev libfontconfig-dev libfreetype-dev libzstd-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.1
WORKDIR /src
