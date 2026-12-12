#!/usr/bin/env bash
# Install the newest dist/flatline_*_arm64.deb on the device and (re)start the home screen.
#
#   scripts/deploy.sh [--dry-run] [--no-start] [host]     (host defaults to "pocketterm")
#
# Uses stop + start, never "systemctl restart": a restart fires OnSuccess=getty@tty1 while the
# new start is queued, and both end up running on tty1 (seen 2026-12-10).
set -euo pipefail
die() { echo "[deploy] ERROR: $*" >&2; exit 1; }

dry=0; start=1; host=pocketterm
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry=1 ;;
        --no-start) start=0 ;;
        -h|--help) sed -n 2,7p "$0"; exit 0 ;;
        -*) die "unknown option $arg (try --help)" ;;
        *) host=$arg ;;
    esac
done

cd "$(dirname "$0")/.."
deb=$(ls -t dist/flatline_*_arm64.deb 2>/dev/null | head -1)
[ -n "$deb" ] || die "no dist/flatline_*_arm64.deb: run scripts/build.sh first"
remote="/tmp/$(basename "$deb")"

steps="sudo dpkg -i $remote >/dev/null && sudo systemctl daemon-reload && sudo systemctl try-restart flatline-helper"
if [ "$start" = 1 ]; then
    steps="$steps && sudo systemctl stop flatline && sudo systemctl reset-failed flatline 2>/dev/null; sudo systemctl start flatline && sleep 3 && systemctl is-active flatline getty@tty1 || true"
fi
echo "[deploy] $deb -> $host:$remote"
echo "[deploy] then: $steps"
[ "$dry" = 1 ] && exit 0

ssh -o ConnectTimeout=5 "$host" true || die "cannot reach $host by SSH; is the device on and on Wi-Fi?"
scp -q "$deb" "$host:$remote"
ssh "$host" "$steps"
