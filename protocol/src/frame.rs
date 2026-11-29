//! The picture: 9 × 34 pixels, each one byte of perceptual lightness.

pub const WIDTH: usize = 9;
pub const HEIGHT: usize = 34;
pub const PIXELS: usize = WIDTH * HEIGHT;

/// Driver PWM duty (0–255) for each code: code `c` has CIE 1976 lightness
/// L* = 100 · c / 255, converted to relative luminance and rounded to the nearest duty.
/// The driver's PWM is linear and 8 bits deep, so the dark codes share duties: see the README.
pub const PWM: [u8; 256] = curve();

const fn curve() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut c = 0;
    while c < 256 {
        table[c] = (255.0 * luminance(c as u8) + 0.5) as u8;
        c += 1;
    }
    table
}

/// Relative luminance (0–1) of CIE 1976 lightness L* = 100 · code / 255: what each code
/// asks of the panel.
pub const fn luminance(code: u8) -> f64 {
    let l = 100.0 * code as f64 / 255.0;
    if l <= 8.0 {
        l / 903.3
    } else {
        let t = (l + 16.0) / 116.0;
        t * t * t
    }
}

/// Pixel `x + WIDTH * y` holds its code.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame([u8; PIXELS]);

impl Frame {
    pub const BLACK: Frame = Frame([0; PIXELS]);

    pub const fn from_codes(codes: [u8; PIXELS]) -> Frame {
        Frame(codes)
    }

    pub fn codes(&self) -> &[u8; PIXELS] {
        &self.0
    }

    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.0[x + WIDTH * y]
    }

    /// Nothing would light: every code's duty is 0.
    pub fn is_black(&self) -> bool {
        self.0.iter().all(|&c| PWM[c as usize] == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_spans_the_range_and_never_falls() {
        assert_eq!(PWM[0], 0);
        assert_eq!(PWM[255], 255);
        assert_eq!(PWM[128], 47, "L* 50 is 18 % luminance");
        assert!(PWM.windows(2).all(|w| w[0] <= w[1]), "{PWM:?}");
    }

    #[test]
    fn the_readme_s_account_of_shared_duties_holds() {
        let mut distinct = PWM.to_vec();
        distinct.dedup();
        assert_eq!(distinct.len(), 174);
        assert_eq!(PWM.iter().position(|&d| d != 0), Some(5));
        assert_eq!(PWM.iter().filter(|&&d| d == 1).count(), 9);
        let last_shared = (1..256).filter(|&c| PWM[c] == PWM[c - 1]).max();
        assert_eq!(last_shared, Some(136));
    }

    #[test]
    fn codes_too_dark_for_one_pwm_step_count_as_black() {
        assert!(Frame::from_codes([4; PIXELS]).is_black());
        let mut codes = [0u8; PIXELS];
        codes[PIXELS - 1] = 5;
        assert!(!Frame::from_codes(codes).is_black());
    }
}
