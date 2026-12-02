#!/usr/bin/env bash
# Local performance benchmarks (see crates/moonlight-bench).
#
#   scripts/bench.sh run LABEL        micro-benchmarks + loopback streams, saved under LABEL
#   scripts/bench.sh compare A B      what changed between two labels
#
# The loop: `run base`, change something, `run try`, `compare base try`.
# Results live in target/bench/. Close other heavy work first; the loopback
# streams use the real encoder and are sensitive to a busy machine.
set -euo pipefail
cd "$(dirname "$0")/.."

# name : arguments. Sized so each stresses something different: bitrate (1440p),
# the encoder's frame-time budget (4k60, 1080p120), and FEC recovery (loss3).
SCENARIOS=(
  "1080p60:--width 1920 --height 1080 --fps 60 --bitrate 30000"
  "1080p120:--width 1920 --height 1080 --fps 120 --bitrate 50000"
  "1440p60:--width 2560 --height 1440 --fps 60 --bitrate 80000"
  "1440p60-loss3:--width 2560 --height 1440 --fps 60 --bitrate 80000 --loss 3"
  "4k60:--width 3840 --height 2160 --fps 60 --bitrate 80000"
)

bench() { cargo run --release --quiet -p moonlight-bench -- "$@"; }

case "${1:-}" in
  run)
    label="${2:?usage: scripts/bench.sh run LABEL}"
    cargo build --release --quiet -p moonlight-bench
    bench micro --label "$label" >/dev/null
    for s in "${SCENARIOS[@]}"; do
      # shellcheck disable=SC2086
      bench e2e --label "$label-${s%%:*}" --secs "${BENCH_SECS:-8}" ${s#*:} >/dev/null
    done
    echo "saved target/bench/*-$label*.json; compare with: scripts/bench.sh compare OTHER $label"
    ;;
  compare)
    a="${2:?usage: scripts/bench.sh compare A B}"
    b="${3:?usage: scripts/bench.sh compare A B}"
    echo "== micro"
    bench compare "micro-$a" "micro-$b"
    for s in "${SCENARIOS[@]}"; do
      name="${s%%:*}"
      missing_one=0
      for f in "e2e-$a-$name" "e2e-$b-$name"; do
        [ -f "target/bench/$f.json" ] || { echo "missing: target/bench/$f.json" >&2; missing_one=1; }
      done
      [ "$missing_one" = 0 ] || { missing=1; continue; }
      echo
      echo "== e2e $name"
      bench compare "e2e-$a-$name" "e2e-$b-$name"
    done
    # A scenario that failed during `run` must not look like a clean comparison.
    [ "${missing:-0}" = 0 ] || exit 1
    ;;
  *)
    sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
    exit 1
    ;;
esac
