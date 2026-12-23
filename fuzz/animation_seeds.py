#!/usr/bin/env python3
"""Writes the seeds of the `animation` fuzz target (fuzz/corpus/animation/): tiny pictures
that move, one byte in front of each (engine/src/fuzzing.rs, `frames_of`: the cells it is
shown in, the size of a cell, compression). Every byte is made here, with the standard
library alone; a run writes the same files again.

    python3 -I -B fuzz/animation_seeds.py [folder]
"""

from __future__ import annotations

import struct
import sys
import zlib
from pathlib import Path

RED, BLUE, GREEN, HOLE = 1, 2, 3, 0
PALETTE = [(0, 0, 0), (220, 30, 30), (30, 30, 220), (30, 200, 30)]


class Part:
    """A rectangle of one colour, and what happens to it."""

    def __init__(
        self,
        colour: int,
        at: tuple[int, int] = (0, 0),
        size: tuple[int, int] = (12, 10),
        delay: int = 10,
        dispose: int = 1,
    ) -> None:
        self.colour, self.at, self.size = colour, at, size
        # In hundredths of a second.
        self.delay = delay
        # 1: stays, 2: is cleared, 3: what was there before comes back (GIF's numbers).
        self.dispose = dispose


# All of it; a part, cleared afterwards; a hole over all of it; a part that goes again.
PARTS = [
    Part(RED, delay=0),
    Part(BLUE, at=(6, 5), size=(6, 5), delay=2, dispose=2),
    Part(HOLE, delay=7),
    Part(GREEN, at=(3, 0), size=(4, 10), dispose=3),
]


def bits(values: list[tuple[int, int]]) -> bytes:
    """(value, width) pairs, the lowest bit first, as GIF and WebP have them."""
    number = at = 0
    for value, width in values:
        number |= value << at
        at += width
    return number.to_bytes((at + 7) // 8, "little")


def gif(parts: list[Part], canvas: tuple[int, int] = (12, 10)) -> bytes:
    out = b"GIF89a" + struct.pack("<HHBBB", *canvas, 0x91, 0, 0)
    out += b"".join(bytes(colour) for colour in PALETTE)
    out += b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0"
    for part in parts:
        hole = part.colour == HOLE
        out += b"\x21\xf9\x04" + struct.pack("<BHBB", part.dispose << 2 | hole, part.delay, HOLE, 0)
        out += b"\x2c" + struct.pack("<HHHHB", *part.at, *part.size, 0)
        # LZW without its point: the table is cleared before the codes get wider than
        # three bits. 4 clears it, 5 ends the data.
        codes = []
        for pixel in range(part.size[0] * part.size[1]):
            if pixel % 2 == 0:
                codes.append((4, 3))
            codes.append((part.colour, 3))
        data = bits(codes + [(5, 3)])
        out += b"\x02"
        for at in range(0, len(data), 255):
            piece = data[at : at + 255]
            out += bytes([len(piece)]) + piece
        out += b"\0"
    return out + b"\x3b"


def rgba(colour: int) -> bytes:
    return bytes(PALETTE[colour]) + (b"\0" if colour == HOLE else b"\xff")


def apng(parts: list[Part], canvas: tuple[int, int] = (12, 10)) -> bytes:
    def chunk(kind: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    out = b"\x89PNG\r\n\x1a\n"
    out += chunk(b"IHDR", struct.pack(">IIBBBBB", *canvas, 8, 6, 0, 0, 0))
    out += chunk(b"acTL", struct.pack(">II", len(parts), 0))
    number = 0
    for index, part in enumerate(parts):
        # Its own numbers for what is left of a part, and drawn over what is there.
        control = struct.pack(">IIIII", number, *part.size, *part.at)
        control += struct.pack(">HHBB", part.delay, 100, part.dispose - 1, 1)
        out += chunk(b"fcTL", control)
        number += 1
        pixels = zlib.compress((b"\0" + rgba(part.colour) * part.size[0]) * part.size[1], 9)
        if index == 0:
            out += chunk(b"IDAT", pixels)
        else:
            out += chunk(b"fdAT", struct.pack(">I", number) + pixels)
            number += 1
    return out + chunk(b"IEND", b"")


def webp(parts: list[Part], canvas: tuple[int, int] = (12, 10)) -> bytes:
    def chunk(kind: bytes, body: bytes) -> bytes:
        return kind + struct.pack("<I", len(body)) + body + b"\0" * (len(body) % 2)

    def three(number: int) -> bytes:
        return number.to_bytes(3, "little")

    out = chunk(b"VP8X", b"\x12\0\0\0" + three(canvas[0] - 1) + three(canvas[1] - 1))
    out += chunk(b"ANIM", b"\0\0\0\0\0\0")
    for part in parts:
        red, green, blue, alpha = rgba(part.colour)
        # A lossless picture of one colour: no transforms, no cache, one group of codes,
        # and in each of the five codes a single symbol, which then takes no bits at all.
        picture = [(part.size[0] - 1, 14), (part.size[1] - 1, 14), (1, 1), (0, 3), (0, 3)]
        for symbol in (green, red, blue, alpha, 0):
            picture += [(1, 1), (0, 1), (1, 1), (symbol, 8)]
        # Parts begin at even places here.
        frame = three(part.at[0] // 2) + three(part.at[1] // 2)
        frame += three(part.size[0] - 1) + three(part.size[1] - 1) + three(part.delay * 10)
        frame += bytes([1 if part.dispose == 2 else 0])
        out += chunk(b"ANMF", frame + chunk(b"VP8L", b"\x2f" + bits(picture)))
    return b"RIFF" + struct.pack("<I", len(out) + 4) + b"WEBP" + out


def choice(cells: int, font: int, compress: bool) -> bytes:
    """Which of the four numbers of cells and sizes of a cell."""
    return bytes([cells + 4 * font + 16 * compress])


def seeds() -> dict[str, bytes]:
    """The files by name: the format, and what is special about it ("smaller": its frames
    take too much memory at the size they are shown at; "endless": it has too many)."""
    # Even places, for the format that knows no others.
    even = [Part(part.colour, (part.at[0] & ~1, part.at[1] & ~1), part.size, part.delay, part.dispose) for part in PARTS]
    return {
        "gif-parts": choice(0, 0, False) + gif(PARTS),
        "gif-scaled": choice(2, 2, True) + gif(PARTS),
        "gif-smaller": choice(3, 3, True) + gif(PARTS),
        "gif-endless": choice(0, 1, False) + gif([Part(RED), Part(BLUE)] * 7),
        "apng-parts": choice(1, 1, False) + apng(PARTS),
        "apng-smaller": choice(3, 1, False) + apng(PARTS * 2),
        "webp-parts": choice(1, 0, False) + webp(even),
        "webp-smaller": choice(3, 3, False) + webp(even),
    }


def main() -> None:
    here = Path(__file__).resolve().parent
    folder = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "corpus" / "animation"
    folder.mkdir(parents=True, exist_ok=True)
    for name, data in seeds().items():
        (folder / name).write_bytes(data)


if __name__ == "__main__":
    main()
