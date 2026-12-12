# PocketTerm35 keyboard firmware (CircuitPython 10, Raspberry Pi Pico).
# Rewritten from Waveshare's original (git tag waveshare-original in this repo).
#
#
# Changes from the original:
# - Fn+W/E/R send HID mute / volume down / volume up to Linux instead of driving the amplifier;
#   the amplifier stays at its factory level (AMP_LEVEL).
# - A B X Y L R Select Start are a HID gamepad (report 4); with Fn they send their old keys.
# - Media and volume keys are real press/release, so holding repeats.
# - Debounce: a key counts once two scans in a row agree; no sleep per pressed key.
# - A key is released with the action it was pressed with, even if Fn changed in between.
# - Caps Lock LED (GP22) follows the host's LED state.
# - Data serial port (usb_cdc.data): reports "bl <1-10>" and "screen on|off"; accepts "get",
#   "bl <n>", "screen on|off", "temp" (answers "temp <C>", the RP2040's own sensor).
#   Screen off asked by Linux turns back on if the port closes.
import time

import board
import digitalio
import microcontroller
import pwmio
import supervisor
import usb_cdc
import usb_hid

from hid.consumer_control import ConsumerControl
from hid.consumer_control_code import ConsumerControlCode as CC
from hid.keyboard import Keyboard
from hid.keycode import Keycode as K

VERSION = "1.2"

SCAN_INTERVAL = 0.01
AMP_LEVEL = 32700            # amplifier PWM (GP18), Waveshare's start value; volume is Linux's now
BL_LEVELS = 10               # brightness levels 1..10; 10 = Waveshare's start value (PWM 5000)
BL_DEFAULT = 5             # start level; the user chose 5 (2026-12-12): 10 heats the board


def bl_duty(level):
    """Backlight PWM for a level. The backlight goes through an inverter: lower duty = brighter."""
    return 5000 + (BL_LEVELS - level) * 6000


# ---- key map --------------------------------------------------------------------------------------
# Actions: ("k", keycode, ...) keyboard keys pressed together; ("c", code) consumer control;
# ("g", n) gamepad button n; ("f", name) firmware function; FN the layer key; None nothing.
FN = ("fn",)


def k(*codes):
    return ("k",) + codes


def g(n):
    return ("g", n)


def c(code):
    return ("c", code)


def f(name):
    return ("f", name)


# Gamepad buttons (HID button numbers; see boot.py for the Linux codes).
PAD_A, PAD_B, PAD_X, PAD_Y, PAD_L, PAD_R, PAD_SELECT, PAD_START = 1, 2, 4, 5, 7, 8, 11, 12

ROW_PINS = (board.GP16, board.GP10, board.GP11, board.GP12, board.GP13, board.GP14, board.GP15)
COL_PINS = (board.GP0, board.GP1, board.GP2, board.GP3, board.GP4,
            board.GP5, board.GP6, board.GP7, board.GP8, board.GP9)

BASE = (
    (k(K.UP_ARROW), k(K.LEFT_ARROW), k(K.DOWN_ARROW), k(K.RIGHT_ARROW),
     g(PAD_L), g(PAD_R), g(PAD_X), g(PAD_Y), g(PAD_B), g(PAD_A)),
    (k(K.ONE), k(K.TWO), k(K.THREE), k(K.FOUR), k(K.FIVE),
     k(K.SIX), k(K.SEVEN), k(K.EIGHT), k(K.NINE), k(K.ZERO)),
    (k(K.Q), k(K.W), k(K.E), k(K.R), k(K.T), k(K.Y), k(K.U), k(K.I), k(K.O), k(K.P)),
    (k(K.A), k(K.S), k(K.D), k(K.F), k(K.G), k(K.H), k(K.J), k(K.K), k(K.L), k(K.BACKSPACE)),
    (k(K.Z), k(K.X), k(K.C), k(K.V), k(K.B), k(K.N), k(K.M), k(K.FORWARD_SLASH), k(K.ENTER), None),
    (k(K.TAB), f("caps"), k(K.MINUS), k(K.EQUALS), k(K.SEMICOLON), k(K.QUOTE),
     k(K.COMMA), k(K.PERIOD), k(K.SHIFT), None),
    (FN, k(K.CONTROL), k(K.LEFT_ALT), g(PAD_SELECT), k(K.SPACE), g(PAD_START),
     k(K.RIGHT_ALT), k(K.WINDOWS), FN, None),
)

FN_LAYER = (
    (k(K.UP_ARROW), k(K.LEFT_ARROW), k(K.DOWN_ARROW), k(K.RIGHT_ARROW),
     k(K.L), k(K.R), k(K.X), k(K.Y), k(K.B), k(K.A)),
    (k(K.F1), k(K.F2), k(K.F3), k(K.F4), k(K.F5), k(K.F6), k(K.F7), k(K.F8), k(K.F9), k(K.F10)),
    (k(K.ESCAPE), c(CC.MUTE), c(CC.VOLUME_DECREMENT), c(CC.VOLUME_INCREMENT),
     c(CC.SCAN_PREVIOUS_TRACK), c(CC.PLAY_PAUSE), c(CC.SCAN_NEXT_TRACK),
     k(K.WINDOWS, K.L), k(K.F11), k(K.F12)),
    (k(K.GRAVE_ACCENT), k(K.SHIFT, K.GRAVE_ACCENT), k(K.BACKSLASH), k(K.SHIFT, K.BACKSLASH),
     k(K.SHIFT, K.LEFT_BRACKET), k(K.SHIFT, K.RIGHT_BRACKET), k(K.LEFT_BRACKET), k(K.RIGHT_BRACKET),
     k(K.L), k(K.DELETE)),
    (k(K.INSERT), k(K.HOME), f("screen_toggle"), k(K.END), k(K.PAGE_UP), k(K.PAGE_DOWN),
     k(K.SCROLL_LOCK), k(K.FORWARD_SLASH), k(K.ENTER), None),
    (k(K.TAB), f("caps"), f("bl_down"), f("bl_up"), k(K.SEMICOLON), k(K.QUOTE),
     k(K.COMMA), k(K.PERIOD), k(K.SHIFT), None),
    (FN, k(K.CONTROL), k(K.LEFT_ALT), k(K.PRINT_SCREEN), k(K.SPACE), k(K.PAUSE),
     k(K.RIGHT_ALT), k(K.WINDOWS), FN, None),
)


# ---- hardware ---------------------------------------------------------------------------------------
class Matrix:
    """Columns are driven high one at a time; rows read with pull-downs."""

    def __init__(self, rows, cols):
        self.rows = []
        for pin in rows:
            io = digitalio.DigitalInOut(pin)
            io.switch_to_input(pull=digitalio.Pull.DOWN)
            self.rows.append(io)
        self.cols = []
        for pin in cols:
            io = digitalio.DigitalInOut(pin)
            io.switch_to_output(value=False)
            self.cols.append(io)

    def read(self):
        down = set()
        for ci, col in enumerate(self.cols):
            col.value = True
            for ri, row in enumerate(self.rows):
                if row.value:
                    down.add((ri, ci))
            col.value = False
        return down


class Debouncer:
    """A set of keys counts once two reads in a row agree."""

    def __init__(self):
        self.last = set()
        self.stable = set()

    def update(self, raw):
        if raw == self.last:
            self.stable = raw
        self.last = raw
        return self.stable


def output_pin(pin, value):
    io = digitalio.DigitalInOut(pin)
    io.switch_to_output(value=value)
    return io


# ---- HID output -------------------------------------------------------------------------------------
class Hid:
    """Keyboard, consumer control and gamepad. Sending fails quietly while USB is not there."""

    def __init__(self):
        self.keyboard = None
        self.consumer = None
        self.pad_device = None
        self.pad_buttons = 0

    def ready(self):
        if not supervisor.runtime.usb_connected:
            self.keyboard = None
            return False
        if self.keyboard is None:
            try:
                self.keyboard = Keyboard(usb_hid.devices)
                self.consumer = ConsumerControl(usb_hid.devices)
                self.pad_device = None
                for dev in usb_hid.devices:
                    if dev.usage_page == 0x01 and dev.usage == 0x05:
                        self.pad_device = dev
            except Exception as e:  # USB not configured yet
                print("hid not ready:", e)
                self.keyboard = None
                return False
        return True

    def press(self, action):
        if not self.ready():
            return
        try:
            kind = action[0]
            if kind == "k":
                self.keyboard.press(*action[1:])
            elif kind == "c":
                self.consumer.press(action[1])
            elif kind == "g":
                self.pad_buttons |= 1 << (action[1] - 1)
                self._send_pad()
        except OSError as e:
            print("send failed:", e)

    def release(self, action):
        if not self.ready():
            return
        try:
            kind = action[0]
            if kind == "k":
                self.keyboard.release(*action[1:])
            elif kind == "c":
                self.consumer.release()
            elif kind == "g":
                self.pad_buttons &= ~(1 << (action[1] - 1))
                self._send_pad()
        except OSError as e:
            print("send failed:", e)

    def release_all(self):
        self.pad_buttons = 0
        if not self.ready():
            return
        try:
            self.keyboard.release_all()
            self.consumer.release()
            self._send_pad()
        except OSError as e:
            print("send failed:", e)

    def caps_led(self):
        """The host's Caps Lock state, or None when unknown."""
        if self.keyboard is None:
            return None
        try:
            return self.keyboard.led_on(Keyboard.LED_CAPS_LOCK)
        except Exception:
            return None

    def _send_pad(self):
        if self.pad_device is not None:
            self.pad_device.send_report(bytes((self.pad_buttons & 0xFF, self.pad_buttons >> 8)), 4)


# ---- data serial port -------------------------------------------------------------------------------
class Link:
    """Line protocol on usb_cdc.data. Absent (None) when boot.py did not enable it."""

    def __init__(self, port):
        self.port = port
        self.buf = b""
        self.was_connected = False

    def connected(self):
        return self.port is not None and self.port.connected

    def send(self, line):
        if self.connected():
            try:
                self.port.write((line + "\n").encode())
            except OSError:
                pass

    def poll(self):
        """Returns (just_connected, just_disconnected, lines)."""
        now = self.connected()
        opened = now and not self.was_connected
        closed = self.was_connected and not now
        self.was_connected = now
        lines = []
        if now and self.port.in_waiting:
            self.buf += self.port.read(self.port.in_waiting)
            while b"\n" in self.buf:
                line, self.buf = self.buf.split(b"\n", 1)
                try:
                    lines.append(line.decode().strip())
                except UnicodeError:
                    lines.append("?")
            if len(self.buf) > 128:  # junk without newlines
                self.buf = b""
        if closed:
            self.buf = b""
        return opened, closed, lines


# ---- the keyboard -----------------------------------------------------------------------------------
class Board:
    def __init__(self, matrix, hid, link, amp, mute, backlight, screen, caps_led):
        self.matrix = matrix
        self.debounce = Debouncer()
        self.hid = hid
        self.link = link
        self.backlight = backlight
        self.screen_pin = screen
        self.caps_pin = caps_led
        amp.duty_cycle = AMP_LEVEL
        mute.value = False
        self.level = BL_DEFAULT
        self.backlight.duty_cycle = bl_duty(self.level)
        # screen: "on", "off_local" (Fn+C: any key wakes, and is swallowed), "off_host" (Linux asked)
        self.screen = "on"
        self.pressed = {}            # (row, col) -> action it was pressed with
        self.swallow = False         # after a local wake: ignore keys until all are up
        self.caps_local = False

    # -- state changes, each reported on the link --
    def set_level(self, level):
        level = max(1, min(BL_LEVELS, level))
        self.level = level
        self.backlight.duty_cycle = bl_duty(level)
        self.link.send("bl %d" % level)

    def set_screen(self, state):
        self.screen = state
        self.screen_pin.value = state != "on"
        self.link.send("screen " + ("on" if state == "on" else "off"))

    def hello(self):
        self.link.send("hello pocketterm-keyboard " + VERSION)
        self.link.send("bl %d" % self.level)
        self.link.send("screen " + ("on" if self.screen == "on" else "off"))

    def command(self, line):
        parts = line.split()
        if not parts:
            return
        if parts[0] == "get":
            self.hello()
        elif parts[0] == "temp":
            try:
                self.link.send("temp %.1f" % microcontroller.cpu.temperature)
            except Exception as e:
                self.link.send("error temp " + str(e)[:30])
        elif parts[0] == "bl" and len(parts) == 2 and parts[1].isdigit():
            self.set_level(int(parts[1]))
        elif parts[0] == "screen" and len(parts) == 2 and parts[1] in ("on", "off"):
            if parts[1] == "off" and self.screen == "on":
                self.set_screen("off_host")
            elif parts[1] == "on" and self.screen != "on":
                self.set_screen("on")
            else:
                self.link.send("screen " + parts[1])
        else:
            self.link.send("error " + line[:40])

    def function(self, name):
        if name == "bl_up":
            self.set_level(self.level + 1)
        elif name == "bl_down":
            self.set_level(self.level - 1)
        elif name == "screen_toggle":
            if self.screen == "on":
                self.set_screen("off_local")
                self.hid.release_all()
                self.pressed = {}
                self.swallow = True   # the Fn+C keys themselves
            else:
                self.set_screen("on")
                self.swallow = True
        elif name == "caps":
            self.hid.press(k(K.CAPS_LOCK))
            self.hid.release(k(K.CAPS_LOCK))
            self.caps_local = not self.caps_local

    # -- one loop pass --
    def step(self):
        opened, closed, lines = self.link.poll()
        if opened:
            self.hello()
        if closed and self.screen == "off_host":
            self.set_screen("on")    # nobody left to turn it back on
        for line in lines:
            self.command(line)

        keys = self.debounce.update(self.matrix.read())

        if self.swallow:
            if not keys:
                self.swallow = False
            return
        if self.screen == "off_local":
            if keys:
                self.set_screen("on")
                self.swallow = True
            return

        for pos in list(self.pressed):
            if pos not in keys:
                action = self.pressed.pop(pos)
                if action[0] != "f":
                    self.hid.release(action)

        fn = any(BASE[r][cc] is FN for r, cc in keys)
        layer = FN_LAYER if fn else BASE
        for pos in sorted(keys):
            if pos in self.pressed:
                continue
            action = layer[pos[0]][pos[1]]
            if action is None or action is FN:
                continue
            self.pressed[pos] = action
            if action[0] == "f":
                self.function(action[1])
                if self.swallow:
                    return
            else:
                self.hid.press(action)

        led = self.hid.caps_led()
        self.caps_pin.value = self.caps_local if led is None else led


def main():
    matrix = Matrix(ROW_PINS, COL_PINS)
    amp = pwmio.PWMOut(board.GP18, frequency=5000, duty_cycle=AMP_LEVEL)
    mute = output_pin(board.GP19, False)
    backlight = pwmio.PWMOut(board.GP20, frequency=5000, duty_cycle=bl_duty(BL_DEFAULT))
    screen = output_pin(board.GP21, False)
    caps = output_pin(board.GP22, False)
    kb = Board(matrix, Hid(), Link(usb_cdc.data), amp, mute, backlight, screen, caps)
    print("pocketterm-keyboard", VERSION, "ready")
    while True:
        try:
            kb.step()
        except Exception as e:  # keep the keyboard alive whatever happens in one pass
            print("step error:", e)
            kb.hid.release_all()
            kb.pressed = {}
        time.sleep(SCAN_INTERVAL)


if __name__ == "__main__":
    main()
