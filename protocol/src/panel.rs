//! Which writes to the LED driver make it show the state, and only those.
//!
//! The driver is powered down (hardware shutdown) whenever nothing would be lit: an all-black
//! frame, brightness 0, or the host asleep. Brightness goes to the driver's global current
//! register, so it costs one register write and leaves every grey level intact. The driver
//! keeps its registers through a shutdown (the stock firmware relies on it: it sets the
//! current scaling once at boot and sleeps the same way), so a wake rewrites only what changed.

use crate::frame::{HEIGHT, PWM, WIDTH};
use crate::{Frame, State};
use embedded_hal_02::blocking::i2c::{Read, Write};
use is31fl3741::addresses::{
    CONFIG_LOCK_REGISTER, CONFIG_WRITE_ENABLE, CURRENT_REGISTER, PAGE_SELECT_REGISTER,
};
use is31fl3741::devices::{LedMatrix, CALC_PIXEL};

/// The I2C clock: the driver's Fast-mode Plus maximum, so a frame write stalls USB the least.
pub const I2C_HZ: u32 = 1_000_000;

/// The driver's function-register page, which holds the global current register.
const CONFIG_PAGE: u8 = 0x04;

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

/// Make the driver's register writes for `plan`. The shutdown pin is the caller's.
pub fn apply<I2C, E>(matrix: &mut LedMatrix<I2C>, plan: &Plan) -> Result<(), E>
where
    I2C: Write<Error = E> + Read<Error = E>,
{
    if let Some(frame) = plan.frame {
        matrix.device.fill_matrix(&registers(frame))?;
    }
    if let Some(current) = plan.current {
        let address = matrix.device.address;
        let i2c = &mut matrix.device.i2c;
        i2c.write(address, &[CONFIG_LOCK_REGISTER, CONFIG_WRITE_ENABLE])?;
        i2c.write(address, &[PAGE_SELECT_REGISTER, CONFIG_PAGE])?;
        i2c.write(address, &[CURRENT_REGISTER, current])?;
    }
    Ok(())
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
    extern crate std;
    use super::*;
    use crate::frame::PIXELS;
    use std::vec::Vec;

    /// Every I2C write as (address, bytes).
    #[derive(Default)]
    struct Bus(Vec<(u8, Vec<u8>)>);

    impl Write for Bus {
        type Error = ();
        fn write(&mut self, address: u8, bytes: &[u8]) -> Result<(), ()> {
            self.0.push((address, bytes.to_vec()));
            Ok(())
        }
    }

    impl Read for Bus {
        type Error = ();
        fn read(&mut self, _: u8, _: &mut [u8]) -> Result<(), ()> {
            Err(())
        }
    }

    fn written(plan: &Plan) -> Vec<(u8, Vec<u8>)> {
        let mut matrix = LedMatrix::new(Bus::default(), CALC_PIXEL);
        apply(&mut matrix, plan).unwrap();
        matrix.device.i2c.0
    }

    /// SCL periods a write takes: start, address and data bytes of 9 bits each, stop.
    fn clocks(writes: &[(u8, Vec<u8>)]) -> usize {
        writes.iter().map(|(_, b)| 1 + 9 * (1 + b.len()) + 1).sum()
    }

    fn gradient() -> Frame {
        Frame::from_codes(core::array::from_fn(|i| (i * 255 / (PIXELS - 1)) as u8))
    }

    #[test]
    fn a_frame_is_two_pwm_page_writes_of_its_registers() {
        let frame = gradient();
        let writes = written(&Plan {
            enable: None,
            frame: Some(&frame),
            current: None,
        });
        let regs = registers(&frame);
        let unlock = [CONFIG_LOCK_REGISTER, CONFIG_WRITE_ENABLE];
        let page = |n: u8, data: &[u8]| {
            let mut w = std::vec![0u8];
            w.extend_from_slice(data);
            [unlock.to_vec(), std::vec![PAGE_SELECT_REGISTER, n], w]
        };
        let want: Vec<Vec<u8>> = page(0, &regs[..PAGE_0])
            .into_iter()
            // The driver crate sends page 1 without its last register, which no pixel uses.
            .chain(page(1, &regs[PAGE_0..REGISTERS - 1]))
            .collect();
        let got: Vec<Vec<u8>> = writes.iter().map(|w| w.1.clone()).collect();
        assert_eq!(got, want);
        assert!(writes.iter().all(|w| w.0 == 0x30));
    }

    #[test]
    fn a_frame_write_is_3306_clock_periods() {
        let frame = gradient();
        let n = clocks(&written(&Plan {
            enable: None,
            frame: Some(&frame),
            current: None,
        }));
        assert_eq!(n, 3_306);
    }

    #[test]
    fn brightness_is_three_register_writes_on_the_config_page() {
        let writes = written(&Plan {
            enable: None,
            frame: None,
            current: Some(u8::MAX),
        });
        let got: Vec<Vec<u8>> = writes.into_iter().map(|w| w.1).collect();
        assert_eq!(
            got,
            [
                std::vec![CONFIG_LOCK_REGISTER, CONFIG_WRITE_ENABLE],
                std::vec![PAGE_SELECT_REGISTER, CONFIG_PAGE],
                std::vec![CURRENT_REGISTER, u8::MAX],
            ]
        );
    }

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
        let s = state(lit(40), 51);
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
        p.plan(&state(lit(40), 51), false);
        let s = state(lit(50), 51);
        assert_eq!(
            p.plan(&s, false),
            Plan {
                frame: Some(&s.frame),
                current: None,
                enable: None
            }
        );
        let s = state(lit(50), 80);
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
        let s = state(lit(40), 51);
        p.plan(&s, false);
        assert_eq!(p.plan(&state(Frame::BLACK, 51), false).enable, Some(false));
        let wake = Plan {
            enable: Some(true),
            frame: None,
            current: None,
        };
        assert_eq!(p.plan(&s, false), wake, "the driver still holds the frame");
        p.plan(&state(Frame::BLACK, 51), false);
        let t = state(lit(90), 51);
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
        let s = state(lit(40), 51);
        p.plan(&s, false);
        assert_eq!(p.plan(&state(lit(40), 0), false).enable, Some(false));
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
            c[i] = u8::MAX;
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
        let s = state(lit(40), 51);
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
