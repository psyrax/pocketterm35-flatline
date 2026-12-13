#!/bin/bash
# Runs INSIDE the build container (see scripts/build.sh). Not meant to be run on the host.
set -euo pipefail

[ -f /src/Cargo.toml ] && [ -d /cache/target ] || { echo "[container] run this through scripts/build.sh" >&2; exit 1; }
export DEBIAN_FRONTEND=noninteractive
log() { echo "[container] $*"; }

log "installing build dependencies"
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
    build-essential pkg-config curl ca-certificates file dpkg-dev \
    libseat-dev libinput-dev libudev-dev libgbm-dev libdrm-dev libegl-dev \
    libxkbcommon-dev libfontconfig-dev >/dev/null

# Debian Trixie ships rustc 1.85; Slint 1.19 needs 1.95+. rustup installs the version pinned in
# rust-toolchain.toml.
if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    log "installing rustup"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none >/dev/null
fi
export PATH="$CARGO_HOME/bin:$PATH"

cd /src
log "toolchain: $(rustc --version)"
log "testing"
cargo test --locked --workspace --quiet
log "building release"
cargo build --locked --release --workspace

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
PKG="/tmp/flatline_${VERSION}_arm64"
rm -rf "$PKG"
install -D -m 755 /cache/target/release/flatline-home "$PKG/usr/bin/flatline-home"
install -D -m 755 /cache/target/release/flatline-session "$PKG/usr/bin/flatline-session"
install -D -m 755 /cache/target/release/flatline-helper "$PKG/usr/bin/flatline-helper"
install -D -m 644 packaging/flatline.service "$PKG/usr/lib/systemd/system/flatline.service"
install -D -m 644 packaging/flatline-helper.service "$PKG/usr/lib/systemd/system/flatline-helper.service"
# Plymouth theme (activated by pocketterm35/post-boot/post-boot.sh --splash, not by the package)
install -d "$PKG/usr/share/plymouth/themes/flatline"
install -m 644 packaging/plymouth/flatline/* "$PKG/usr/share/plymouth/themes/flatline/"
# Qt eglfs (Sono, Kine): the Pi 5 has two DRM cards and card0 is v3d (render only); point at vc4.
install -D -m 644 packaging/eglfs-kms.json "$PKG/usr/share/flatline/eglfs-kms.json"

# Runtime dependencies from the libraries the binaries really link, plus what is dlopen()ed
# (EGL/GLES for the femtovg renderer) and a font, which the Lite image may not have.
mkdir -p /tmp/shlibdeps/debian && cd /tmp/shlibdeps
printf 'Source: flatline\n\nPackage: flatline\nArchitecture: arm64\n' > debian/control
SHLIBS="$(dpkg-shlibdeps -O "$PKG/usr/bin/flatline-home" "$PKG/usr/bin/flatline-session" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"
cd /src
mkdir -p "$PKG/DEBIAN"
cat > "$PKG/DEBIAN/control" <<CONTROL
Package: flatline
Version: ${VERSION}
Architecture: arm64
Maintainer: flatline <noreply@localhost>
Depends: ${SHLIBS}, libegl1, libgles2, libgl1-mesa-dri, fonts-dejavu-core
Recommends: usbmuxd
Suggests: flatline-dogma-radio
Section: misc
Priority: optional
Description: Graphical home screen for the PocketTerm35 handheld
 Boots straight to a keyboard-driven home screen on KMS. The systemd unit is
 installed but not enabled; see the README before enabling it.
CONTROL
dpkg-deb --root-owner-group --build "$PKG" "/src/dist/flatline_${VERSION}_arm64.deb" >/dev/null
install -m 755 /cache/target/release/flatline-home /cache/target/release/flatline-session /cache/target/release/flatline-helper /src/dist/

log "binary: $(file -b /src/dist/flatline-home)"
log "version: $(/src/dist/flatline-home --version)"
log "depends: $(dpkg-deb -f "/src/dist/flatline_${VERSION}_arm64.deb" Depends)"
log "deb contents:"; dpkg-deb -c "/src/dist/flatline_${VERSION}_arm64.deb" | awk '{print "    " $1, $3, $6}'
# Failure path: in a container there is no display. The program must say so and exit non-zero.
log "failure path (no DRM device here):"
set +e
SLINT_BACKEND=linuxkms /src/dist/flatline-home --mock --self-test 2>&1 | sed 's/^/    /'
log "exit code without a display: ${PIPESTATUS[0]}"
