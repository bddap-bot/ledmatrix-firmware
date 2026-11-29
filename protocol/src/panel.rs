//! Which writes to the LED driver make it show the state, and only those.
//!
//! The driver is powered down (hardware shutdown) whenever nothing would be lit: an all-black
//! frame, brightness 0, or the host asleep. Brightness goes to the driver's global current
//! register, so it costs one register write and leaves every grey level intact. The driver
//! keeps its registers through a shutdown (the stock firmware relies on it: it sets the
//! current scaling once at boot and sleeps the same way), so a wake rewrites only what changed.

use crate::frame::{HEIGHT, PWM, WIDTH};
use crate::{Frame, State};
use is31fl3741::devices::CALC_PIXEL;

/// PWM registers of the driver's two pages, in the order a page write sends them.
pub const PAGE_0: usize = 0xB4;
pub const REGISTERS: usize = PAGE_0 + 0xAB;

/// The PWM page contents that show `frame`. Host column `x` drives the board's column
/// `WIDTH - 1 - x`, the same orientation as the stock firmware's draw commands.
pub fn registers(frame: &Frame) -> [u8; REGISTERS] {
    let mut out = [0u8; REGISTERS];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (register, page) = CALC_PIXEL((WIDTH - 1 - x) as u8, y as u8);
            out[page as usize * PAGE_0 + register as usize] = PWM[frame.get(x, y) as usize];
        }
    }
    out
}

/// What the firmware believes the driver holds.
#[derive(Debug)]
pub struct Panel {
    enabled: bool,
    /// `None` when unknown: at boot, and after a failed write.
    frame: Option<Frame>,
    current: Option<u8>,
}

/// The writes that bring the driver to the wanted picture, applied in field order.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan<'a> {
    /// Drive the driver's shutdown pin: `true` runs it, `false` shuts it down.
    pub enable: Option<bool>,
    /// Write every pixel, in one transfer per PWM page.
    pub frame: Option<&'a Frame>,
    /// Write the global current register.
    pub current: Option<u8>,
}

impl Plan<'_> {
    pub fn is_empty(&self) -> bool {
        self.frame.is_none() && self.current.is_none() && self.enable.is_none()
    }
}

impl Panel {
    /// The driver as it comes out of reset: running, contents unknown.
    pub const fn new() -> Panel {
        Panel {
            enabled: true,
            frame: None,
            current: None,
        }
    }

    /// Records the plan as done: call it only when the firmware will apply what it returns.
    pub fn plan<'a>(&mut self, state: &'a State, host_asleep: bool) -> Plan<'a> {
        let lit = !host_asleep && state.brightness != 0 && !state.frame.is_black();
        if !lit {
            let enable = self.enabled.then_some(false);
            self.enabled = false;
            return Plan {
                frame: None,
                current: None,
                enable,
            };
        }
        let frame = (self.frame.as_ref() != Some(&state.frame)).then_some(&state.frame);
        if frame.is_some() {
            self.frame = Some(state.frame.clone());
        }
        let current = (self.current != Some(state.brightness)).then_some(state.brightness);
        self.current = Some(state.brightness);
        let enable = (!self.enabled).then_some(true);
        self.enabled = true;
        Plan {
            frame,
            current,
            enable,
        }
    }

    /// Forget what the driver holds, e.g. after a failed write, so the next plan rewrites it.
    pub fn invalidate(&mut self) {
        self.frame = None;
        self.current = None;
    }
}

impl Default for Panel {
    fn default() -> Self {
        Panel::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PIXELS;

    fn lit(code: u8) -> Frame {
        let mut c = [0u8; PIXELS];
        c[0] = code;
        Frame::from_codes(c)
    }

    fn state(frame: Frame, brightness: u8) -> State {
        State { frame, brightness }
    }

    #[test]
    fn boot_with_a_black_frame_shuts_the_driver_down_once() {
        let mut p = Panel::new();
        let s = State::default();
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: None,
                current: None,
                enable: Some(false)
            }
        );
        assert!(p.plan(&s, false).is_empty());
    }

    #[test]
    fn a_lit_frame_is_written_then_left_alone() {
        let mut p = Panel::new();
        let s = state(lit(4), 51);
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: Some(&s.frame),
                current: Some(51),
                enable: None
            }
        );
        assert!(p.plan(&s, false).is_empty());
        assert!(
            p.plan(&s.clone(), false).is_empty(),
            "an equal frame is no change"
        );
    }

    #[test]
    fn a_new_frame_is_one_frame_write_and_brightness_one_register_write() {
        let mut p = Panel::new();
        p.plan(&state(lit(4), 51), false);
        let s = state(lit(5), 51);
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: Some(&s.frame),
                current: None,
                enable: None
            }
        );
        let s = state(lit(5), 80);
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: None,
                current: Some(80),
                enable: None
            }
        );
    }

    #[test]
    fn black_frame_sleeps_and_waking_writes_only_what_changed() {
        let mut p = Panel::new();
        let s = state(lit(4), 51);
        p.plan(&s, false);
        assert_eq!(p.plan(&state(Frame::BLACK, 51), false).enable, Some(false));
        let wake = Plan {
            enable: Some(true),
            frame: None,
            current: None,
        };
        assert_eq!(p.plan(&s, false), wake, "the driver still holds the frame");
        p.plan(&state(Frame::BLACK, 51), false);
        let t = state(lit(9), 51);
        assert_eq!(
            p.plan(&t, false),
            Plan {
                frame: Some(&t.frame),
                ..wake
            }
        );
    }

    #[test]
    fn brightness_zero_and_host_sleep_shut_down_too() {
        let mut p = Panel::new();
        let s = state(lit(4), 51);
        p.plan(&s, false);
        assert_eq!(p.plan(&state(lit(4), 0), false).enable, Some(false));
        assert_eq!(p.plan(&s, false).enable, Some(true));
        assert_eq!(p.plan(&s, true).enable, Some(false));
        assert!(
            p.plan(&s, true).is_empty(),
            "a sleeping host's frames are not written"
        );
        assert_eq!(p.plan(&s, false).enable, Some(true));
    }

    #[test]
    fn every_pixel_has_its_own_register() {
        let mut seen = [false; REGISTERS];
        for i in 0..PIXELS {
            let mut c = [0u8; PIXELS];
            c[i] = crate::frame::MAX_CODE;
            let regs = registers(&Frame::from_codes(c));
            let lit: [usize; 1] =
                core::array::from_fn(|_| regs.iter().position(|&v| v == 255).unwrap());
            assert_eq!(regs.iter().filter(|&&v| v != 0).count(), 1);
            assert!(!seen[lit[0]], "pixel {i} shares a register");
            seen[lit[0]] = true;
        }
    }

    #[test]
    fn invalidate_forces_a_rewrite() {
        let mut p = Panel::new();
        let s = state(lit(4), 51);
        p.plan(&s, false);
        p.invalidate();
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: Some(&s.frame),
                current: Some(51),
                enable: None
            }
        );
    }
}
