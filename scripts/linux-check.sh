#!/usr/bin/env bash
# Type-check (default) or test the whole workspace on Linux inside Docker.
#   scripts/linux-check.sh            # cargo check --workspace --all-targets
#   scripts/linux-check.sh test       # cargo test --workspace (no GPU/audio needed)
#
# Sources are streamed in with tar rather than bind-mounted: VM-backed Docker
# (OrbStack, Docker Desktop) can serve stale file contents right after edits.
set -euo pipefail
cd "$(dirname "$0")/.."
docker build -q -t moonlight-rs-linux -f ci/linux.Dockerfile ci >/dev/null
cmd=${1:-check}
args="--workspace"
[[ $cmd == check ]] && args+=" --all-targets"
COPYFILE_DISABLE=1 tar -c --no-xattrs --exclude=./target --exclude=./.git . | docker run --rm -i \
  -v moonlight-rs-linux-target:/target \
  -v moonlight-rs-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target \
  moonlight-rs-linux sh -c "mkdir -p /src && tar -x -C /src && cd /src && cargo $cmd $args"
