#!/usr/bin/env python3
"""Switch a Razer Tartarus Pro into driver (analog) mode, print analog
reports for a while, then restore its original device mode.

Usage: tartarusAnalogProbe.py CONTROL_HIDRAW REPORT_HIDRAW SECONDS
"""
import fcntl
import os
import select
import sys
import time

CONTROL, REPORTS, SECONDS = sys.argv[1], sys.argv[2], float(sys.argv[3])
STATUS = {0x00: "new", 0x01: "busy", 0x02: "ok", 0x03: "fail", 0x04: "timeout", 0x05: "unsupported"}


def ioc(nr, size):
    return (3 << 30) | (size << 16) | (ord("H") << 8) | nr


def packet(txn, cls, cmd, args):
    body = bytearray(90)
    body[1] = txn
    body[5] = len(args)
    body[6] = cls
    body[7] = cmd
    body[8:8 + len(args)] = bytes(args)
    crc = 0
    for b in body[2:88]:
        crc ^= b
    body[88] = crc
    return body


def transact(fd, txn, cls, cmd, args):
    buf = bytearray([0]) + packet(txn, cls, cmd, args)
    fcntl.ioctl(fd, ioc(0x06, len(buf)), buf)
    time.sleep(0.06)
    resp = bytearray(91)
    fcntl.ioctl(fd, ioc(0x07, len(resp)), resp)
    resp = resp[1:]
    return resp[0], resp


def findTxn(fd):
    # Get device mode (class 0x00, cmd 0x84) with each common transaction id.
    for txn in (0x1F, 0xFF, 0x3F, 0x01):
        status, resp = transact(fd, txn, 0x00, 0x84, [0, 0])
        print(f"get mode txn=0x{txn:02x}: status={STATUS.get(status, hex(status))} args={resp[8]:02x} {resp[9]:02x}")
        if status == 0x02:
            return txn, (resp[8], resp[9])
    return None, None


ctl = os.open(CONTROL, os.O_RDWR)
txn, original = findTxn(ctl)
if txn is None:
    print("no transaction id got an ok status; not switching modes")
    sys.exit(1)

status, _ = transact(ctl, txn, 0x00, 0x04, [0x03, 0x00])
print(f"set driver mode: status={STATUS.get(status, hex(status))}")
rep = os.open(REPORTS, os.O_RDONLY | os.O_NONBLOCK)
last = {}
end = time.time() + SECONDS
try:
    print(f"reading {REPORTS} for {SECONDS:.0f}s -- press keys slowly now")
    while time.time() < end:
        if not select.select([rep], [], [], 0.2)[0]:
            continue
        try:
            data = os.read(rep, 64)
        except BlockingIOError:
            continue
        rid = data[0]
        if last.get(rid) == data:
            continue
        last[rid] = data
        nonzero = [(i, b) for i, b in enumerate(data[1:], 1) if b]
        print(f"{time.time() % 1000:8.3f} id=0x{rid:02x} len={len(data)} nonzero={nonzero}")
finally:
    status, _ = transact(ctl, txn, 0x00, 0x04, list(original))
    print(f"restored mode {original[0]:02x} {original[1]:02x}: status={STATUS.get(status, hex(status))}")
