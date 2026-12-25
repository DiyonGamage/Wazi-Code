#!/usr/bin/env bash
# Package a native Wazi Code Linux build: portable .tar.zst, .deb, .rpm and an AppImage.
#
#   packaging/linux/package-wazi-linux.sh <wazi-code-binary> <output-directory>
#
# Environment:
#   OPENCODE_RUNE_VERSION    version the binary was built with (required, e.g. 0.8.0)
#   WAZI_CLI_DIR             directory holding a fetched Linux `opencode-cli` and
#                            `opencode-cli.version`; when unset, scripts/fetch-cli.mjs downloads
#                            the pinned OpenCode CLI 2.6.3 into the package
#   WAZI_SKIP_APPIMAGE=1     skip the AppImage even when its runtime can be fetched
#   WAZI_REQUIRE_APPIMAGE=1  fail the run when the AppImage cannot be produced
#   WAZI_KEEP_SYMBOLS=1      do not strip the desktop binary
#   WAZI_MAX_GLIBC=2.31      fail when the binary requires a newer GLIBC symbol version
#   SOURCE_DATE_EPOCH        timestamp recorded in the .tar.zst entries (default 0)
#
# The bundle intentionally ships no browser engine: the live browser-engine index has no
# linux-x64 target, so the browser pane reports itself unavailable on Linux. The bundled
# OpenCode CLI is staged under /usr/share/opencode-rune, one of the folders the desktop's
# CLI lookup checks beside /usr/bin/wazi-code.
set -euo pipefail

die() { echo "package-wazi-linux: $*" >&2; exit 1; }

bin=$(realpath "${1:?usage: package-wazi-linux.sh <wazi-code-binary> <output-directory>}")
mkdir -p "${2:?usage: package-wazi-linux.sh <wazi-code-binary> <output-directory>}"
out=$(realpath "$2")
version=${OPENCODE_RUNE_VERSION:?OPENCODE_RUNE_VERSION is required}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.+][0-9A-Za-z.+-]+)?$ ]] || die "invalid OPENCODE_RUNE_VERSION '$version'"

script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)

installed=$("$bin" --version 2>/dev/null || true)
[[ $installed == "opencode-rune $version ("* ]] || die "binary --version is '$installed', expected 'opencode-rune $version (<channel>)'"

machine=$(uname -m)
case $machine in
  x86_64)
    arch=x64
    deb_arch=amd64
    rpm_arch=x86_64
    appimage_runtime=runtime-x86_64
    appimage_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
    ;;
  aarch64)
    arch=arm64
    deb_arch=arm64
    rpm_arch=aarch64
    appimage_runtime=runtime-aarch64
    appimage_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
    ;;
  *) die "unsupported machine '$machine' (x86_64 and aarch64 are supported)" ;;
esac

stem="$out/Wazi-Code-$version-linux-$arch"
work=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
root=$work/root
icon_dir=share/icons/hicolor
desktop=share/applications/wazi-code.desktop
doc=share/doc/wazi-code
cli_dir=$root/usr/share/opencode-rune
icon_sizes=(16 22 24 32 48 64 128 256 512)

# 1. Desktop binary.
install -Dm755 "$bin" "$root/usr/bin/wazi-code"
if [ "${WAZI_KEEP_SYMBOLS:-0}" != "1" ] && command -v strip >/dev/null 2>&1; then
  # Keep .eh_frame for unwinding; only drop symbols/debug tables.
  strip --strip-unneeded "$root/usr/bin/wazi-code"
fi
[[ $("$root/usr/bin/wazi-code" --version) == "$installed" ]] || die "staged binary no longer reports '$installed' after stripping"
"$root/usr/bin/wazi-code" --unwind-check >/dev/null || die "staged binary failed --unwind-check"

# 2. Dynamic dependencies (informational) and optional glibc ceiling check. `-V` adds the
# version-need section where the required GLIBC_x.y symbols are listed.
check_elf() {
  local elf=$1 label=$2
  local info ver top
  info=$(readelf -dV "$elf")
  echo "package-wazi-linux: dynamic dependencies of $label:" >&2
  grep -E '\(NEEDED\)' <<< "$info" >&2 || true
  if grep -Eq '\(NEEDED\).*\[libstdc\+\+\.so\.6\]' <<< "$info"; then
    die "$label dynamically links libstdc++.so.6; build with the zig C++ wrapper (scripts/setup-linux-zig-cc.sh)"
  fi
  if [ -n "${WAZI_MAX_GLIBC:-}" ]; then
    local max_glibc=${WAZI_MAX_GLIBC#GLIBC_}
    local highest=none
    while IFS= read -r ver; do
      [ -n "$ver" ] || continue
      highest=$ver
      top=$(printf '%s\n%s\n' "$max_glibc" "$ver" | LC_ALL=C sort -V | tail -n1)
      if [ "$top" != "$max_glibc" ]; then
        die "$label requires GLIBC_$ver, newer than the $max_glibc ceiling"
      fi
    done < <(grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' <<< "$info" | sed 's/^GLIBC_//' | LC_ALL=C sort -uV || true)
    echo "package-wazi-linux: $label glibc ceiling ok (max GLIBC_$highest <= GLIBC_$max_glibc, no libstdc++.so.6)" >&2
  fi
}

if command -v readelf >/dev/null 2>&1; then
  check_elf "$root/usr/bin/wazi-code" wazi-code
elif [ -n "${WAZI_MAX_GLIBC:-}" ]; then
  die "readelf (binutils) is required when WAZI_MAX_GLIBC is set"
fi

office_out=$("$root/usr/bin/wazi-code" --office-check 2>&1) || {
  echo "package-wazi-linux: staged --office-check failed: $office_out" >&2
  exit 1
}
echo "package-wazi-linux: $office_out" >&2

# 3. Bundled OpenCode CLI 2.6.3 (Linux x64/arm64), staged where find_bundled_cli looks on Linux.
if [ -n "${WAZI_CLI_DIR:-}" ]; then
  [ -f "$WAZI_CLI_DIR/opencode-cli" ] || die "WAZI_CLI_DIR has no opencode-cli"
  [ -f "$WAZI_CLI_DIR/opencode-cli.version" ] || die "WAZI_CLI_DIR has no opencode-cli.version"
  install -Dm755 "$WAZI_CLI_DIR/opencode-cli" "$cli_dir/opencode-cli"
  install -Dm644 "$WAZI_CLI_DIR/opencode-cli.version" "$cli_dir/opencode-cli.version"
else
  node "$repo_root/scripts/fetch-cli.mjs" --target "linux-$arch" --dest "$cli_dir" --version 2.6.3
  chmod 0755 "$cli_dir/opencode-cli"
  chmod 0644 "$cli_dir/opencode-cli.version"
fi
[ "$(tr -d '\r\n' < "$cli_dir/opencode-cli.version")" = "2.6.3" ] || die "bundled CLI version is not 2.6.3"
if command -v readelf >/dev/null 2>&1; then
  check_elf "$cli_dir/opencode-cli" opencode-cli
elif [ -n "${WAZI_MAX_GLIBC:-}" ]; then
  die "readelf (binutils) is required when WAZI_MAX_GLIBC is set"
fi

# 4. Icons, desktop entry and licenses.
for size in 16 22 24 32 48 64 128 256; do
  install -Dm644 "$repo_root/apps/desktop/assets/icon/linux/$size.png" "$root/usr/$icon_dir/${size}x${size}/apps/wazi-code.png"
done
install -Dm644 "$repo_root/apps/desktop/assets/icon/art-512.png" "$root/usr/$icon_dir/512x512/apps/wazi-code.png"

mkdir -p "$root/usr/share/applications"
cat > "$root/usr/$desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Wazi Code
Comment=AI coding agent desktop client with Egress IP rotation
Exec=/usr/bin/wazi-code %u
Icon=wazi-code
StartupWMClass=opencode-rune
Categories=Development;
Terminal=false
MimeType=x-scheme-handler/wazi;
EOF
chmod 0644 "$root/usr/$desktop"

install -Dm644 "$repo_root/LICENSE" "$root/usr/$doc/LICENSE"
install -Dm644 "$repo_root/THIRD_PARTY_NOTICES.md" "$root/usr/$doc/THIRD_PARTY_NOTICES.md"
install -Dm644 "$repo_root/wazi/OpenCode-CLI-LICENSE.txt" "$root/usr/$doc/OpenCode-CLI-LICENSE.txt"
install -Dm644 "$repo_root/wazi/skills/LICENSE" "$root/usr/$doc/Superpowers-LICENSE.txt"

# Normalize directory modes under usr so a restrictive umask (e.g. 0077) cannot leak 0700 dirs.
find "$root/usr" -type d -exec chmod 0755 {} +

# 5. Deterministic portable tarball: an XDG-style usr/ prefix tree (extract into ~/.local, or use
# the packages below). Entries are sorted and owned by 0:0 with a fixed timestamp.
command -v zstd >/dev/null 2>&1 || die "zstd is required to write $stem.tar.zst"
LC_ALL=C tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${SOURCE_DATE_EPOCH:-0}" \
  -C "$root/usr" -cf - bin share | zstd -f -T0 -19 -q -o "$stem.tar.zst"
tar_listing=$(zstd -dc "$stem.tar.zst" | tar --numeric-owner -tvf -)
grep -Eq '^-rwxr-xr-x 0/0 .* bin/wazi-code$' <<< "$tar_listing" || die "tar.zst is missing bin/wazi-code"
grep -Eq '^-rwxr-xr-x 0/0 .* share/opencode-rune/opencode-cli$' <<< "$tar_listing" || die "tar.zst is missing the bundled opencode-cli"
grep -Eq '^-rw-r--r-- 0/0 .* share/applications/wazi-code\.desktop$' <<< "$tar_listing" || die "tar.zst is missing the desktop entry"

# 6. AppImage (type 2 runtime pinned to the 20251108 release, verified by SHA-256). Failure to
# fetch the runtime or run mksquashfs skips the AppImage unless WAZI_REQUIRE_APPIMAGE=1.
appimage_runtime_url="https://github.com/AppImage/type2-runtime/releases/download/20251108/$appimage_runtime"
appimage_cache="${XDG_CACHE_HOME:-$HOME/.cache}/wazi-code/appimage-runtime/20251108/$appimage_runtime"

fetch_appimage_runtime() {
  local dest=$1
  if [ -f "$appimage_cache" ] && [ ! -L "$appimage_cache" ] \
    && echo "$appimage_sha  $appimage_cache" | sha256sum --check --status 2>/dev/null; then
    cp "$appimage_cache" "$dest"
    return 0
  fi
  local attempt
  for attempt in 1 2 3; do
    rm -f "$dest"
    if curl --fail --silent --show-error --location --connect-timeout 15 --max-time 180 \
        -o "$dest" "$appimage_runtime_url" 2>"$work/runtime.err" \
      && echo "$appimage_sha  $dest" | sha256sum --check --status 2>/dev/null; then
      mkdir -p "$(dirname "$appimage_cache")" 2>/dev/null && cp "$dest" "$appimage_cache" 2>/dev/null || true
      return 0
    fi
    echo "package-wazi-linux: AppImage runtime fetch failed (attempt $attempt/3): $(tr '\r\n' '  ' < "$work/runtime.err" 2>/dev/null | cut -c1-200)" >&2
    sleep $((attempt * 2))
  done
  rm -f "$dest"
  return 1
}

appimage_ok=0
if [ "${WAZI_SKIP_APPIMAGE:-0}" = "1" ]; then
  echo "package-wazi-linux: skipping AppImage (WAZI_SKIP_APPIMAGE=1)" >&2
else
  if command -v mksquashfs >/dev/null 2>&1 && fetch_appimage_runtime "$work/runtime"; then
    echo "$appimage_sha  $work/runtime" | sha256sum --check --status ||
      die "AppImage runtime SHA-256 mismatch"
    mkdir -p "$work/AppDir"
    cp -al "$root/usr" "$work/AppDir/usr"
    # The AppDir desktop entry runs the binary relative to AppRun; the packaged copy keeps /usr/bin.
    rm -f "$work/AppDir/usr/$desktop"
    sed 's|^Exec=/usr/bin/wazi-code |Exec=wazi-code |' "$root/usr/$desktop" > "$work/AppDir/usr/$desktop"
    chmod 0644 "$work/AppDir/usr/$desktop"
    ln -s "usr/bin/wazi-code" "$work/AppDir/AppRun"
    ln -s "usr/$icon_dir/512x512/apps/wazi-code.png" "$work/AppDir/wazi-code.png"
    ln -s "usr/$icon_dir/512x512/apps/wazi-code.png" "$work/AppDir/.DirIcon"
    ln -s "usr/$desktop" "$work/AppDir/wazi-code.desktop"
    mksquashfs "$work/AppDir" "$work/app.squashfs" -root-owned -noappend -comp zstd -Xcompression-level 19 -no-progress >/dev/null
    cat "$work/runtime" "$work/app.squashfs" > "$stem.AppImage"
    chmod +x "$stem.AppImage"
    appver=$("$stem.AppImage" --appimage-extract-and-run --version 2>/dev/null || true)
    if [[ $appver == "$installed" ]]; then
      appimage_ok=1
      echo "package-wazi-linux: AppImage ok ($appver)" >&2
    else
      rm -f "$stem.AppImage"
      echo "package-wazi-linux: AppImage self-check failed ('$appver')" >&2
    fi
    rm -rf "$work/AppDir" "$work/app.squashfs" "$work/runtime"
  else
    echo "package-wazi-linux: AppImage skipped (mksquashfs missing or runtime unavailable)" >&2
  fi
fi
if [ "$appimage_ok" != "1" ]; then
  if [ "${WAZI_REQUIRE_APPIMAGE:-0}" = "1" ]; then
    die "AppImage was required (WAZI_REQUIRE_APPIMAGE=1) but could not be built"
  fi
fi

# 7. Debian package.
mkdir -p "$root/DEBIAN"
installed_size=$(du -sk "$root/usr" | cut -f1)
deb_version=${version//-/\~}
cat > "$root/DEBIAN/control" <<EOF
Package: wazi-code
Version: $deb_version
Architecture: $deb_arch
Maintainer: Diyon Gamage <DiyonGamage@users.noreply.github.com>
Section: devel
Priority: optional
Installed-Size: $installed_size
Depends: libc6, libgcc-s1, libfontconfig1, libxkbcommon0, libwayland-client0, libx11-6, libxcb1, libdbus-1-3, libssl3, libudev1
Recommends: xdg-utils
Suggests: cloudflare-warp, tor, wireguard-tools, pkexec
Description: Wazi Code desktop client
 Wazi Code is an independent MIT-licensed desktop client for OpenCode with
 an Egress router (Cloudflare WARP, proxy, Tor, WireGuard), free usage reset
 and /jailbreak profiles for free models.
EOF
chmod 0644 "$root/DEBIAN/control"
dpkg-deb -Zxz --root-owner-group --build "$root" "$stem.deb" >/dev/null
[[ $(dpkg-deb --field "$stem.deb" Package) == "wazi-code" ]] || die "deb Package field is wrong"
[[ $(dpkg-deb --field "$stem.deb" Version) == "$deb_version" ]] || die "deb Version field is wrong"
rm -rf "$work/deb-extract"
dpkg-deb --extract "$stem.deb" "$work/deb-extract"
[[ $("$work/deb-extract/usr/bin/wazi-code" --version) == "$installed" ]] || die "extracted deb binary does not run"
[[ -x "$work/deb-extract/usr/share/opencode-rune/opencode-cli" ]] || die "deb is missing the bundled opencode-cli"
grep -Fxq "Exec=/usr/bin/wazi-code %u" "$work/deb-extract/usr/$desktop" || die "deb desktop entry Exec is wrong"
echo "package-wazi-linux: deb ok ($deb_arch)" >&2
rm -rf "$work/deb-extract"

# 8. RPM package (zstd payload, no stripping so the bundled Bun-based CLI payload stays intact).
rpm_version=${version//-/.}
rpm_files="/usr/bin/wazi-code
/usr/share/opencode-rune/opencode-cli
/usr/share/opencode-rune/opencode-cli.version
/usr/share/applications/wazi-code.desktop"
for size in "${icon_sizes[@]}"; do
  rpm_files+=$'\n'"/usr/share/icons/hicolor/${size}x${size}/apps/wazi-code.png"
done
for name in LICENSE THIRD_PARTY_NOTICES.md OpenCode-CLI-LICENSE.txt Superpowers-LICENSE.txt; do
  rpm_files+=$'\n'"/usr/share/doc/wazi-code/$name"
done
mkdir -p "$work/rpm"
cat > "$work/wazi-code.spec" <<EOF
Name: wazi-code
Version: $rpm_version
Release: 1
Summary: Wazi Code desktop client
License: MIT
URL: https://github.com/DiyonGamage/Wazi-Code
BuildArch: $rpm_arch
AutoReqProv: no
Requires: glibc, libgcc, fontconfig, libxkbcommon, libwayland-client, libX11, libxcb, dbus-libs, openssl-libs, systemd-libs
Recommends: xdg-utils
Suggests: cloudflare-warp, tor, wireguard-tools, polkit

%description
Wazi Code is an independent MIT-licensed desktop client for OpenCode with an
Egress router (Cloudflare WARP, proxy, Tor, WireGuard), free usage reset and
/jailbreak profiles for free models.

%install
mkdir -p "%{buildroot}"
cp -a "$root/usr" "%{buildroot}/"

%files
$rpm_files
EOF
# Keep __strip a no-op and disable debuginfo: opencode-cli is a Bun single-file executable whose
# payload sits at EOF. Multi-threaded zstd payload (RPM 4.14+).
rpmbuild -bb --quiet \
  --define "_topdir $work/rpm" \
  --define 'debug_package %{nil}' \
  --define '__strip /bin/true' \
  --define '_binary_payload w19T0.zstdio' \
  "$work/wazi-code.spec" >/dev/null
rpm_file=$(find "$work/rpm/RPMS" -type f -name 'wazi-code-*.rpm' | head -n1)
[ -n "$rpm_file" ] || die "rpmbuild produced no package"
cp "$rpm_file" "$stem.rpm"
[[ $(rpm -qp --qf '%{NAME}' "$stem.rpm" 2>/dev/null) == "wazi-code" ]] || die "rpm Name is wrong"
[[ $(rpm -qp --qf '%{VERSION}' "$stem.rpm" 2>/dev/null) == "$rpm_version" ]] || die "rpm Version is wrong"
[[ $(rpm -qp --qf '%{PAYLOADCOMPRESSOR}' "$stem.rpm" 2>/dev/null) == "zstd" ]] || die "rpm payload is not zstd"
rpm -qp --list "$stem.rpm" 2>/dev/null | grep -Fxq "/usr/bin/wazi-code" || die "rpm is missing /usr/bin/wazi-code"
rpm -qp --list "$stem.rpm" 2>/dev/null | grep -Fxq "/usr/share/opencode-rune/opencode-cli" || die "rpm is missing the bundled opencode-cli"
rpm -qp --list "$stem.rpm" 2>/dev/null | grep -Fxq "/usr/share/applications/wazi-code.desktop" || die "rpm is missing the desktop entry"
echo "package-wazi-linux: rpm ok ($rpm_arch)" >&2

# 9. Checksums for every artifact produced.
: > "$work/SHA256SUMS"
for artifact in "$stem.tar.zst" "$stem.AppImage" "$stem.deb" "$stem.rpm"; do
  if [ -f "$artifact" ]; then
    (cd "$out" && sha256sum "$(basename "$artifact")") >> "$work/SHA256SUMS"
  fi
done
mv "$work/SHA256SUMS" "$out/SHA256SUMS"
echo "package-wazi-linux: wrote artifacts for Wazi Code $version ($arch) to $out" >&2
ls -1 "$stem".* "$out/SHA256SUMS" >&2
