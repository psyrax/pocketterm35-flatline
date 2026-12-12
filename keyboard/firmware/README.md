# pocketterm-keyboard

Firmware for the Waveshare PocketTerm35 keyboard: an RP2040 (Raspberry Pi Pico) running Adafruit
CircuitPython 10.0.0-beta.0. It replaces the stock firmware Waveshare ships on the board (not included here).

`circuitpy/` mirrors the CIRCUITPY drive: `boot.py`, `code.py`, `lib/` (Adafruit HID and asyncio .mpy).

## Our firmware (on top of the original)



- Fn+W/E/R send HID mute / volume down / volume up, so Linux (pocketterm-keys + flatline) owns the
  volume. The amplifier (GP18 PWM, GP19 mute) stays at Waveshare's start level.
- A B X Y L R Select Start are a HID gamepad (report 4): BTN_SOUTH, EAST, NORTH, WEST, TL, TR,
  SELECT, START. The d-pad stays arrow keys (the only arrows on the keyboard). With Fn the game
  buttons send their old keys.
- Media and volume keys press and release for real (holding repeats).
- Debounce without sleeping: two agreeing scans, 10 ms apart.
- Caps Lock LED follows the host.
- Data serial port (second /dev/ttyACM*): the board reports `bl <1-10>` and `screen on|off`, and takes
  `get`, `bl <n>`, `screen on|off`. A screen turned off by Linux comes back on if the port closes.
- Fn held at reset shows CIRCUITPY for updates.

## Update the board

1. Hold Fn and press RESET on the board (first time, with the original boot.py: RESET twice quickly).
2. `./deploy.sh --dry-run`, then `./deploy.sh`.
3. Press RESET once.

Back to the original: same steps with `./deploy.sh --restore`.

Tests (CPython with fake CircuitPython modules): `python3 tests/test_code.py`.
