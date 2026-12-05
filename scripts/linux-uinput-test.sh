#!/usr/bin/env bash
# Virtual gamepad tests against a real uinput: games' force-feedback effects
# must come back out as rumble for the client. Needs the uinput module on the
# Docker host (`sudo modprobe uinput`); the container runs privileged to reach it.
#   scripts/linux-uinput-test.sh
set -euo pipefail
cd "$(dirname "$0")/.."
[[ -e /dev/uinput ]] || { echo "no /dev/uinput on this machine (sudo modprobe uinput)" >&2; exit 1; }
docker build -q -t moonlight-rs-linux -f ci/linux.Dockerfile ci >/dev/null
COPYFILE_DISABLE=1 tar -c --no-xattrs --exclude=./target --exclude=./.git . | docker run --rm -i --privileged \
  -v moonlight-rs-linux-target:/target \
  -v moonlight-rs-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target \
  moonlight-rs-linux sh -c 'mkdir -p /src && tar -x -C /src && cd /src &&
    cargo test -p moonlight-host --lib input::linux -- --nocapture 2>&1 | tee /tmp/out &&
    ! grep -q "skipped: " /tmp/out'
