//! LED Matrix firmware: USB in, LED driver out. Everything between lives in
//! `ledmatrix-protocol` and `ledmatrix-usb`.
#![no_std]
#![no_main]

mod serialnum;

use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_02::blocking::i2c::{Read, Write};
use fugit::RateExtU32;
use is31fl3741::addresses::{
    CONFIG_LOCK_REGISTER, CONFIG_WRITE_ENABLE, CURRENT_REGISTER, PAGE_SELECT_REGISTER,
};
use is31fl3741::devices::{LedMatrix, CALC_PIXEL};
use is31fl3741::SwSetting;
use ledmatrix_protocol::panel::{registers, Panel, Plan};
use ledmatrix_protocol::State;
use ledmatrix_usb::Module;
use rp2040_hal::clocks::{init_clocks_and_plls, Clock};
use rp2040_hal::{self as hal, gpio, pac, Sio, Watchdog};
use rp2040_panic_usb_boot as _;
use usb_device::class_prelude::UsbBusAllocator;

#[link_section = ".boot2"]
#[used]
pub static BOOT2_FIRMWARE: [u8; 256] = rp2040_boot2::BOOT_LOADER_W25Q080;

const XOSC_HZ: u32 = 12_000_000;

/// The driver's function-register page, which holds the global current register.
const CONFIG_PAGE: u8 = 0x04;

/// Per-LED current scaling, out of 255. The stock firmware's default build: about 160 mA
/// with every LED at full brightness.
const CURRENT_SCALING: u8 = 50;

/// Long enough for an internal pull to charge a floating pin.
const PULL_SETTLE_US: u32 = 100;

/// What the host sees when the factory serial-number record is missing or corrupt.
const DEFAULT_SERIAL: &str = "FRAKDEBZ0100000000";

#[hal::entry]
fn main() -> ! {
    let mut pac = pac::Peripherals::take().unwrap();
    let core = pac::CorePeripherals::take().unwrap();
    let mut watchdog = Watchdog::new(pac.WATCHDOG);
    let clocks = init_clocks_and_plls(
        XOSC_HZ,
        pac.XOSC,
        pac.CLOCKS,
        pac.PLL_SYS,
        pac.PLL_USB,
        &mut pac.RESETS,
        &mut watchdog,
    )
    .ok()
    .unwrap();
    let mut delay = cortex_m::delay::Delay::new(core.SYST, clocks.system_clock.freq().to_Hz());
    let sio = Sio::new(pac.SIO);
    let pins = gpio::Pins::new(
        pac.IO_BANK0,
        pac.PADS_BANK0,
        sio.gpio_bank0,
        &mut pac.RESETS,
    );

    let usb = UsbBusAllocator::new(hal::usb::UsbBus::new(
        pac.USBCTRL_REGS,
        pac.USBCTRL_DPRAM,
        clocks.usb_clock,
        true,
        &mut pac.RESETS,
    ));
    let mut module = Module::new(&usb, serialnum::read().unwrap_or(DEFAULT_SERIAL));

    let mut sdb = pins.gpio29.into_push_pull_output();
    sdb.set_high().unwrap();
    let i2c = hal::I2C::i2c1(
        pac.I2C1,
        pins.gpio26.reconfigure::<gpio::FunctionI2C, gpio::PullUp>(),
        pins.gpio27.reconfigure::<gpio::FunctionI2C, gpio::PullUp>(),
        1000.kHz(),
        &mut pac.RESETS,
        &clocks.peripheral_clock,
    );
    let mut matrix = LedMatrix::new(i2c, CALC_PIXEL);
    matrix.setup(&mut delay).unwrap();
    matrix.device.sw_enablement(SwSetting::Sw1Sw8).unwrap();
    matrix.set_scaling(CURRENT_SCALING).unwrap();

    // Early boards leave SLEEP# unconnected: it then follows the internal pulls, and only a
    // pin something drives counts as the host's sleep signal.
    let mut sleep = pins.gpio0.into_pull_up_input();
    delay.delay_us(PULL_SETTLE_US);
    let mut wired = sleep.is_low().unwrap_or(false);
    let mut sleep = sleep.into_pull_down_input();
    delay.delay_us(PULL_SETTLE_US);
    wired |= sleep.is_high().unwrap_or(false);

    let mut state = State::default();
    let mut panel = Panel::new();
    loop {
        if module.poll(&mut state) {
            let _ = sdb.set_low();
            hal::rom_data::reset_to_usb_boot(0, 0);
        }
        let host_asleep = (wired && sleep.is_low().unwrap_or(false)) || module.host_suspended();
        let plan = panel.plan(&state, host_asleep);
        match plan.enable {
            Some(true) => sdb.set_high().unwrap(),
            Some(false) => sdb.set_low().unwrap(),
            None => {}
        }
        if apply(&mut matrix, &plan).is_err() {
            panel.invalidate();
        }
    }
}

fn apply<I2C, E>(matrix: &mut LedMatrix<I2C>, plan: &Plan) -> Result<(), E>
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
