//! A vendor-defined HID interface with interrupt IN and OUT endpoints; the report layout is
//! [`ledmatrix_protocol::hid`].

use ledmatrix_protocol::hid::{PACKET, REPORT_DESCRIPTOR};
use usb_device::class_prelude::*;
use usb_device::control::{Recipient, Request, RequestType};
use usb_device::Result;

const HID: u8 = 0x03;
const HID_DESCRIPTOR: u8 = 0x21;
const REPORT: u8 = 0x22;
const SET_IDLE: u8 = 0x0A;

const fn hid_descriptor() -> [u8; 7] {
    let len = REPORT_DESCRIPTOR.len() as u16;
    // bcdHID 1.11, no country code, one report descriptor.
    [0x11, 0x01, 0x00, 1, REPORT, len as u8, (len >> 8) as u8]
}

pub struct HidPort<'a, B: UsbBus> {
    interface: InterfaceNumber,
    in_ep: EndpointIn<'a, B>,
    out_ep: EndpointOut<'a, B>,
}

impl<'a, B: UsbBus> HidPort<'a, B> {
    pub fn new(alloc: &'a UsbBusAllocator<B>) -> Self {
        HidPort {
            interface: alloc.interface(),
            in_ep: alloc.interrupt(PACKET as u16, 1),
            out_ep: alloc.interrupt(PACKET as u16, 1),
        }
    }

    pub fn read(&mut self, buf: &mut [u8; PACKET]) -> Result<usize> {
        self.out_ep.read(buf)
    }

    pub fn write(&mut self, report: &[u8]) -> Result<usize> {
        self.in_ep.write(report)
    }

    fn is_mine(&self, req: &Request) -> bool {
        req.recipient == Recipient::Interface && req.index == u8::from(self.interface) as u16
    }
}

impl<B: UsbBus> UsbClass<B> for HidPort<'_, B> {
    fn get_configuration_descriptors(&self, w: &mut DescriptorWriter) -> Result<()> {
        w.interface(self.interface, HID, 0x00, 0x00)?;
        w.write(HID_DESCRIPTOR, &hid_descriptor())?;
        w.endpoint(&self.in_ep)?;
        w.endpoint(&self.out_ep)?;
        Ok(())
    }

    fn control_in(&mut self, xfer: ControlIn<B>) {
        let req = *xfer.request();
        if !self.is_mine(&req) || req.request_type != RequestType::Standard {
            return;
        }
        if req.request == Request::GET_DESCRIPTOR {
            let _ = match (req.value >> 8) as u8 {
                REPORT => xfer.accept_with_static(&REPORT_DESCRIPTOR),
                HID_DESCRIPTOR => {
                    let d = hid_descriptor();
                    xfer.accept(|buf| {
                        let out = buf.get_mut(..9).ok_or(UsbError::BufferOverflow)?;
                        out[..2].copy_from_slice(&[9, HID_DESCRIPTOR]);
                        out[2..].copy_from_slice(&d);
                        Ok(9)
                    })
                }
                _ => xfer.reject(),
            };
        }
    }

    fn control_out(&mut self, xfer: ControlOut<B>) {
        let req = *xfer.request();
        if self.is_mine(&req) && req.request_type == RequestType::Class && req.request == SET_IDLE {
            let _ = xfer.accept();
        }
    }
}
