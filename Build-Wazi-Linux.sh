#!/usr/bin/env bash
# Build the native Linux Wazi Code client and stage its Linux packages.
#
#   ./Build-Wazi-Linux.sh [--skip-build] [--bin <path>] [--out <dir>] [--version <version>]
#
# Run on Linux (x86_64 or aarch64). Installs nothing itself. Prerequisites: Rust stable (rustup),
# Node.js 18+, git, clang, cmake, pkg-config, nasm, and the development packages for fontconfig,
# xkbcommon, wayland, X11, xcb, dbus, udev and OpenSSL; packaging needs rpm, squashfs-tools, zstd,
# binutils (readelf/strip) and curl for the pinned AppImage runtime. See README.md
# ("Build on Linux / Arch") for the Arch and Debian/Ubuntu package lists.
#
# By default this builds `target/release-quick/opencode-desktop` and writes to
# target/Wazi-Code-Linux:
#   Wazi-Code-<version>-linux-<arch>.tar.zst   bin/ + share/ (an XDG ~/.local prefix; extract there)
#   Wazi-Code-<version>-linux-<arch>.deb       Debian/Ubuntu
#   Wazi-Code-<version>-linux-<arch>.rpm       Fedora/openSUSE
#   Wazi-Code-<version>-linux-<arch>.AppImage  portable single file (x86_64/aarch64 runtime)
#   SHA256SUMS
set -euo pipefail

die() { echo "Build-Wazi-Linux: $*" >&2; exit 1; }

root=$(cd "$(dirname "$0")" && pwd)
out=${WAZI_OUT:-$root/target/Wazi-Code-Linux}
version=${OPENCODE_RUNE_VERSION:-}
skip_build=0
bin=${WAZI_BIN:-}

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build)
      skip_build=1
      shift
      ;;
    --out)
      [ $# -ge 2 ] || die "--out needs a directory"
      out=$2
      shift 2
      ;;
    --bin)
      [ $# -ge 2 ] || die "--bin needs a path"
      bin=$2
      shift 2
      ;;
    --version)
      [ $# -ge 2 ] || die "--version needs a value"
      version=$2
      shift 2
      ;;
    -h | --help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *) die "unknown argument '$1' (try --help)" ;;
  esac
done

if [ -z "$version" ]; then
  version=$(sed -n 's/^pub(crate) const WAZI_VERSION: &str = "\(.*\)";$/\1/p' "$root/apps/desktop/src/wazi_version.rs")
  [ -n "$version" ] || die "could not read WAZI_VERSION from apps/desktop/src/wazi_version.rs"
fi
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.+][0-9A-Za-z.+-]+)?$ ]] || die "invalid version '$version'"
[ "$(uname -s)" = "Linux" ] || die "run this on Linux (it builds and packages the Linux client)"

cd "$root"
export OPENCODE_RUNE_EMBED_PLUGINS=1
export OPENCODE_RUNE_WINDOW_TITLE='Wazi Code'
export OPENCODE_RUNE_BUNDLE_ID='dev.wazi.code'
export OPENCODE_RUNE_URL_SCHEME='wazi'
export OPENCODE_RUNE_VERSION="$version"
export OPENCODE_RUNE_BUILD_CHANNEL="${OPENCODE_RUNE_BUILD_CHANNEL:-local}"
command -v node >/dev/null 2>&1 || die "Node.js 18+ is required (scripts/fetch-cli.mjs downloads the bundled OpenCode CLI)"

if [ "$skip_build" != 1 ]; then
  [ -z "$bin" ] || die "--bin and a build cannot be combined (use --skip-build)"
  cargo build --locked -p opencode-desktop --profile release-quick
fi
if [ -z "$bin" ]; then
  case $(uname -m) in
    x86_64) target_triple=x86_64-unknown-linux-gnu ;;
    aarch64) target_triple=aarch64-unknown-linux-gnu ;;
    *) die "unsupported machine $(uname -m)" ;;
  esac
  target_dir=${CARGO_TARGET_DIR:-$root/target}
  for candidate in "$target_dir/release-quick/opencode-desktop" "$target_dir/$target_triple/release-quick/opencode-desktop"; do
    if [ -x "$candidate" ]; then
      bin=$candidate
      break
    fi
  done
fi
[ -n "$bin" ] && [ -x "$bin" ] || die "release binary not found; build it with: cargo build --locked -p opencode-desktop --profile release-quick"

mkdir -p "$out"
echo "Build-Wazi-Linux: packaging Wazi Code $version from $bin"
OPENCODE_RUNE_VERSION="$version" bash "$root/packaging/linux/package-wazi-linux.sh" "$bin" "$out"
