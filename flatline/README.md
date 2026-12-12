# flatline

Graphical home screen for the Waveshare PocketTerm35 (Raspberry Pi 5, 640x480 HDMI panel, built-in
USB keyboard). It appears at power-on, is fully usable with the keyboard alone, and will grow into the
place to configure the device and to launch a minimal desktop.

Status: phase 1 done and in daily use on the device. Home, Network (Wi-Fi, Ethernet, SSH), Display &
sound, System (time, keyboard, password, interfaces, boot), power, the app launcher (terminal, calculator,
clock, calendar, notes, monitor, music and video players) and a screen blanker. It draws on KMS at 640x480
through the GPU and works with the keyboard, the D-pad and game buttons, and the touch panel.
Files (home folder and USB drives, ext4/FAT/exFAT/NTFS/btrfs/XFS/HFS+/F2FS/UDF), a Disks app with read-only diagnostics (SMART health, read speed, filesystem check) and fan curve presets are in, plus Updates (check, review and install system updates; the upgrade runs as its own systemd unit, so it finishes even if the UI restarts) Services (start, stop, restart, enable at boot, with details and the journal) a System log (the journal by view: this boot, warnings, errors, kernel, the previous boot, one program; read-only) Bluetooth (search, pair, connect, forget; flatline is its own BlueZ pairing agent and the adapter is pairable only while a search runs; no Bluetooth audio yet), a Wi-Fi hotspot (Network › Hotspot: WPA2 on 2.4 GHz with a generated password; it takes the Wi-Fi off its network, and says so first) and Waveshare's two EEPROM fixes in System › Settings. The pink accent can be changed in Display & sound › Accent color (six choices, kept per user). A **Dogma** app is a client of a Dogma radio-scanner deck (its HTTP API), over the LAN or a tailnet: live status, a tuner dial with listening on the handheld, contacts and alert bulletins. Receive-only; the deck's control token is typed by the user and kept in `~/.config/flatline/dogma-ficha` (0600); the addresses go in `~/.config/flatline/dogma.conf` (`lan = …`, `tailnet = …`). That completes phase 2; next is phase 3 (a minimal Wayland desktop) and phase 3 (a minimal Wayland desktop).

## Screenshots

Rendered by `scripts/screenshots.sh` from the self-test, with mock data.

| | | |
|---|---|---|
| ![Home](docs/screenshots/home.png) | ![Apps](docs/screenshots/apps.png) | ![Network](docs/screenshots/network.png) |
| ![System settings](docs/screenshots/system-settings.png) | ![Monitor](docs/screenshots/monitor.png) | ![Clock](docs/screenshots/clock.png) |
| ![Files](docs/screenshots/files.png) | ![Files actions](docs/screenshots/files-menu.png) | ![Fan curve presets](docs/screenshots/system-fan.png) |
| ![Display and sound](docs/screenshots/display.png) | ![Calculator](docs/screenshots/calc.png) | ![Disks](docs/screenshots/disks.png) |
| ![Disk health (SMART)](docs/screenshots/disks-smart.png) | ![Filesystem check](docs/screenshots/disks-fsck.png) | ![Updates](docs/screenshots/updates.png) |
| ![Upgrade log](docs/screenshots/updates-done.png) | ![Services](docs/screenshots/services.png) | ![Service details](docs/screenshots/services-details.png) |
| ![System log](docs/screenshots/log.png) | ![Log views](docs/screenshots/log-filter.png) | ![Log entry](docs/screenshots/log-details.png) |
| ![Bluetooth](docs/screenshots/bluetooth.png) | ![Numeric comparison](docs/screenshots/bluetooth-confirm.png) | ![Keyboard passkey](docs/screenshots/bluetooth-passkey.png) |
| ![Hotspot](docs/screenshots/network-hotspot.png) | ![Hotspot warning](docs/screenshots/network-hotspot-confirm.png) | ![EEPROM fix](docs/screenshots/system-eeprom.png) |
| ![Accent color](docs/screenshots/display-accent.png) | ![Cyan accent](docs/screenshots/display-accent-cyan.png) | ![Dogma status](docs/screenshots/dogma.png) |
| ![Dogma dial](docs/screenshots/dogma-dial.png) | ![Typing a frequency](docs/screenshots/dogma-typing.png) | ![A bulletin, quoted](docs/screenshots/dogma-bulletin.png) |

## Layout

| Crate | What it is | State |
|---|---|---|
| `flatline-core` | Focus navigation, session exit codes, the `SystemBackend` trait (`LinuxBackend`, `MockBackend`) | unit-tested |
| `flatline-home` | The home screen, in [Slint](https://slint.dev). Runs in a window (winit) or straight on KMS (`linuxkms`) | phases 1–2, in daily use |
| `flatline-session` | Supervisor: runs home, starts the desktop when home asks, hands tty1 back otherwise | in use |
| `flatline-helper` | Root helper with a closed list of operations (settings, disk checks, apt, services, two EEPROM keys); protected units are refused by the helper itself | in use, unit-tested |
| `flatline-wm` | Minimal Wayland compositor | skeleton |

`packaging/flatline.service` runs the session on tty1 instead of the console login. The package installs
it but does **not** enable it.

## Build for the device

    scripts/build.sh --dry-run    # show the container command
    scripts/build.sh              # test, build, package

It builds inside an Apple container running Debian Trixie arm64 (image pinned by digest), the same
architecture and distribution as the device, so it is a native build. Rust comes from rustup at the version
in `rust-toolchain.toml`, because Trixie's rustc (1.85) is older than Slint needs (1.95). Output goes to
`dist/` (not versioned): `flatline_<version>_arm64.deb` and the two binaries. Caches live in `.cache/`.

## Develop on a desktop

    cargo test -p flatline-core
    cargo run -p flatline-home -- --mock
    cargo run -p flatline-home -- --mock --self-test --snapshot dist/home.png

`--self-test` opens the screen, sends Right and Down through the window, checks that focus lands on tile 5,
optionally saves what was rendered, and exits 0.

## Keys

Arrows move focus (it stops at the edges), Enter or Space opens, 1-6 opens a tile directly, Esc or Backspace
goes back, Ctrl+Q leaves to the console. Touch and pointer are shortcuts, never the only way.

The device's gamepad cluster sends plain keys (measured): the D-pad sends the arrow keys; `L R X Y A B` send
those letters, indistinguishable from the keyboard; `Select` is `KEY_SYSRQ` and `Start` is `KEY_PAUSE`.
Planned for phase 1: A opens, B goes back, X/Y secondary action, L/R previous/next section, Start power menu,
Select help; the letter buttons only act outside text fields.

## Display backend

`SLINT_BACKEND` picks it (`winit`, `linuxkms`, `linuxkms-software`, ...). Without it, a Linux session with
neither `WAYLAND_DISPLAY` nor `DISPLAY` uses `linuxkms`, which needs a logind seat on a VT: start it from
tty1 or through the unit, not from an SSH shell.

## Exit codes of flatline-home

| Code | Meaning for `flatline-session` |
|---|---|
| 0 | Leave to the console (the unit's `OnSuccess` starts `getty@tty1`) |
| 10 | Start `flatline-wm`, then return to home |
| other | Failure: the session exits with it, systemd restarts and, after 3 in a minute, starts `getty@tty1` |

## Try it on the device

    scp dist/flatline_0.0.1_arm64.deb pocketterm:
    ssh pocketterm 'sudo apt-get install -y ./flatline_0.0.1_arm64.deb'
    ssh pocketterm 'sudo systemctl start flatline'      # tty1 switches to the home screen
    ssh pocketterm 'sudo systemctl stop flatline; sudo systemctl start getty@tty1'   # back to the console

## License

Slint is used under GPL-3.0, so this project is GPL-3.0-only.
