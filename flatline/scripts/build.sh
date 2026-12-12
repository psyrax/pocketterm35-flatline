#!/bin/bash
# Build flatline for the PocketTerm35 (Raspberry Pi OS Trixie, arm64) inside an Apple container.
# The container is linux/arm64 Debian Trixie, the same architecture and distribution as the
# device, so this is a native build: no cross toolchain.
#
#   scripts/build.sh            build, test, package into dist/
#   scripts/build.sh --dry-run  show the container command and exit
#
# Output (not versioned): dist/flatline_<version>_arm64.deb and the binaries next to it.
# Caches (not versioned): .cache/{cargo,rustup,target} so a second run is incremental.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
# debian:trixie as of 2026-10-05, pinned by digest so the build does not drift.
IMAGE="${FLATLINE_BUILD_IMAGE:-docker.io/library/debian@sha256:913f6706df59a68922d1dd08f78c2476560a8d367897200a6005b00e5f67c2d5}"
LOCK="$REPO/.cache/build.lock"

die() { echo "[build] ERROR: $*" >&2; exit 1; }

DRY=0
for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY=1 ;;
        -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
        *) die "unknown option $arg (try --help)" ;;
    esac
done

# The Apple installer puts the CLI in /usr/local/bin, which some shells leave out of PATH.
PATH="$PATH:/usr/local/bin"
command -v container >/dev/null || die "the Apple 'container' CLI is not installed (expected /usr/local/bin/container)"
container system status >/dev/null 2>&1 || die "the container service is not running; start it with: container system start"

CMD=(container run --rm --cpus 8 --memory 8g
    -v "$REPO:/src"
    -v "$REPO/.cache/cargo:/cache/cargo"
    -v "$REPO/.cache/rustup:/cache/rustup"
    -v "$REPO/.cache/target:/cache/target"
    -e CARGO_HOME=/cache/cargo -e RUSTUP_HOME=/cache/rustup -e CARGO_TARGET_DIR=/cache/target
    "$IMAGE" /src/scripts/container-build.sh)

if [ $DRY -eq 1 ]; then
    echo "[build] would run: ${CMD[*]}"
    echo "[build] dry run: nothing built"
    exit 0
fi

mkdir -p "$REPO/.cache/cargo" "$REPO/.cache/rustup" "$REPO/.cache/target" "$REPO/dist"
if ! mkdir "$LOCK" 2>/dev/null; then
    die "another build is running (lock $LOCK). If none is, remove it: rmdir $LOCK"
fi
trap 'rmdir "$LOCK" 2>/dev/null || true' EXIT

"${CMD[@]}"
echo "[build] done:"
ls -l "$REPO/dist"
