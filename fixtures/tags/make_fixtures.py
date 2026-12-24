#!/usr/bin/env python3
"""Generate the tiny synthetic audio fixtures used by the tag tests.

Everything here is built from scratch (no third-party audio or artwork) and is
only meant to be parsed and rewritten by lofty, not played back.
"""

from pathlib import Path
import struct

HERE = Path(__file__).resolve().parent


def atom(fourcc: bytes, payload: bytes) -> bytes:
    return struct.pack(">I", 8 + len(payload)) + fourcc + payload


def full_atom(fourcc: bytes, version: int, flags: int, payload: bytes) -> bytes:
    return atom(fourcc, bytes([version]) + flags.to_bytes(3, "big") + payload)


def mp3() -> bytes:
    # MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, stereo: 417 bytes per frame.
    # Two identical silent frames give lofty a valid frame pair to parse.
    header = bytes([0xFF, 0xFB, 0x90, 0x00])
    frame = header + bytes(417 - len(header))
    return frame + frame


def m4a() -> bytes:
    ftyp = atom(b"ftyp", b"M4A " + struct.pack(">I", 0) + b"M4A mp42isom")
    mvhd_payload = (
        struct.pack(">IIII", 0, 0, 44100, 22050)
        + struct.pack(">I", 0x00010000)
        + struct.pack(">H", 0x0100)
        + b"\x00" * 2
        + b"\x00" * 8
        + b"\x00" * 36
        + b"\x00" * 24
        + struct.pack(">I", 2)
    )
    mvhd = full_atom(b"mvhd", 0, 0, mvhd_payload)
    mdhd_payload = (
        struct.pack(">IIII", 0, 0, 44100, 22050)
        + struct.pack(">H", 0x55C4)
        + b"\x00\x00"
    )
    mdhd = full_atom(b"mdhd", 0, 0, mdhd_payload)
    hdlr = full_atom(b"hdlr", 0, 0, b"\x00" * 4 + b"soun" + b"\x00" * 12)
    trak = atom(b"trak", atom(b"mdia", mdhd + hdlr))
    return ftyp + atom(b"moov", mvhd + trak)


def ogg_crc(data: bytes) -> int:
    crc = 0
    for byte in data:
        crc ^= byte << 24
        for _ in range(8):
            if crc & 0x80000000:
                crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF
            else:
                crc = (crc << 1) & 0xFFFFFFFF
    return crc


def ogg_page(
    serial: int, sequence: int, flags: int, granule: int, packets: list[bytes]
) -> bytes:
    segments = bytearray()
    payload = bytearray()
    for packet in packets:
        remaining = len(packet)
        while remaining >= 255:
            segments.append(255)
            remaining -= 255
        segments.append(remaining)
        payload.extend(packet)
    page = bytearray(
        b"OggS"
        + bytes([0, flags])
        + struct.pack("<q", granule)
        + struct.pack("<I", serial)
        + struct.pack("<I", sequence)
        + b"\x00\x00\x00\x00"
        + bytes([len(segments)])
        + bytes(segments)
        + bytes(payload)
    )
    page[22:26] = struct.pack("<I", ogg_crc(bytes(page)))
    return bytes(page)


def ogg() -> bytes:
    # Ogg Vorbis stream with the three mandatory header packets plus one tiny
    # trailing audio page (lofty needs a last page to compute the duration).
    serial = 0x4D4D4F47  # "MMOG"
    ident = (
        b"\x01vorbis"
        + struct.pack("<I", 0)
        + bytes([2])
        + struct.pack("<I", 44100)
        + struct.pack("<iii", 0, 0, 0)
        + bytes([0xB8])
        + b"\x01"
    )
    vendor = b"MoreMusic"
    comment = (
        b"\x03vorbis"
        + struct.pack("<I", len(vendor))
        + vendor
        + struct.pack("<I", 0)
        + b"\x01"
    )
    setup = b"\x05vorbis" + b"\x01"
    audio = bytes(16)
    return (
        ogg_page(serial, 0, 0x02, 0, [ident])
        + ogg_page(serial, 1, 0x00, 0, [comment])
        + ogg_page(serial, 2, 0x00, 0, [setup])
        + ogg_page(serial, 3, 0x04, 22050, [audio])
    )


def main() -> None:
    for name, data in (("tiny.mp3", mp3()), ("tiny.m4a", m4a()), ("tiny.ogg", ogg())):
        (HERE / name).write_bytes(data)
        print(f"{name}: {len(data)} bytes")


if __name__ == "__main__":
    main()
