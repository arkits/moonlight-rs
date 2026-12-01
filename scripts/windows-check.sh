#!/usr/bin/env bash
# Cross type-check the workspace for Windows (x86_64-pc-windows-gnu) inside Docker.
#   scripts/windows-check.sh
set -euo pipefail
cd "$(dirname "$0")/.."
docker build -q -t moonlight-rs-windows -f ci/windows.Dockerfile ci >/dev/null
COPYFILE_DISABLE=1 tar -c --no-xattrs --exclude=./target --exclude=./.git . | docker run --rm -i \
  -v moonlight-rs-windows-target:/target \
  -v moonlight-rs-windows-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target \
  moonlight-rs-windows sh -c "mkdir -p /src && tar -x -C /src && cd /src && cargo check --workspace --all-targets --target x86_64-pc-windows-gnu"
