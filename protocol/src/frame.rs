//! The picture: 9 × 34 pixels, each a code on a perceptually uniform scale.

pub const WIDTH: usize = 9;
pub const HEIGHT: usize = 34;
pub const PIXELS: usize = WIDTH * HEIGHT;

/// Bits per pixel on the wire. Five is the most the panel can show as distinct steps on a
/// lightness-uniform scale: see [`PWM`] and the README.
pub const BITS: usize = 5;
pub const LEVELS: usize = 1 << BITS;
pub const MAX_CODE: u8 = (LEVELS - 1) as u8;
pub const PACKED_BYTES: usize = (PIXELS * BITS).div_ceil(8);

/// Driver PWM duty (0–255) for each code: code `c` has CIE 1976 lightness
/// L* = 100 · c / MAX_CODE, converted to relative luminance and scaled to 255.
/// With 5 bits every code maps to a different duty; at 6 bits the darkest codes start to
/// collide, because one PWM step at the bottom of the range is already about 3.5 L*.
pub const PWM: [u8; LEVELS] = curve();

const fn curve() -> [u8; LEVELS] {
    let mut table = [0u8; LEVELS];
    let mut c = 0;
    while c < LEVELS {
        let l = 100.0 * c as f64 / MAX_CODE as f64;
        let y = if l <= 8.0 {
            l / 903.3
        } else {
            let t = (l + 16.0) / 116.0;
            t * t * t
        };
        table[c] = (255.0 * y + 0.5) as u8;
        c += 1;
    }
    table
}

/// Pixel `x + WIDTH * y` holds its code; codes never exceed [`MAX_CODE`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame([u8; PIXELS]);

impl Frame {
    pub const BLACK: Frame = Frame([0; PIXELS]);

    /// Codes above [`MAX_CODE`] are clamped to it.
    pub fn from_codes(mut codes: [u8; PIXELS]) -> Frame {
        codes.iter_mut().for_each(|c| *c = (*c).min(MAX_CODE));
        Frame(codes)
    }

    pub fn codes(&self) -> &[u8; PIXELS] {
        &self.0
    }

    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.0[x + WIDTH * y]
    }

    pub fn is_black(&self) -> bool {
        self.0.iter().all(|&c| c == 0)
    }

    /// Codes as one big-endian bit stream: pixel `i` occupies bits `BITS·i ..= BITS·i + BITS-1`
    /// counted from the most significant bit of byte 0. Bits after the last pixel are zero.
    pub fn pack(&self) -> [u8; PACKED_BYTES] {
        let mut out = [0u8; PACKED_BYTES];
        for (i, &code) in self.0.iter().enumerate() {
            for b in 0..BITS {
                if (code >> (BITS - 1 - b)) & 1 == 1 {
                    let bit = i * BITS + b;
                    out[bit / 8] |= 0x80 >> (bit % 8);
                }
            }
        }
        out
    }

    pub fn unpack(packed: &[u8; PACKED_BYTES]) -> Frame {
        let mut codes = [0u8; PIXELS];
        for (i, code) in codes.iter_mut().enumerate() {
            for b in 0..BITS {
                let bit = i * BITS + b;
                let set = (packed[bit / 8] << (bit % 8)) & 0x80 != 0;
                *code = (*code << 1) | set as u8;
            }
        }
        Frame(codes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_spans_the_range_and_every_code_is_distinct() {
        assert_eq!(PWM[0], 0);
        assert_eq!(PWM[LEVELS - 1], 255);
        assert!(PWM.windows(2).all(|w| w[0] < w[1]), "{PWM:?}");
    }

    #[test]
    fn pack_round_trips_every_code_at_every_position() {
        let mut codes = [0u8; PIXELS];
        for (i, c) in codes.iter_mut().enumerate() {
            *c = ((i * 7 + i / 3) % LEVELS) as u8;
        }
        let frame = Frame::from_codes(codes);
        assert_eq!(Frame::unpack(&frame.pack()), frame);
    }

    #[test]
    fn pack_is_msb_first() {
        let mut codes = [0u8; PIXELS];
        codes[0] = MAX_CODE;
        codes[1] = 1;
        let packed = Frame::from_codes(codes).pack();
        let bit = |i: usize| (packed[i / 8] >> (7 - i % 8)) & 1;
        let bits: [u8; 2 * BITS] = core::array::from_fn(bit);
        let mut want = [0u8; 2 * BITS];
        want[..BITS].fill(1);
        want[2 * BITS - 1] = 1;
        assert_eq!(bits, want);
        assert!((2 * BITS..PACKED_BYTES * 8).all(|i| bit(i) == 0));
    }

    #[test]
    fn from_codes_clamps() {
        let frame = Frame::from_codes([200; PIXELS]);
        assert!(frame.codes().iter().all(|&c| c == MAX_CODE));
    }
}
