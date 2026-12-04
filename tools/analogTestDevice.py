#!/usr/bin/env python3
"""Fake analog device for testing Rubix's analog bindings without the addon.

Creates a uinput device with ABS axes (no keys, so libinput ignores it, like a
real analog addon) and ramps the chosen axes up and down so `Press@N` /
`Release@N` bindings fire. Needs python-evdev (`pacman -S python-evdev`) and
write access to /dev/uinput (the `input` group).

Setup, once: copy tools/analogTestProfile.toml to ~/.config/rubix/devices/ and
bind something in a keybinds table, e.g.
    [keybinds]
    "1:Press@30" = { Spawn = "notify-send press30" }
    "1:Press@70" = { Spawn = "notify-send press70" }
    "1:Release@30" = { Spawn = "notify-send release30" }

Run, and watch the actions fire (`rubix` log: "analog: opened"):
    tools/analogTestDevice.py --axes 0 --cycles 3
"""
import argparse
import sys
import time

try:
    import evdev
    from evdev import AbsInfo, ecodes
except ImportError:
    sys.exit("python-evdev is not installed (pacman -S python-evdev)")

VENDOR = 0x1209
PRODUCT = 0x7A11
AXIS_MAX = 255


def parseArgs():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--axes", default="0", help="comma-separated ABS codes to create and ramp (default 0 = ABS_X)")
    parser.add_argument("--cycles", type=int, default=3, help="up/down ramps per axis; 0 = until interrupted")
    parser.add_argument("--rampSeconds", type=float, default=1.5, help="seconds for one full travel, up or down")
    parser.add_argument("--hold", type=float, default=0.5, help="seconds held at the bottom and the top")
    parser.add_argument("--jitter", action="store_true", help="wobble +-3 around 30%% on the way up, to show hysteresis")
    parser.add_argument("--waitSeconds", type=float, default=2.0, help="seconds to wait after creating the device so Rubix can open it")
    return parser.parse_args()


def ramp(device, axes, fromValue, toValue, seconds):
    steps = max(int(seconds * 100), 1)
    for i in range(steps + 1):
        value = round(fromValue + (toValue - fromValue) * i / steps)
        for axis in axes:
            device.write(ecodes.EV_ABS, axis, value)
        device.syn()
        time.sleep(seconds / steps)


def wobble(device, axes, centerPercent):
    center = AXIS_MAX * centerPercent // 100
    for offset in (3, -3, 3, -3, 0):
        for axis in axes:
            device.write(ecodes.EV_ABS, axis, center + offset)
        device.syn()
        time.sleep(0.05)


def main():
    args = parseArgs()
    axes = [int(a) for a in args.axes.split(",")]
    caps = {ecodes.EV_ABS: [(axis, AbsInfo(0, 0, AXIS_MAX, 0, 0, 0)) for axis in axes]}
    device = evdev.UInput(caps, name="Rubix Analog Test", vendor=VENDOR, product=PRODUCT, version=1)
    print(f"created {device.device.path} ({VENDOR:04x}:{PRODUCT:04x}), axes {axes}")
    time.sleep(args.waitSeconds)
    cycle = 0
    try:
        while args.cycles == 0 or cycle < args.cycles:
            cycle += 1
            print(f"cycle {cycle}: down to up")
            if args.jitter:
                knee = AXIS_MAX * 30 // 100
                ramp(device, axes, 0, knee, args.rampSeconds * 0.3)
                wobble(device, axes, 30)
                ramp(device, axes, knee, AXIS_MAX, args.rampSeconds * 0.7)
            else:
                ramp(device, axes, 0, AXIS_MAX, args.rampSeconds)
            time.sleep(args.hold)
            print(f"cycle {cycle}: up to down")
            ramp(device, axes, AXIS_MAX, 0, args.rampSeconds)
            time.sleep(args.hold)
    except KeyboardInterrupt:
        pass
    finally:
        device.close()


if __name__ == "__main__":
    main()
