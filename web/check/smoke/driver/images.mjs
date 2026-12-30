// Pictures that the check makes itself, byte by byte, so that it needs nobody's files.

import { deflateSync } from "node:zlib";

const CRC = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let bit = 0; bit < 8; bit++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function chunk(type, data) {
  const out = Buffer.alloc(data.length + 12);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, "ascii");
  data.copy(out, 8);
  let c = 0xffffffff;
  for (const byte of out.subarray(4, data.length + 8)) c = CRC[(c ^ byte) & 0xff] ^ (c >>> 8);
  out.writeUInt32BE((c ^ 0xffffffff) >>> 0, data.length + 8);
  return out;
}

// What a pixel of a PNG has, by the number of its bytes: grey, red-green-blue, or that and how
// much of it covers.
const COLOUR_TYPES = { 1: 0, 3: 2, 4: 6 };
// A PNG that says this size of itself and has `packed` for its picture data, whatever that is.
export function pngAround(width, height, packed, pixelBytes = 4) {
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head[8] = 8;
  head[9] = COLOUR_TYPES[pixelBytes];
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk("IHDR", head),
    chunk("IDAT", packed),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}
// A PNG with the colour that `colourAt(x, y)` gives for each pixel: one, three or four numbers.
export function png(width, height, colourAt) {
  const pixelBytes = colourAt(0, 0).length;
  const rowBytes = width * pixelBytes + 1;
  const raw = Buffer.alloc(rowBytes * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) raw.set(colourAt(x, y), y * rowBytes + 1 + x * pixelBytes);
  }
  return pngAround(width, height, deflateSync(raw), pixelBytes);
}
// One colour, with a border of another one: what is cut off at an edge shows.
export function borderedPng(width, height, fill, border = fill, edge = 4) {
  return png(width, height, (x, y) =>
    x < edge || y < edge || x >= width - edge || y >= height - edge ? border : fill);
}

// A GIF of 2 or 4 colours. Each frame is one of them, all over; two frames and more take turns
// every 100 ms.
export function gif(width, height, colours, frames) {
  const head = Buffer.alloc(13 + colours.length * 3);
  head.write("GIF89a", 0, "ascii");
  head.writeUInt16LE(width, 6);
  head.writeUInt16LE(height, 8);
  head[10] = colours.length === 4 ? 0x81 : 0x80;
  head.set(colours.flat(), 13);
  const parts = [head];
  for (const colour of frames) {
    if (frames.length > 1) parts.push(Buffer.from([0x21, 0xf9, 0x04, 0x00, 0x0a, 0x00, 0x00, 0x00]));
    parts.push(gifFrameHead(width, height));
    const data = gifPixels(width * height, colour);
    // In blocks of 255 bytes at most, each after its length; an empty one is the end.
    for (let at = 0; at < data.length; at += 255) {
      const block = data.subarray(at, at + 255);
      parts.push(Buffer.from([block.length]), block);
    }
    parts.push(Buffer.from([0x00]));
  }
  parts.push(Buffer.from([0x3b]));
  return Buffer.concat(parts);
}
export function gifFrameHead(width, height) {
  const out = Buffer.alloc(11);
  out[0] = 0x2c;
  out.writeUInt16LE(width, 5);
  out.writeUInt16LE(height, 7);
  // Codes of 3 bits: 0 to 3 the colours, 4 "forget what you learnt", 5 the end.
  out[10] = 0x02;
  return out;
}
// `count` pixels of one colour, not compressed. A decoder learns a code with each pixel and
// would go on to codes of 4 bits, so it is told to forget them after every second one.
function gifPixels(count, colour) {
  const codes = [4];
  for (let n = 1; n <= count; n++) codes.push(colour, ...(n % 2 === 0 ? [4] : []));
  codes.push(5);
  const out = Buffer.alloc(Math.ceil(codes.length * 3 / 8));
  codes.forEach((code, n) => {
    const bit = n * 3;
    out[bit >> 3] |= (code << (bit & 7)) & 0xff;
    if ((bit & 7) > 5) out[(bit >> 3) + 1] |= code >> (8 - (bit & 7));
  });
  return out;
}
