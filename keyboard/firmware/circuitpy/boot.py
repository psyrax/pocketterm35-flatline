# PocketTerm35 keyboard: USB setup. Runs once at board reset, before code.py.
import time

import board
import digitalio
import storage
import usb_cdc
import usb_hid

# Gamepad: report ID 4, 16 buttons, 2 bytes. Linux maps button n to BTN_GAMEPAD + n - 1
# (1 = BTN_SOUTH, 2 = BTN_EAST, 4 = BTN_NORTH, 5 = BTN_WEST, 7 = BTN_TL, 8 = BTN_TR,
# 11 = BTN_SELECT, 12 = BTN_START).
GAMEPAD_DESCRIPTOR = bytes((
    0x05, 0x01,  # Usage Page (Generic Desktop)
    0x09, 0x05,  # Usage (Game Pad)
    0xA1, 0x01,  # Collection (Application)
    0x85, 0x04,  #   Report ID (4)
    0x05, 0x09,  #   Usage Page (Button)
    0x19, 0x01,  #   Usage Minimum (1)
    0x29, 0x10,  #   Usage Maximum (16)
    0x15, 0x00,  #   Logical Minimum (0)
    0x25, 0x01,  #   Logical Maximum (1)
    0x75, 0x01,  #   Report Size (1)
    0x95, 0x10,  #   Report Count (16)
    0x81, 0x02,  #   Input (Data, Variable, Absolute)
    0xC0,        # End Collection
))

gamepad = usb_hid.Device(
    report_descriptor=GAMEPAD_DESCRIPTOR,
    usage_page=0x01,
    usage=0x05,
    report_ids=(4,),
    in_report_lengths=(2,),
    out_report_lengths=(0,),
)
usb_hid.enable((usb_hid.Device.KEYBOARD, usb_hid.Device.MOUSE, usb_hid.Device.CONSUMER_CONTROL, gamepad))

# Second serial port, data only: brightness and screen state to and from Linux. The REPL console stays.
usb_cdc.enable(console=True, data=True)

# Fn held at reset (bottom-left key: column GP0, row GP15) shows the CIRCUITPY drive so the firmware
# can be updated. Otherwise it stays hidden, as Waveshare shipped it.
col = digitalio.DigitalInOut(board.GP0)
col.switch_to_output(value=True)
row = digitalio.DigitalInOut(board.GP15)
row.switch_to_input(pull=digitalio.Pull.DOWN)
time.sleep(0.01)
fn_held = row.value
row.deinit()
col.deinit()

if fn_held:
    print("Fn held: CIRCUITPY visible")
else:
    storage.disable_usb_drive()
