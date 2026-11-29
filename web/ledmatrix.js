// The LED Matrix wire format for Web MIDI: commands, the perceptual pixel scale and the
// SysEx packing. Checked against vectors.json by ledmatrix.test.mjs.

export const WIDTH = 9;
export const HEIGHT = 34;
export const PIXELS = WIDTH * HEIGHT;
export const BITS = 5;
export const MAX_CODE = (1 << BITS) - 1;

export const OP = { setBrightness: 0x01, bootloader: 0x02, getBrightness: 0x03, getVersion: 0x04, draw: 0x05, error: 0x7f };

export function packFrame(codes) {
  const out = new Uint8Array(Math.ceil((PIXELS * BITS) / 8));
  codes.forEach((code, i) => {
    for (let b = 0; b < BITS; b++) {
      if ((Math.min(code, MAX_CODE) >> (BITS - 1 - b)) & 1) {
        const bit = i * BITS + b;
        out[bit >> 3] |= 0x80 >> (bit & 7);
      }
    }
  });
  return out;
}

export const command = {
  setBrightness: (b) => Uint8Array.of(OP.setBrightness, b),
  getBrightness: () => Uint8Array.of(OP.getBrightness),
  getVersion: () => Uint8Array.of(OP.getVersion),
  draw: (codes) => Uint8Array.of(OP.draw, ...packFrame(codes)),
};

export function decodeReply(m) {
  if (m[0] === OP.getBrightness) return { brightness: m[1] };
  if (m[0] === OP.getVersion) return { version: `${m[1]}.${m[2]}.${m[3]}${m[4] ? "-pre" : ""}`, bits: m[5] };
  if (m[0] === OP.error) return { error: m[1], opcode: m[2] };
  return null;
}

// CIE 1976 lightness of an sRGB grey (0–255), as a code.
export function codeFromSrgb(v) {
  const c = v / 255;
  const y = c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  const l = y <= 216 / 24389 ? y * (24389 / 27) : 116 * Math.cbrt(y) - 16;
  return Math.round((l / 100) * MAX_CODE);
}

export function toSysex(message) {
  const out = [0xf0, 0x7d];
  for (let i = 0; i < message.length; i += 7) {
    const group = message.slice(i, i + 7);
    out.push(group.reduce((tops, b, j) => tops | ((b >> 7) << j), 0));
    group.forEach((b) => out.push(b & 0x7f));
  }
  out.push(0xf7);
  return Uint8Array.from(out);
}

export function fromSysex(sysex) {
  if (sysex[0] !== 0xf0 || sysex[1] !== 0x7d || sysex[sysex.length - 1] !== 0xf7) return null;
  const packed = sysex.slice(2, -1);
  const out = [];
  for (let i = 0; i < packed.length; i += 8) {
    const tops = packed[i];
    packed.slice(i + 1, i + 8).forEach((b, j) => out.push(b | (((tops >> j) & 1) << 7)));
  }
  return Uint8Array.from(out);
}
