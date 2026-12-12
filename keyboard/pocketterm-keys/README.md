# pocketterm-keys

Root daemon for the PocketTerm35 keyboard (see `../firmware`). Needs Python 3 and `alsa-utils`.

- Volume keys (HID mute / volume down / volume up) drive the ALSA softvol control `Master`; the state
  is in `/run/pocketterm-keys/volume`.
- Talks to the keyboard firmware on its data serial port: brightness reports go to
  `/run/pocketterm-keys/brightness` and are saved in `/var/lib/pocketterm-keys/brightness`, which is
  restored whenever the board (re)connects; the board temperature is polled every 30 s
  (`/run/pocketterm-keys/keyboard-temp`).
- Writing `off` or `on` to the FIFO `/run/pocketterm-keys/screen` (group `input`) turns the screen off
  or on through the board.

Install:

    sudo install -m 755 pocketterm-keys /usr/local/sbin/
    sudo install -m 644 pocketterm-keys.service /etc/systemd/system/
    sudo systemctl enable --now pocketterm-keys
