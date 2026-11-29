//! The module's composite USB device: CDC serial, USB MIDI and vendor HID, each a thin
//! adapter between its endpoints and [`State::respond`].
#![no_std]

pub mod hid;
pub mod midi;

use ledmatrix_protocol::{self as protocol, Outcome, State, Transport, VERSION};
use usb_device::class_prelude::*;
use usb_device::descriptor::lang_id::LangID;
use usb_device::device::{
    StringDescriptors, UsbDevice, UsbDeviceBuilder, UsbDeviceState, UsbVidPid,
};
use usbd_serial::SerialPort;

pub const VID_PID: UsbVidPid = UsbVidPid(0x32AC, 0x0020);
pub const MANUFACTURER: &str = "Framework Computer Inc";
pub const PRODUCT: &str = "LED Matrix Input Module";
const MAX_POWER_MA: usize = 500;

/// bcdDevice: 0xJJMN for version JJ.M.N, as the stock firmware reports it.
pub const RELEASE: u16 =
    ((VERSION.major as u16) << 8) | ((VERSION.minor as u16) << 4) | VERSION.patch as u16;

pub struct Module<'a, B: UsbBus> {
    device: UsbDevice<'a, B>,
    serial: SerialPort<'a, B>,
    midi: midi::MidiPort<'a, B>,
    hid: hid::HidPort<'a, B>,
    serial_rx: protocol::serial::CommandDecoder,
    midi_rx: protocol::midi::CommandDecoder,
    hid_rx: protocol::hid::Decoder,
    /// DTR as last seen: a host opening or closing the port changes it.
    dtr: bool,
    /// The device was configured when it last left the bus's other states.
    configured: bool,
}

impl<'a, B: UsbBus> Module<'a, B> {
    pub fn new(alloc: &'a UsbBusAllocator<B>, serial_number: &'a str) -> Self {
        let serial = SerialPort::new(alloc);
        let midi = midi::MidiPort::new(alloc);
        let hid = hid::HidPort::new(alloc);
        let device = UsbDeviceBuilder::new(alloc, VID_PID)
            .strings(&[StringDescriptors::new(LangID::EN_US)
                .manufacturer(MANUFACTURER)
                .product(PRODUCT)
                .serial_number(serial_number)])
            .unwrap()
            .max_packet_size_0(64)
            .unwrap()
            .max_power(MAX_POWER_MA)
            .unwrap()
            .device_release(RELEASE)
            .composite_with_iads()
            .build();
        Module {
            device,
            serial,
            midi,
            hid,
            serial_rx: Default::default(),
            midi_rx: Default::default(),
            hid_rx: Default::default(),
            dtr: false,
            configured: false,
        }
    }

    /// The host suspended the bus while the device was configured: it is asleep. Suspend
    /// during enumeration does not count.
    pub fn host_suspended(&self) -> bool {
        self.configured && self.device.state() == UsbDeviceState::Suspend
    }

    /// Service USB and run every command that arrived. Returns true when one asked to reboot
    /// into the bootloader. Serial replies queue in the port's 128-byte buffer; a MIDI or HID
    /// reply is dropped if the host has not yet read the previous one.
    pub fn poll(&mut self, state: &mut State) -> bool {
        let Module {
            device,
            serial,
            midi,
            hid,
            serial_rx,
            midi_rx,
            hid_rx,
            dtr,
            configured,
        } = self;
        let polled = device.poll(&mut [serial, midi, hid]);
        match device.state() {
            UsbDeviceState::Suspend => {}
            s => *configured = s == UsbDeviceState::Configured,
        }
        if !polled {
            return false;
        }
        if device.state() != UsbDeviceState::Configured {
            *serial_rx = Default::default();
            *midi_rx = Default::default();
            *hid_rx = Default::default();
        }

        let mut bootloader = false;
        let mut run = |outcome: Outcome, send: &mut dyn FnMut(&[u8])| match outcome {
            Outcome::Done => {}
            Outcome::Reply(reply) => send(&reply.encode()),
            Outcome::Bootloader => bootloader = true,
        };
        let mut buf = [0u8; 64];
        // One read is one OUT packet: the stock bootloader command is matched per packet.
        if let Ok(n) = serial.read(&mut buf) {
            serial_rx.feed_packet(&buf[..n], |message| {
                run(state.respond(Transport::Serial, message), &mut |r| {
                    let _ = serial.write(&protocol::serial::encode_reply(r));
                });
            });
        }
        // After the read, so the last bytes a closing host sent still complete their message.
        if serial.dtr() != *dtr {
            *dtr = serial.dtr();
            *serial_rx = Default::default();
        }
        if let Ok(n) = midi.read(&mut buf) {
            for packet in buf[..n].as_chunks::<4>().0 {
                if let Some(message) = midi_rx.feed(*packet) {
                    run(state.respond(Transport::Midi, message), &mut |r| {
                        let _ = midi.write(&protocol::midi::encode_reply(r));
                    });
                }
            }
        }
        if let Ok(n) = hid.read(&mut buf) {
            if let Some(message) = hid_rx.feed(&buf[..n]) {
                run(state.respond(Transport::Hid, message), &mut |r| {
                    let _ = hid.write(&protocol::hid::encode_reply(r));
                });
            }
        }
        bootloader
    }
}
