#!/usr/bin/env python3
"""Zero-dependency USB-Serial file transfer CLI for pulp-os on XTEink X4.

Usage:
    python3 tools/pulp-usb.py [--port /dev/cu.usbmodem1101] ping
    python3 tools/pulp-usb.py [--port ...] ls
    python3 tools/pulp-usb.py [--port ...] push <local-file> [REMOTE.EPU]
    python3 tools/pulp-usb.py [--port ...] pull <REMOTE.EPU> [local-file]
    python3 tools/pulp-usb.py [--port ...] rm <REMOTE.EPU>
"""

import argparse
import glob
import os
import select
import struct
import sys
import termios
import time
import zlib

MAGIC = b"PUL!"
HEADER_LEN = 8
TRAILER_LEN = 4
MAX_PAYLOAD = 1024
CHUNK_SIZE = 960

OP_PING = 0x01
OP_LIST = 0x02
OP_PUT_BEGIN = 0x03
OP_PUT_CHUNK = 0x04
OP_PUT_END = 0x05
OP_GET_CHUNK = 0x06
OP_DELETE = 0x07

OP_OK = 0x80
OP_ERR = 0x81


def find_port():
    for pattern in ("/dev/cu.usbmodem*", "/dev/ttyACM*", "/dev/ttyUSB*"):
        matches = sorted(glob.glob(pattern))
        if matches:
            return matches[0]
    sys.exit("error: no USB serial port found (pass --port)")


def open_raw_serial(path):
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    attrs = termios.tcgetattr(fd)
    # Raw 8N1, no echo, no flow control, no CR/LF translation
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0
    attrs[4] = termios.B115200
    attrs[5] = termios.B115200
    attrs[6][termios.VMIN] = 0
    attrs[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    termios.tcflush(fd, termios.TCIOFLUSH)
    return fd


def encode_frame(opcode, seq, payload=b""):
    body = struct.pack("<BBH", opcode, seq & 0xFF, len(payload)) + payload
    crc = zlib.crc32(body) & 0xFFFFFFFF
    return MAGIC + body + struct.pack("<I", crc)


def write_all(fd, data):
    view = memoryview(data)
    sent = 0
    while sent < len(data):
        _, w, _ = select.select([], [fd], [], 5.0)
        if not w:
            raise TimeoutError("serial write timeout")
        n = os.write(fd, view[sent:])
        sent += n


def recv_frame(fd, timeout=5.0):
    deadline = time.monotonic() + timeout
    buf = bytearray()
    synced = False
    expected = 0

    while True:
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise TimeoutError("serial read timeout (is X4 in Settings -> USB Mode?)")
        r, _, _ = select.select([fd], [], [], min(rem, 0.25))
        if not r:
            continue
        chunk = os.read(fd, 512)
        if not chunk:
            continue
        for b in chunk:
            if not synced:
                buf.append(b)
                if len(buf) > 4:
                    del buf[:-4]
                if bytes(buf) == MAGIC:
                    synced = True
                    expected = 0
                continue
            buf.append(b)
            if len(buf) == HEADER_LEN:
                plen = struct.unpack_from("<H", buf, 6)[0]
                if plen > MAX_PAYLOAD:
                    buf.clear()
                    synced = False
                    continue
                expected = HEADER_LEN + plen + TRAILER_LEN
            if expected and len(buf) >= expected:
                body = bytes(buf[4 : expected - TRAILER_LEN])
                want_crc = struct.unpack_from("<I", buf, expected - TRAILER_LEN)[0]
                got_crc = zlib.crc32(body) & 0xFFFFFFFF
                if got_crc != want_crc:
                    buf.clear()
                    synced = False
                    expected = 0
                    continue
                return buf[4], buf[5], bytes(buf[HEADER_LEN : expected - TRAILER_LEN])


class PulpClient:
    def __init__(self, port):
        self.fd = open_raw_serial(port)
        self.seq = 0

    def close(self):
        os.close(self.fd)

    def call(self, opcode, payload=b"", timeout=5.0, retries=3):
        self.seq = (self.seq + 1) & 0xFF
        frame = encode_frame(opcode, self.seq, payload)
        last_err = None
        for _ in range(retries):
            try:
                write_all(self.fd, frame)
                op, _seq, resp = recv_frame(self.fd, timeout=timeout)
                if op == OP_OK:
                    return resp
                if op == OP_ERR:
                    raise RuntimeError(resp.decode("utf-8", "replace"))
            except TimeoutError as e:
                last_err = e
                termios.tcflush(self.fd, termios.TCIFLUSH)
        raise last_err or RuntimeError("transfer failed")


def cmd_ping(client):
    resp = client.call(OP_PING)
    print(resp.decode("utf-8", "replace"))


def cmd_ls(client):
    resp = client.call(OP_LIST)
    pos = 0
    count = 0
    while pos < len(resp):
        nlen = resp[pos]
        pos += 1
        name = resp[pos : pos + nlen].decode("utf-8", "replace")
        pos += nlen
        size = struct.unpack_from("<I", resp, pos)[0]
        pos += 4
        print(f"{size:10d}  {name}")
        count += 1
    if count == 0:
        print("(empty)")


def cmd_push(client, local_path, remote_name):
    data = open(local_path, "rb").read()
    name = (remote_name or os.path.basename(local_path)).encode("utf-8")
    actual = client.call(OP_PUT_BEGIN, struct.pack("<I", len(data)) + name).decode(
        "utf-8", "replace"
    )
    t0 = time.monotonic()
    offset = 0
    while offset < len(data):
        chunk = data[offset : offset + CHUNK_SIZE]
        client.call(OP_PUT_CHUNK, struct.pack("<I", offset) + chunk)
        offset += len(chunk)
        pct = int((offset * 100) / len(data)) if data else 100
        print(f"\r{actual}: {offset}/{len(data)} B ({pct}%)", end="", flush=True)
    client.call(OP_PUT_END, timeout=30.0)
    dt = max(time.monotonic() - t0, 0.001)
    print(f"\r{actual}: {len(data)} B in {dt:.1f}s ({len(data) / 1024 / dt:.1f} KB/s)")


def cmd_pull(client, remote_name, local_path):
    dst = local_path or remote_name
    name = remote_name.encode("utf-8")
    out = bytearray()
    offset = 0
    total = None
    t0 = time.monotonic()
    while total is None or offset < total:
        resp = client.call(
            OP_GET_CHUNK, struct.pack("<IH", offset, CHUNK_SIZE) + name
        )
        total = struct.unpack_from("<I", resp, 0)[0]
        chunk = resp[4:]
        if not chunk:
            break
        out.extend(chunk)
        offset += len(chunk)
        pct = int((offset * 100) / total) if total else 100
        print(f"\r{remote_name}: {offset}/{total} B ({pct}%)", end="", flush=True)
    with open(dst, "wb") as f:
        f.write(out)
    dt = max(time.monotonic() - t0, 0.001)
    print(f"\r{dst}: {len(out)} B in {dt:.1f}s ({len(out) / 1024 / dt:.1f} KB/s)")


def cmd_rm(client, remote_name):
    client.call(OP_DELETE, remote_name.encode("utf-8"))
    print(f"deleted {remote_name}")


def main():
    p = argparse.ArgumentParser(description="pulp-os X4 USB-Serial file transfer")
    p.add_argument("--port", help="serial device path (auto-detected if omitted)")
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("ping")
    sub.add_parser("ls")
    sp_push = sub.add_parser("push")
    sp_push.add_argument("local")
    sp_push.add_argument("remote", nargs="?")
    sp_pull = sub.add_parser("pull")
    sp_pull.add_argument("remote")
    sp_pull.add_argument("local", nargs="?")
    sp_rm = sub.add_parser("rm")
    sp_rm.add_argument("remote")

    args = p.parse_args()
    port = args.port or find_port()
    client = PulpClient(port)
    try:
        if args.cmd == "ping":
            cmd_ping(client)
        elif args.cmd == "ls":
            cmd_ls(client)
        elif args.cmd == "push":
            cmd_push(client, args.local, args.remote)
        elif args.cmd == "pull":
            cmd_pull(client, args.remote, args.local)
        elif args.cmd == "rm":
            cmd_rm(client, args.remote)
    finally:
        client.close()


if __name__ == "__main__":
    main()
