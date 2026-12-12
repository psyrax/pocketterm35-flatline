#!/usr/bin/env bash
# Copy boot.py and code.py to the PocketTerm35 keyboard, through the Pi.
#
#   ./deploy.sh [--dry-run] [--restore] [host]      (host defaults to "pocketterm")
#
# The board must show its CIRCUITPY drive first: hold Fn and press RESET on the board
# (or RESET twice quickly for CircuitPython safe mode). After the copy, press RESET once.
# --restore puts back the stock files from a git tag waveshare-original (not included).
#
# Guards: writes only to a drive labelled CIRCUITPY whose boot_out.txt names a Raspberry Pi Pico
# and, if KEYBOARD_UID is set (environment or a git-ignored deploy.local file), that board's UID;
# refuses when the RPI-RP2 bootloader drive is present (a file copied there replaces the
# firmware). Never flashes CircuitPython.
set -euo pipefail
die() { echo "[deploy] ERROR: $*" >&2; exit 1; }

dry=0; restore=0; host=pocketterm
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry=1 ;;
        --restore) restore=1 ;;
        -h|--help) sed -n 2,13p "$0"; exit 0 ;;
        -*) die "unknown option $arg (try --help)" ;;
        *) host=$arg ;;
    esac
done
cd "$(dirname "$0")"
[ -z "${KEYBOARD_UID:-}" ] && [ -f deploy.local ] && . ./deploy.local
uid=${KEYBOARD_UID:-}
case "$uid" in *[!0-9A-Fa-f]*) die "KEYBOARD_UID must be hex, as in boot_out.txt" ;; esac

stage=$(mktemp -d); trap 'rm -rf "$stage"' EXIT
if [ $restore = 1 ]; then
    git show waveshare-original:circuitpy/boot.py > "$stage/boot.py"
    git show waveshare-original:circuitpy/code.py > "$stage/code.py"
    echo "[deploy] restoring Waveshare's original boot.py and code.py"
else
    python3 -I tests/test_code.py >/dev/null 2>&1 || die "tests fail: python3 tests/test_code.py"
    cp circuitpy/boot.py circuitpy/code.py "$stage/"
fi

remote=/tmp/pocketterm-keyboard
ssh "$host" "rm -rf $remote && mkdir -p $remote"
scp -q "$stage/boot.py" "$stage/code.py" "$host:$remote/"

ssh "$host" "sudo DRY=$dry REMOTE=$remote UID_WANTED=$uid bash -s" <<'REMOTE'
set -euo pipefail
die() { echo "[deploy] ERROR: $*" >&2; exit 1; }
if lsblk -no LABEL | grep -qx RPI-RP2; then
    die "the RP2040 is in its UF2 bootloader (RPI-RP2). Press RESET once (without BOOT) and retry."
fi
dev=$(lsblk -rno NAME,LABEL | awk '$2=="CIRCUITPY"{print "/dev/"$1; exit}')
[ -n "$dev" ] || die "no CIRCUITPY drive: hold Fn and press RESET on the board (or RESET twice), then retry."
mnt=/mnt/circuitpy; mkdir -p $mnt
mountpoint -q $mnt && umount $mnt
mount -o ro "$dev" $mnt
grep -q "Board ID:raspberry_pi_pico" $mnt/boot_out.txt && { [ -z "$UID_WANTED" ] || grep -qi "UID:$UID_WANTED" $mnt/boot_out.txt; } \
    || { umount $mnt; die "boot_out.txt on $dev is not this keyboard's Pico; not writing."; }
changed=""
for f in boot.py code.py; do
    cmp -s "$REMOTE/$f" "$mnt/$f" || changed="$changed $f"
done
umount $mnt
if [ -z "$changed" ]; then echo "[deploy] board already has these files"; exit 0; fi
if [ "$DRY" = 1 ]; then echo "[deploy] (dry-run) would write:$changed to $dev"; exit 0; fi
mount -o rw "$dev" $mnt
for f in $changed; do cp "$REMOTE/$f" "$mnt/$f.new" && mv "$mnt/$f.new" "$mnt/$f"; done
sync; umount $mnt
echo "[deploy] wrote:$changed to $dev. Press RESET on the board once."
REMOTE
