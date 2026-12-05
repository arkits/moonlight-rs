#!/usr/bin/env bash
# End-to-end host test on Linux inside Docker, on a virtual X display:
# moonlight-host captures the Xvfb screen (x11grab) and injects input (XTest);
# the e2e example pairs, streams, decodes (FFmpeg) and moves the mouse.
#   scripts/linux-host-e2e.sh [codec]     # codec: h264 (default) | hevc | av1
set -euo pipefail
cd "$(dirname "$0")/.."
docker build -q -t moonlight-rs-linux -f ci/linux.Dockerfile ci >/dev/null
codec=${1:-h264}
COPYFILE_DISABLE=1 tar -c --no-xattrs --exclude=./target --exclude=./.git . | docker run --rm -i \
  -v moonlight-rs-linux-target:/target \
  -v moonlight-rs-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target -e CODEC="$codec" \
  moonlight-rs-linux bash -c '
set -euo pipefail
mkdir -p /src && tar -x -C /src && cd /src
cargo build -q -p moonlight-host --bins --examples
Xvfb :99 -ac -screen 0 1280x720x24 >/dev/null 2>&1 &
export DISPLAY=:99
sleep 1
xlogo -geometry 600x400+100+100 -bg "#3366cc" -fg white &
xev -geometry 300x200+900+400 >/tmp/xev.log 2>&1 &
sleep 0.5
xdotool search --name "Event Tester" windowfocus 2>/dev/null || true
sleep 0.5
xdotool mousemove 100 100
MOONLIGHT_HOST_STATE=/tmp/host.json RUST_LOG=info /target/debug/moonlight-host --name LinuxHost --capture screen --audio tone --pin 1234 >/tmp/host.log 2>&1 &
sleep 3
TEXT="hi Zé€!" DUMP=/tmp/frame.ppm RUST_LOG=warn /target/debug/examples/e2e 127.0.0.1 6
echo "typed into xev (expect h i space Z eacute EuroSign exclam): $(grep -o "keysym 0x[0-9a-f]*, [A-Za-z0-9_]*" /tmp/xev.log | grep -v -E "Shift|Control" | awk "NR%2==1{print \$3}" | tr "\n" " ")"
echo "pointer after streaming (started at 100,100; client moved it right): $(xdotool getmouselocation)"
grep -E "can encode|screen capture|video encoding|video send path|libx264 directly|control stream|ending session" /tmp/host.log | sed "s/\x1b\[[0-9;]*m//g"
python3 - <<PY || true
d=open("/tmp/frame.ppm","rb").read().split(b"\n",3)[3]
at=lambda x,y: tuple(d[3*(y*1280+x):3*(y*1280+x)+3])
print("inside xlogo window (expect ~51,102,204):", at(120,480), " outside (expect black):", at(1000,650))
PY
'
