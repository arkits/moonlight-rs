#!/usr/bin/env bash
# Release-build the client and host binaries for Linux inside Docker (the same
# Debian image as scripts/linux-check.sh) and copy them into dist/linux/.
#   scripts/linux-release.sh
#
# The binaries link the image's shared FFmpeg 7, so they run on distributions
# with the same libraries (Debian 13, Ubuntu 25.04 or newer).
set -euo pipefail
cd "$(dirname "$0")/.."
docker build -q -t moonlight-rs-linux -f ci/linux.Dockerfile ci >/dev/null
mkdir -p dist/linux
COPYFILE_DISABLE=1 tar -c --no-xattrs --exclude=./target --exclude=./.git --exclude=./dist . | docker run --rm -i \
  -v moonlight-rs-linux-target:/target \
  -v moonlight-rs-linux-cargo:/usr/local/cargo/registry \
  -v "$PWD/dist/linux:/dist" \
  -e CARGO_TARGET_DIR=/target \
  -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
  moonlight-rs-linux sh -c '
set -e
mkdir -p /src && tar -x -C /src && cd /src
cargo build --release --locked -p moonlight-app -p moonlight-host -p moonlight-host-app
cp /target/release/moonlight /target/release/moonlight-host /target/release/moonlight-host-app /dist/
chown -R "$HOST_UID:$HOST_GID" /dist'
ls -l dist/linux
