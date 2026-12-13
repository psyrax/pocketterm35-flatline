#!/usr/bin/env bash
# Regenerate docs/screenshots/*.png from the self-test with mock data (no device needed).
#
#   scripts/screenshots.sh [--dry-run]
#
# The self-test renders every screen at 640x480 with the software renderer; this keeps the
# ones shown in the README. Mock data only: no real network names, addresses or accounts.
set -euo pipefail
die() { echo "[screenshots] ERROR: $*" >&2; exit 1; }
[ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ] && { sed -n 2,7p "$0"; exit 0; }
cd "$(dirname "$0")/.."
keep="home apps network files files-menu system-settings system-fan display monitor clock calc disks disks-smart disks-fsck updates updates-done services services-details log log-details log-filter apps-scrolled bluetooth bluetooth-confirm bluetooth-passkey network-hotspot network-hotspot-confirm network-hotspot-uplink system-eeprom display-accent display-accent-cyan dogma dogma-dial dogma-typing dogma-bulletin dogma-source dogma-own-radio"
if [ "${1:-}" = "--dry-run" ]; then echo "[screenshots] would render and keep: $keep"; exit 0; fi
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
cargo run -q -p flatline-home -- --mock --self-test --snapshot "$tmp/home.png" >/dev/null \
    || die "the self-test failed; run: cargo run -p flatline-home -- --mock --self-test"
mkdir -p docs/screenshots
for name in $keep; do
    src="$tmp/home-$name.png"; [ "$name" = home ] && src="$tmp/home.png"
    [ -f "$src" ] || die "the self-test did not save $src"
    cp "$src" "docs/screenshots/$name.png"
done
echo "[screenshots] $(echo $keep | wc -w | tr -d ' ') images in docs/screenshots/"
