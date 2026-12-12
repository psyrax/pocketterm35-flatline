# PocketTerm35 software

Software for the [Waveshare PocketTerm35](https://docs.waveshare.com/PocketTerm35), a handheld with a
Raspberry Pi 5, a 3.5" 640x480 HDMI panel, a GT911 touch panel and a built-in keyboard driven by an RP2040.
Written for Raspberry Pi OS Lite (Debian Trixie, arm64).

| | | |
|---|---|---|
| ![flatline home screen](flatline/docs/screenshots/home.png) | ![Apps](flatline/docs/screenshots/apps.png) | ![Network](flatline/docs/screenshots/network.png) |
| ![System settings](flatline/docs/screenshots/system-settings.png) | ![Monitor](flatline/docs/screenshots/monitor.png) | ![Clock](flatline/docs/screenshots/clock.png) |

*flatline at the panel's native 640x480 (rendered with mock data; more in `flatline/README.md`).*

| Folder | What it is |
|---|---|
| `flatline/` | A graphical home screen on KMS (Rust + [Slint](https://slint.dev)): settings, Wi-Fi, apps, launcher. Fully usable with the keyboard and the game buttons. |
| `keyboard/firmware/` | Replacement CircuitPython firmware for the keyboard's RP2040: HID volume keys, the game buttons as a real gamepad, a data serial port for brightness, screen power and temperature. |
| `keyboard/pocketterm-keys/` | Linux daemon for the keyboard: volume keys on an ALSA softvol, brightness kept across reboots, a FIFO to turn the screen off. |

Each folder has its own README.

## Things worth knowing about the device

- The panel is HDMI (`HDMI-A-1`) and the speaker plays through the same HDMI link, which has no mixer:
  volume needs an ALSA `softvol`.
- On the Pi 5 `/dev/dri/card0` is `v3d` (render only); the display is the `vc4` card.
- The keyboard reaches the Pi over USB OTG: it needs `dtoverlay=dwc2,dr_mode=host`.
- Backlight, screen power and the speaker amplifier are driven by the RP2040, not by Linux
  (`/sys/class/backlight` is empty). The stock firmware starts at full brightness, which heats the case;
  this firmware starts at 5 of 10.
- The battery is invisible to Linux.

## License

GPL-3.0 (see `LICENSE`). Bundled fonts are under the SIL Open Font License (`flatline/crates/flatline-home/ui/fonts/`).
The keyboard firmware runs on Adafruit CircuitPython and needs the Adafruit HID library (MIT), not included here.
Not affiliated with Waveshare.
