"""Run circuitpy/code.py on CPython with fake CircuitPython modules.

    python3 -I tests/test_code.py        (from the repo root)
"""
import os, sys, types, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


class Pin:
    def __init__(self, name):
        self.name = name


class IO:
    def __init__(self, pin):
        self.pin, self.value, self.pull = pin, False, None

    def switch_to_input(self, pull=None):
        self.pull = pull

    def switch_to_output(self, value=False):
        self.value = value

    def deinit(self):
        pass


class PWM:
    def __init__(self, pin, frequency=0, duty_cycle=0):
        self.pin, self.duty_cycle = pin, duty_cycle


class KeyboardFake:
    LED_CAPS_LOCK = 2

    def __init__(self, devices):
        self.log = LOG
        self.caps = False

    def press(self, *codes):
        self.log.append(("kdown",) + codes)

    def release(self, *codes):
        self.log.append(("kup",) + codes)

    def release_all(self):
        self.log.append(("kall",))

    def led_on(self, code):
        return self.caps


class ConsumerFake:
    def __init__(self, devices):
        pass

    def press(self, code):
        LOG.append(("cdown", code))

    def release(self):
        LOG.append(("cup",))


class PadDevice:
    usage_page, usage = 0x01, 0x05

    def send_report(self, data, report_id=None):
        LOG.append(("pad", data[0] | data[1] << 8))


class Port:
    def __init__(self):
        self.connected, self.inbox, self.out = False, b"", []

    @property
    def in_waiting(self):
        return len(self.inbox)

    def read(self, n):
        data, self.inbox = self.inbox[:n], self.inbox[n:]
        return data

    def write(self, data):
        self.out.append(data.decode().strip())


LOG = []


def install_fakes():
    board = types.ModuleType("board")
    for i in range(29):
        setattr(board, "GP%d" % i, Pin("GP%d" % i))
    digitalio = types.ModuleType("digitalio")
    digitalio.DigitalInOut = IO
    digitalio.Pull = types.SimpleNamespace(UP="up", DOWN="down")
    pwmio = types.ModuleType("pwmio")
    pwmio.PWMOut = PWM
    supervisor = types.ModuleType("supervisor")
    supervisor.runtime = types.SimpleNamespace(usb_connected=True)
    usb_hid = types.ModuleType("usb_hid")
    usb_hid.devices = [PadDevice()]
    usb_cdc = types.ModuleType("usb_cdc")
    usb_cdc.data = Port()
    hid = types.ModuleType("hid")
    kc = types.ModuleType("hid.keycode")
    names = ("UP_ARROW LEFT_ARROW DOWN_ARROW RIGHT_ARROW ONE TWO THREE FOUR FIVE SIX SEVEN EIGHT NINE ZERO "
             "Q W E R T Y U I O P A S D F G H J K L BACKSPACE Z X C V B N M FORWARD_SLASH ENTER TAB CAPS_LOCK "
             "MINUS EQUALS SEMICOLON QUOTE COMMA PERIOD SHIFT CONTROL LEFT_ALT PRINT_SCREEN SPACE PAUSE "
             "RIGHT_ALT WINDOWS F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 ESCAPE GRAVE_ACCENT BACKSLASH "
             "LEFT_BRACKET RIGHT_BRACKET DELETE INSERT HOME END PAGE_UP PAGE_DOWN SCROLL_LOCK").split()
    kc.Keycode = types.SimpleNamespace(**{n: n for n in names})
    ccc = types.ModuleType("hid.consumer_control_code")
    ccc.ConsumerControlCode = types.SimpleNamespace(
        MUTE="MUTE", VOLUME_DECREMENT="VOLDOWN", VOLUME_INCREMENT="VOLUP", SCAN_PREVIOUS_TRACK="PREV",
        PLAY_PAUSE="PLAY", SCAN_NEXT_TRACK="NEXT")
    kbm = types.ModuleType("hid.keyboard")
    kbm.Keyboard = KeyboardFake
    ccm = types.ModuleType("hid.consumer_control")
    ccm.ConsumerControl = ConsumerFake
    micro = types.ModuleType("microcontroller")
    micro.cpu = types.SimpleNamespace(temperature=31.25)
    for m in (micro, board, digitalio, pwmio, supervisor, usb_hid, usb_cdc, hid, kc, ccc, kbm, ccm):
        sys.modules[m.__name__] = m


install_fakes()
sys.path.insert(0, os.path.join(ROOT, "circuitpy"))
import code as fw  # noqa: E402  (circuitpy/code.py, not the stdlib module: path inserted first)

assert hasattr(fw, "Board"), "imported the wrong 'code' module"


class FakeMatrix:
    def __init__(self):
        self.down = set()

    def read(self):
        return self.down


def find(layer, action):
    for r, row in enumerate(layer):
        for c, a in enumerate(row):
            if a == action:
                return (r, c)
    raise KeyError(action)


FN_POS = (6, 0)


class Rig:
    def __init__(self):
        LOG.clear()
        self.matrix = FakeMatrix()
        self.port = sys.modules["usb_cdc"].data = Port()
        self.hid = fw.Hid()
        self.amp, self.mute, self.bl = PWM("18"), IO("19"), PWM("20")
        self.screen, self.caps = IO("21"), IO("22")
        self.kb = fw.Board(self.matrix, self.hid, fw.Link(self.port), self.amp, self.mute, self.bl,
                           self.screen, self.caps)

    def hold(self, *positions):
        self.matrix.down = set(positions)
        self.kb.step()
        self.kb.step()  # debounce: two agreeing reads

    def release(self):
        self.hold()


class Tests(unittest.TestCase):
    def test_letters_press_and_release(self):
        rig = Rig()
        a = find(fw.BASE, fw.k("A"))
        rig.hold(a)
        rig.release()
        self.assertEqual(LOG, [("kdown", "A"), ("kup", "A")])

    def test_debounce_needs_two_reads(self):
        rig = Rig()
        rig.matrix.down = set([find(fw.BASE, fw.k("Q"))])
        rig.kb.step()
        self.assertEqual(LOG, [])
        rig.kb.step()
        self.assertEqual(LOG, [("kdown", "Q")])

    def test_fn_volume_is_consumer_press_release(self):
        rig = Rig()
        r = find(fw.BASE, fw.k("R"))
        rig.hold(FN_POS, r)
        self.assertIn(("cdown", "VOLUP"), LOG)
        rig.release()
        self.assertIn(("cup",), LOG)
        self.assertEqual(rig.amp.duty_cycle, fw.AMP_LEVEL, "the amplifier is not touched")
        self.assertFalse(rig.mute.value)

    def test_fn_mute_and_volume_down(self):
        rig = Rig()
        rig.hold(FN_POS, find(fw.BASE, fw.k("W")))
        rig.release()
        rig.hold(FN_POS, find(fw.BASE, fw.k("E")))
        self.assertEqual([e for e in LOG if e[0] == "cdown"], [("cdown", "MUTE"), ("cdown", "VOLDOWN")])

    def test_game_buttons_are_gamepad(self):
        rig = Rig()
        a = find(fw.BASE, fw.g(fw.PAD_A))
        start = find(fw.BASE, fw.g(fw.PAD_START))
        rig.hold(a)
        rig.hold(a, start)
        rig.hold(start)
        rig.release()
        pads = [e[1] for e in LOG if e[0] == "pad"]
        self.assertEqual(pads, [1, 1 | 1 << 11, 1 << 11, 0])
        self.assertFalse([e for e in LOG if e[0] == "kdown"], "no letters from game buttons")

    def test_game_buttons_with_fn_send_old_keys(self):
        rig = Rig()
        rig.hold(FN_POS, find(fw.BASE, fw.g(fw.PAD_R)))
        self.assertIn(("kdown", "R"), LOG)

    def test_release_uses_the_action_it_was_pressed_with(self):
        rig = Rig()
        one = find(fw.BASE, fw.k("ONE"))
        rig.hold(FN_POS, one)          # F1 down
        rig.hold(one)                  # Fn up first: still the same physical key
        rig.release()
        self.assertEqual([e for e in LOG if e[0] in ("kdown", "kup")], [("kdown", "F1"), ("kup", "F1")])

    def test_dpad_stays_arrows(self):
        rig = Rig()
        rig.hold(find(fw.BASE, fw.k("UP_ARROW")))
        self.assertEqual(LOG, [("kdown", "UP_ARROW")])

    def test_brightness_keys_report_on_link(self):
        rig = Rig()
        rig.port.connected = True
        rig.kb.step()
        self.assertIn("hello pocketterm-keyboard " + fw.VERSION, rig.port.out)
        self.assertEqual(rig.kb.level, 5, "starts at 5")
        minus = find(fw.BASE, fw.k("MINUS"))
        rig.hold(FN_POS, minus)
        self.assertEqual(rig.kb.level, 4)
        self.assertEqual(rig.bl.duty_cycle, fw.bl_duty(4))
        self.assertEqual(rig.port.out[-1], "bl 4")
        rig.release()
        rig.kb.set_level(10)
        rig.hold(FN_POS, find(fw.BASE, fw.k("EQUALS")))
        self.assertEqual(rig.kb.level, 10, "clamped at 10")

    def test_brightness_command(self):
        rig = Rig()
        rig.port.connected = True
        rig.port.inbox = b"bl 3\nbl 99\nbogus\n"
        rig.kb.step()
        self.assertEqual(rig.kb.level, 10)
        self.assertIn("bl 3", rig.port.out)
        self.assertIn("error bogus", rig.port.out)

    def test_temperature_command(self):
        rig = Rig()
        rig.port.connected = True
        rig.port.inbox = b"temp\n"
        rig.kb.step()
        self.assertIn("temp 31.2", rig.port.out)

    def test_host_screen_off_passes_keys_and_recovers_on_close(self):
        rig = Rig()
        rig.port.connected = True
        rig.port.inbox = b"screen off\n"
        rig.kb.step()
        self.assertTrue(rig.screen.value, "GP21 high = screen off")
        rig.hold(find(fw.BASE, fw.k("A")))
        self.assertIn(("kdown", "A"), LOG, "keys still reach Linux so flatline can wake")
        self.assertTrue(rig.screen.value)
        rig.port.connected = False
        rig.kb.step()
        self.assertFalse(rig.screen.value, "port closed: screen back on")

    def test_fn_c_screen_off_swallows_wake_key(self):
        rig = Rig()
        c_key = find(fw.BASE, fw.k("C"))
        rig.hold(FN_POS, c_key)
        self.assertTrue(rig.screen.value)
        rig.release()
        LOG.clear()
        a = find(fw.BASE, fw.k("A"))
        rig.hold(a)
        self.assertFalse(rig.screen.value, "any key wakes")
        rig.hold(a)
        rig.release()
        self.assertFalse([e for e in LOG if e[0] == "kdown"], "the waking key is swallowed")
        rig.hold(a)
        self.assertIn(("kdown", "A"), LOG, "next key works")

    def test_caps_led_follows_host(self):
        rig = Rig()
        rig.hold(find(fw.BASE, fw.k("A")))
        rig.hid.keyboard.caps = True
        rig.kb.step()
        self.assertTrue(rig.caps.value)

    def test_usb_gone_does_not_crash(self):
        rig = Rig()
        sys.modules["supervisor"].runtime.usb_connected = False
        try:
            rig.hold(find(fw.BASE, fw.k("A")))
            rig.release()
        finally:
            sys.modules["supervisor"].runtime.usb_connected = True
        self.assertEqual(LOG, [])

    def test_map_shapes(self):
        for layer in (fw.BASE, fw.FN_LAYER):
            self.assertEqual(len(layer), len(fw.ROW_PINS))
            for row in layer:
                self.assertEqual(len(row), len(fw.COL_PINS))


if __name__ == "__main__":
    unittest.main(verbosity=1)
