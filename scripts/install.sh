#!/bin/sh
# Installs the moonlight-rs client and host from a GitHub release.
#
#   curl -fsSL https://arkits.github.io/moonlight-rs/install.sh | sh
#   curl -fsSL https://arkits.github.io/moonlight-rs/install.sh | sh -s -- --uninstall
#
# Options (or the matching environment variables):
#   --dir DIR        where the release is unpacked   MOONLIGHT_INSTALL_DIR  (~/.local/share/moonlight-rs)
#   --bin-dir DIR    where the commands are linked   MOONLIGHT_BIN_DIR      (~/.local/bin)
#   --version TAG    release tag to install          MOONLIGHT_VERSION      (nightly)
#   --uninstall      remove a previous install
#
# Supports macOS on Apple silicon and Linux on x86_64. On Windows, use install.ps1.
# Running it again updates an existing install in place.
set -eu

# Everything is in one brace group so that a truncated `curl | sh` download
# runs nothing at all.
{
REPO="arkits/moonlight-rs"
BINS="moonlight moonlight-host moonlight-host-app"

install_dir="${MOONLIGHT_INSTALL_DIR:-$HOME/.local/share/moonlight-rs}"
bin_dir="${MOONLIGHT_BIN_DIR:-$HOME/.local/bin}"
version="${MOONLIGHT_VERSION:-nightly}"
uninstall=0

if [ -t 1 ]; then B=$(printf '\033[1m'); D=$(printf '\033[2m'); R=$(printf '\033[31m'); Y=$(printf '\033[33m'); N=$(printf '\033[0m')
else B=; D=; R=; Y=; N=; fi
say()  { printf '%s\n' "$*"; }
step() { printf '%s==>%s %s\n' "$B" "$N" "$*"; }
warn() { printf '%swarning:%s %s\n' "$Y" "$N" "$*" >&2; }
die()  { printf '%serror:%s %s\n' "$R" "$N" "$*" >&2; exit 1; }

usage() {
  cat <<EOF
Install the moonlight-rs client and host from a GitHub release.

Usage: install.sh [--dir DIR] [--bin-dir DIR] [--version TAG] [--uninstall]

  --dir DIR       where the release is unpacked (default ~/.local/share/moonlight-rs)
  --bin-dir DIR   where the commands go (default ~/.local/bin)
  --version TAG   release tag to install (default nightly)
  --uninstall     remove a previous install
EOF
}

# Refuse to replace or delete a directory unless it is empty or holds an install.
check_owned() {
  [ -d "$1" ] || return 0
  [ -z "$(ls -A "$1")" ] && return 0
  [ -f "$1/moonlight" ] && return 0
  die "$1 exists and doesn't look like a moonlight-rs install; not touching it"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --dir) install_dir="${2:?--dir needs a value}"; shift 2 ;;
    --bin-dir) bin_dir="${2:?--bin-dir needs a value}"; shift 2 ;;
    --version) version="${2:?--version needs a value}"; shift 2 ;;
    --uninstall) uninstall=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

if [ "$uninstall" = 1 ]; then
  for b in $BINS; do
    # Only remove the wrappers this script made.
    if [ -f "${bin_dir:?}/${b:?}" ] && grep -q "moonlight-rs install.sh" "${bin_dir:?}/${b:?}" 2>/dev/null; then
      rm -f "${bin_dir:?}/${b:?}"
    fi
  done
  check_owned "$install_dir"
  rm -rf "${install_dir:?}"
  step "Removed $install_dir and the commands in $bin_dir"
  say "Settings and paired hosts are kept; see https://arkits.github.io/moonlight-rs/docs/installation/#uninstall"
  exit 0
fi

os=$(uname -s); arch=$(uname -m)
case "$os/$arch" in
  Darwin/arm64) pkg=moonlight-rs-macos-arm64 ;;
  Darwin/x86_64)
    # Under Rosetta, uname reports x86_64 on Apple silicon.
    if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then pkg=moonlight-rs-macos-arm64
    else die "Intel Macs have no prebuilt binaries yet. Build from source: https://arkits.github.io/moonlight-rs/docs/installation/#build-from-source"; fi ;;
  Linux/x86_64|Linux/amd64) pkg=moonlight-rs-linux-x86_64 ;;
  Linux/*) die "Linux on $arch has no prebuilt binaries yet. Build from source: https://arkits.github.io/moonlight-rs/docs/installation/#build-from-source" ;;
  MINGW*|MSYS*|CYGWIN*) die "on Windows, run in PowerShell:  irm https://arkits.github.io/moonlight-rs/install.ps1 | iex" ;;
  *) die "no prebuilt binaries for $os $arch" ;;
esac

if command -v curl >/dev/null 2>&1; then
  # fetch FILE PROGRESS URL: PROGRESS non-empty shows a progress bar.
  fetch() { if [ -n "$2" ]; then set -- "$1" -# "$3"; else set -- "$1" -sS "$3"; fi
            curl -fL --retry 3 --proto '=https' --tlsv1.2 "$2" -o "$1" "$3"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { if [ -n "$2" ]; then wget -q --show-progress -O "$1" "$3"; else wget -q -O "$1" "$3"; fi; }
else
  die "curl or wget is required"
fi
command -v tar >/dev/null 2>&1 || die "tar is required"

check_owned "$install_dir"

base="https://github.com/$REPO/releases/download/$version"
tmp=$(mktemp -d 2>/dev/null || mktemp -d -t moonlight-rs)
trap 'rm -rf "$tmp"' EXIT INT TERM

step "Downloading $pkg ($version)"
progress=; [ -t 2 ] && progress=1
fetch "$tmp/$pkg.tar.gz" "$progress" "$base/$pkg.tar.gz" || die "download failed: $base/$pkg.tar.gz"

# Verify against the release's SHA256SUMS when it has one.
if fetch "$tmp/SHA256SUMS" "" "$base/SHA256SUMS" 2>/dev/null; then
  want=$(awk -v f="$pkg.tar.gz" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
  if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$tmp/$pkg.tar.gz" | awk '{print $1}')
  elif command -v shasum >/dev/null 2>&1; then got=$(shasum -a 256 "$tmp/$pkg.tar.gz" | awk '{print $1}')
  else got=; fi
  if [ -z "$want" ] || [ -z "$got" ]; then warn "could not verify the checksum"
  elif [ "$want" != "$got" ]; then die "checksum mismatch for $pkg.tar.gz (expected $want, got $got)"
  else say "${D}checksum OK${N}"; fi
else
  warn "this release has no SHA256SUMS; skipping checksum verification"
fi

tar -xzf "$tmp/$pkg.tar.gz" -C "$tmp"
[ -x "$tmp/$pkg/moonlight" ] || die "unexpected archive layout"

# On macOS, the browser-less download carries no quarantine flag, but clear it
# anyway in case the archive came from somewhere that set one.
if [ "$os" = Darwin ]; then xattr -dr com.apple.quarantine "$tmp/$pkg" 2>/dev/null || true; fi

mkdir -p "$(dirname "$install_dir")"
# The wrappers below need an absolute path.
install_dir="$(cd "$(dirname "$install_dir")" && pwd)/$(basename "$install_dir")"
step "Installing to $install_dir"
rm -rf "${install_dir:?}.new"
mv "$tmp/$pkg" "${install_dir:?}.new"
rm -rf "${install_dir:?}"
mv "${install_dir:?}.new" "$install_dir"

# Small wrappers instead of symlinks: the macOS binaries find their bundled
# libraries relative to their own location.
mkdir -p "$bin_dir"
for b in $BINS; do
  if [ -e "$bin_dir/$b" ] && ! grep -q "moonlight-rs install.sh" "$bin_dir/$b" 2>/dev/null; then
    warn "$bin_dir/$b exists and wasn't made by this script; leaving it alone"
    continue
  fi
  printf '#!/bin/sh\n# Created by moonlight-rs install.sh\nexec "%s/%s" "$@"\n' "$install_dir" "$b" > "$bin_dir/$b"
  chmod 755 "$bin_dir/$b"
done

if [ "$os" = Linux ] && command -v ldd >/dev/null 2>&1; then
  missing=$(ldd "$install_dir/moonlight" "$install_dir/moonlight-host" 2>/dev/null | awk '/not found/ {print $1}' | sort -u | tr '\n' ' ')
  if [ -n "$missing" ]; then
    warn "missing shared libraries: $missing"
    say "  These builds need FFmpeg 7 (Debian 13, Ubuntu 25.04 or newer). On Debian or Ubuntu:"
    say "    sudo apt install libavcodec61 libavformat61 libavdevice61 libswscale8 libasound2t64 libopus0 libudev1 libxtst6 libxkbcommon-x11-0 libvulkan1"
  fi
fi

step "Installed moonlight-rs $version"
say "  moonlight            client"
say "  moonlight-host-app   host (desktop app)"
say "  moonlight-host       host (headless CLI)"

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *)
    say ""
    warn "$bin_dir is not on your PATH. Add it, e.g.:"
    case "${SHELL:-}" in
      */fish) say "    fish_add_path $bin_dir" ;;
      */zsh) say "    echo 'export PATH=\"$bin_dir:\$PATH\"' >> ~/.zshrc" ;;
      *) say "    echo 'export PATH=\"$bin_dir:\$PATH\"' >> ~/.profile" ;;
    esac ;;
esac
if [ "$os" = Darwin ]; then
  say ""
  say "The host needs Screen Recording and Accessibility permission for the terminal that runs it"
  say "(System Settings > Privacy & Security)."
fi
say ""
say "Next: https://arkits.github.io/moonlight-rs/docs/first-stream/"
}
