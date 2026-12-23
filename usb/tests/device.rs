//! Drives the composite device through a simulated bus: enumeration, the descriptors a host
//! reads, and commands on each transport end to end.

use ledmatrix_protocol::command::{opcode, Command};
use ledmatrix_protocol::frame::{Frame, PIXELS};
use ledmatrix_protocol::{hid as phid, midi as pmidi, serial as pserial, Reply, State};
use ledmatrix_usb::Module;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use usb_device::bus::{PollResult, UsbBus, UsbBusAllocator};
use usb_device::endpoint::{EndpointAddress, EndpointType};
use usb_device::{UsbDirection, UsbError};

/// The bus shares its state with the test, since the allocator takes ownership of the bus.
struct Bus {
    s: &'static Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next: [u8; 2],
    eps: Vec<(EndpointAddress, EndpointType, u16, u8)>,
    setup: Option<[u8; 8]>,
    out: HashMap<u8, VecDeque<Vec<u8>>>,
    written: HashMap<u8, Vec<Vec<u8>>>,
    in_busy: u16,
    reset: bool,
}

impl UsbBus for Bus {
    fn alloc_ep(
        &mut self,
        dir: UsbDirection,
        addr: Option<EndpointAddress>,
        ty: EndpointType,
        mps: u16,
        interval: u8,
    ) -> usb_device::Result<EndpointAddress> {
        let mut s = self.s.lock().unwrap();
        let addr = addr.unwrap_or_else(|| {
            let d = (dir == UsbDirection::In) as usize;
            s.next[d] += 1;
            EndpointAddress::from_parts(s.next[d] as usize, dir)
        });
        s.eps.push((addr, ty, mps, interval));
        Ok(addr)
    }
    fn enable(&mut self) {}
    fn reset(&self) {}
    fn set_device_address(&self, _: u8) {}
    fn write(&self, ep: EndpointAddress, buf: &[u8]) -> usb_device::Result<usize> {
        let mut s = self.s.lock().unwrap();
        let bit = 1 << ep.index();
        if s.in_busy & bit != 0 {
            return Err(UsbError::WouldBlock);
        }
        s.in_busy |= bit;
        s.written
            .entry(ep.index() as u8)
            .or_default()
            .push(buf.to_vec());
        Ok(buf.len())
    }
    fn read(&self, ep: EndpointAddress, buf: &mut [u8]) -> usb_device::Result<usize> {
        let mut s = self.s.lock().unwrap();
        if ep.index() == 0 {
            if let Some(setup) = s.setup.take() {
                buf[..8].copy_from_slice(&setup);
                return Ok(8);
            }
        }
        let p = s
            .out
            .get_mut(&(ep.index() as u8))
            .and_then(|q| q.pop_front());
        let p = p.ok_or(UsbError::WouldBlock)?;
        buf[..p.len()].copy_from_slice(&p);
        Ok(p.len())
    }
    fn set_stalled(&self, _: EndpointAddress, _: bool) {}
    fn is_stalled(&self, _: EndpointAddress) -> bool {
        false
    }
    fn suspend(&self) {}
    fn resume(&self) {}
    fn poll(&self) -> PollResult {
        let mut s = self.s.lock().unwrap();
        if std::mem::take(&mut s.reset) {
            return PollResult::Reset;
        }
        let ep_setup = s.setup.is_some() as u16;
        let ep_out = s
            .out
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .fold(0, |m, (i, _)| m | 1 << i);
        let ep_in_complete = std::mem::take(&mut s.in_busy);
        if ep_setup | ep_out | ep_in_complete == 0 {
            return PollResult::None;
        }
        PollResult::Data {
            ep_out,
            ep_in_complete,
            ep_setup,
        }
    }
}

/// The host side: control transfers on endpoint 0 and packets on the others.
struct Host<'a> {
    module: Module<'a, Bus>,
    state: State,
    bus: &'static Mutex<Inner>,
}

impl Host<'_> {
    fn endpoints(&self) -> Vec<(EndpointAddress, EndpointType, u16, u8)> {
        self.bus.lock().unwrap().eps.clone()
    }

    fn pump(&mut self) -> bool {
        let mut bootloader = false;
        for _ in 0..64 {
            bootloader |= self.module.poll(&mut self.state);
        }
        bootloader
    }

    fn take_written(&self, ep: u8) -> Vec<Vec<u8>> {
        self.bus
            .lock()
            .unwrap()
            .written
            .remove(&ep)
            .unwrap_or_default()
    }

    fn control(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Vec<u8> {
        let mut setup = [request_type, request, 0, 0, 0, 0, 0, 0];
        setup[2..4].copy_from_slice(&value.to_le_bytes());
        setup[4..6].copy_from_slice(&index.to_le_bytes());
        setup[6..8].copy_from_slice(&length.to_le_bytes());
        self.take_written(0);
        self.bus.lock().unwrap().setup = Some(setup);
        self.pump();
        let data: Vec<u8> = self.take_written(0).concat();
        if request_type & 0x80 != 0 {
            // Status stage: a zero-length OUT.
            self.bus
                .lock()
                .unwrap()
                .out
                .entry(0)
                .or_default()
                .push_back(vec![]);
            self.pump();
        }
        data
    }

    fn get_descriptor(&mut self, recipient: u8, kind: u8, index: u16) -> Vec<u8> {
        self.control(0x80 | recipient, 6, (kind as u16) << 8, index, 1024)
    }

    fn send(&mut self, ep: u8, packets: &[u8], packet: usize) -> Vec<u8> {
        for p in packets.chunks(packet) {
            self.bus
                .lock()
                .unwrap()
                .out
                .entry(ep)
                .or_default()
                .push_back(p.to_vec());
        }
        self.pump();
        Vec::new()
    }
}

fn with_host(test: impl FnOnce(&mut Host)) {
    let shared: &'static Mutex<Inner> = Box::leak(Box::default());
    let alloc = Box::leak(Box::new(UsbBusAllocator::new(Bus { s: shared })));
    let module = Module::new(alloc, "TEST0000");
    let mut host = Host {
        module,
        state: State::default(),
        bus: shared,
    };
    host.bus.lock().unwrap().reset = true;
    host.pump();
    host.control(0x00, 5, 7, 0, 0); // SET_ADDRESS 7
    host.control(0x00, 9, 1, 0, 0); // SET_CONFIGURATION 1
    test(&mut host);
}

/// `(bDescriptorType, bytes after bLength and bDescriptorType)` for each descriptor.
fn split(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let len = rest[0] as usize;
        assert!(
            len >= 2 && len <= rest.len(),
            "descriptor length {len} at {}",
            bytes.len() - rest.len()
        );
        out.push((rest[1], rest[2..len].to_vec()));
        rest = &rest[len..];
    }
    out
}

const INTERFACE: u8 = 4;
const ENDPOINT: u8 = 5;
const IAD: u8 = 11;

#[derive(Debug, PartialEq)]
struct Iface {
    number: u8,
    class: (u8, u8, u8),
    /// `(address, attributes, max packet, interval, descriptor length)`
    endpoints: Vec<(u8, u8, u16, u8, usize)>,
    class_specific: Vec<(u8, Vec<u8>)>,
}

fn interfaces(config: &[u8]) -> (Vec<Vec<u8>>, Vec<Iface>) {
    let mut iads = Vec::new();
    let mut ifaces: Vec<Iface> = Vec::new();
    for (kind, body) in split(config).into_iter().skip(1) {
        match kind {
            IAD => iads.push(body),
            INTERFACE => {
                assert_eq!(body[1], 0, "no alternate settings");
                ifaces.push(Iface {
                    number: body[0],
                    class: (body[3], body[4], body[5]),
                    endpoints: Vec::new(),
                    class_specific: Vec::new(),
                });
                ifaces
                    .last_mut()
                    .unwrap()
                    .endpoints
                    .reserve(body[2] as usize);
            }
            ENDPOINT => ifaces.last_mut().unwrap().endpoints.push((
                body[0],
                body[1],
                u16::from_le_bytes([body[2], body[3]]),
                body[4],
                body.len() + 2,
            )),
            _ => ifaces.last_mut().unwrap().class_specific.push((kind, body)),
        }
    }
    (iads, ifaces)
}

#[test]
fn device_descriptor() {
    with_host(|h| {
        let d = h.get_descriptor(0, 1, 0);
        assert_eq!(d.len(), 18);
        assert_eq!(
            &d[4..8],
            &[0xEF, 0x02, 0x01, 64],
            "composite with IADs, 64-byte EP0"
        );
        assert_eq!(&d[8..12], &[0xAC, 0x32, 0x20, 0x00], "32ac:0020");
        assert_eq!(u16::from_le_bytes([d[12], d[13]]), ledmatrix_usb::RELEASE);
        assert_eq!(ledmatrix_usb::RELEASE, 0x0040, "0.4.0 as 0xJJMN");
    });
}

#[test]
fn configuration_has_cdc_midi_and_hid_with_their_endpoints() {
    with_host(|h| {
        let config = h.get_descriptor(0, 2, 0);
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
        assert_eq!(config[4], 5, "bNumInterfaces");
        assert_eq!(config[8], 250, "500 mA");
        let (iads, ifaces) = interfaces(&config);
        assert_eq!(
            iads,
            [
                vec![0, 2, 0x02, 0x02, 0x00, 0],
                vec![2, 2, 0x01, 0x01, 0x00, 0]
            ]
        );

        let classes: Vec<_> = ifaces.iter().map(|i| (i.number, i.class)).collect();
        assert_eq!(
            classes,
            [
                (0, (0x02, 0x02, 0x00)), // CDC ACM control
                (1, (0x0A, 0x00, 0x00)), // CDC data
                (2, (0x01, 0x01, 0x00)), // Audio Control
                (3, (0x01, 0x03, 0x00)), // MIDI Streaming
                (4, (0x03, 0x00, 0x00)), // HID, no boot protocol
            ]
        );
        let kinds = |i: &Iface| -> Vec<(bool, u8, u16, usize)> {
            i.endpoints
                .iter()
                .map(|e| (e.0 & 0x80 != 0, e.1, e.2, e.4))
                .collect()
        };
        assert_eq!(kinds(&ifaces[0]), [(true, 3, 8, 7)]);
        assert_eq!(kinds(&ifaces[1]), [(true, 2, 64, 7), (false, 2, 64, 7)]);
        assert_eq!(kinds(&ifaces[2]), []);
        assert_eq!(
            kinds(&ifaces[3]),
            [(false, 2, 64, 9), (true, 2, 64, 9)],
            "audio-class bulk endpoints"
        );
        assert_eq!(kinds(&ifaces[4]), [(true, 3, 64, 7), (false, 3, 64, 7)]);
        assert!(ifaces[4].endpoints.iter().all(|e| e.3 == 1), "1 ms polling");

        let mut addrs: Vec<u8> = ifaces
            .iter()
            .flat_map(|i| i.endpoints.iter().map(|e| e.0))
            .collect();
        addrs.sort();
        addrs.dedup();
        assert_eq!(addrs.len(), 7, "every endpoint has its own address");

        // Audio Control header names the streaming interface; the streaming header's total
        // covers its class-specific and endpoint descriptors.
        assert_eq!(
            ifaces[2].class_specific,
            [(0x24, vec![0x01, 0x00, 0x01, 9, 0, 1, 3])]
        );
        let ms = &ifaces[3];
        let total: usize = ms
            .class_specific
            .iter()
            .map(|d| d.1.len() + 2)
            .sum::<usize>()
            + ms.endpoints.iter().map(|e| e.4).sum::<usize>();
        assert_eq!(&ms.class_specific[0].1[..3], &[0x01, 0x00, 0x01]);
        assert_eq!(
            u16::from_le_bytes([ms.class_specific[0].1[3], ms.class_specific[0].1[4]]) as usize,
            total
        );
        let jacks: Vec<_> = ms.class_specific[1..5]
            .iter()
            .map(|d| (d.1[0], d.1[1], d.1[2]))
            .collect();
        assert_eq!(jacks, [(2, 1, 1), (2, 2, 2), (3, 1, 3), (3, 2, 4)]);
        assert_eq!(
            &ms.class_specific[5..],
            &[(0x25, vec![1, 1, 1]), (0x25, vec![1, 1, 3])]
        );

        // HID descriptor: one report descriptor of the length GET_DESCRIPTOR returns.
        let [(0x21, hid)] = &ifaces[4].class_specific[..] else {
            panic!("{:?}", ifaces[4].class_specific)
        };
        let report = h.get_descriptor(1, 0x22, 4);
        assert_eq!(report, phid::REPORT_DESCRIPTOR);
        assert_eq!(&hid[..5], &[0x11, 0x01, 0, 1, 0x22]);
        assert_eq!(u16::from_le_bytes([hid[5], hid[6]]) as usize, report.len());
        assert_eq!(
            h.get_descriptor(1, 0x21, 4),
            [&[9u8, 0x21][..], hid].concat()
        );
    });
}

#[test]
fn hid_report_descriptor_parses_to_the_documented_reports() {
    let rd = hidreport::ReportDescriptor::try_from(&phid::REPORT_DESCRIPTOR[..]).expect("parses");
    fn sizes(reports: &[impl hidreport::Report]) -> Vec<(Option<u8>, usize)> {
        reports
            .iter()
            .map(|r| (r.report_id().map(u8::from), r.size_in_bytes()))
            .collect()
    }
    assert_eq!(sizes(rd.input_reports()), [(None, phid::INPUT_LEN)]);
    assert_eq!(sizes(rd.output_reports()), [(None, phid::OUTPUT_LEN)]);
}

fn ep(h: &Host, ty: EndpointType, dir: UsbDirection, nth: usize) -> u8 {
    h.endpoints()
        .into_iter()
        .filter(|e| e.1 == ty && e.0.direction() == dir && e.0.index() != 0)
        .nth(nth)
        .unwrap()
        .0
        .index() as u8
}

/// `(OUT, IN)` endpoint numbers of the CDC data, MIDI and HID interfaces.
fn serial_eps(h: &Host) -> (u8, u8) {
    (
        ep(h, EndpointType::Bulk, UsbDirection::Out, 0),
        ep(h, EndpointType::Bulk, UsbDirection::In, 0),
    )
}
fn midi_eps(h: &Host) -> (u8, u8) {
    (
        ep(h, EndpointType::Bulk, UsbDirection::Out, 1),
        ep(h, EndpointType::Bulk, UsbDirection::In, 1),
    )
}
fn hid_eps(h: &Host) -> (u8, u8) {
    (
        ep(h, EndpointType::Interrupt, UsbDirection::Out, 0),
        ep(h, EndpointType::Interrupt, UsbDirection::In, 1),
    )
}

fn frame() -> Frame {
    Frame::from_codes(std::array::from_fn::<u8, PIXELS, _>(|i| i as u8))
}

fn serial(message: &[u8]) -> Vec<u8> {
    pserial::encode::<512>(message).to_vec()
}

fn sysex_usb(message: &[u8]) -> Vec<u8> {
    pmidi::to_usb::<512>(&pmidi::encode_sysex::<{ pmidi::MAX_COMMAND_SYSEX }>(
        message,
    ))
    .to_vec()
}

#[test]
fn serial_draws_and_answers_in_its_framing() {
    with_host(|h| {
        let (out, inp) = serial_eps(h);
        h.send(out, &serial(&Command::Draw(frame()).encode()), 64);
        assert_eq!(h.state.frame, frame());
        let mut both = serial(&[opcode::SET_BRIGHTNESS, 99]);
        both.extend_from_slice(&serial(&[opcode::GET_BRIGHTNESS]));
        h.send(out, &both, 64);
        assert_eq!(
            h.take_written(inp).concat(),
            pserial::encode_reply(&[opcode::GET_BRIGHTNESS, 99]).to_vec()
        );
    });
}

#[test]
fn only_serial_reaches_the_bootloader() {
    with_host(|h| {
        let (s, m, d) = (serial_eps(h).0, midi_eps(h).0, hid_eps(h).0);
        let mut send = |ep: u8, bytes: &[u8]| {
            for p in bytes.chunks(64) {
                h.bus
                    .lock()
                    .unwrap()
                    .out
                    .entry(ep)
                    .or_default()
                    .push_back(p.to_vec());
            }
            h.pump()
        };
        assert!(send(s, &serial(&[opcode::BOOTLOADER])));
        assert!(
            send(s, &[0x32, 0xAC, 0x02, 0x00]),
            "the stock tools' bootloader command"
        );
        assert!(!send(s, &[0x32, 0xAC, 0x05, 0x00]), "stock panic: ignored");
        assert!(!send(m, &sysex_usb(&[opcode::BOOTLOADER])));
        assert!(!send(d, &phid::encode_command(&[opcode::BOOTLOADER])));
    });
}

#[test]
fn midi_draws_and_answers_in_sysex() {
    with_host(|h| {
        let (out, inp) = midi_eps(h);
        h.send(out, &sysex_usb(&Command::Draw(frame()).encode()), 64);
        assert_eq!(h.state.frame, frame());

        h.send(out, &sysex_usb(&[opcode::GET_VERSION]), 64);
        let reply = h.take_written(inp).concat();
        assert_eq!(
            reply,
            pmidi::encode_reply(&Reply::Version(ledmatrix_protocol::VERSION).encode()).to_vec()
        );

        h.send(out, &sysex_usb(&[opcode::BOOTLOADER]), 64);
        let refused = pmidi::encode_reply(&[opcode::ERROR, 3, opcode::BOOTLOADER]);
        assert_eq!(h.take_written(inp).concat(), refused.to_vec());
    });
}

#[test]
fn hid_draws_in_one_report_and_answers_in_one_input_report() {
    with_host(|h| {
        let (out, inp) = hid_eps(h);
        h.send(
            out,
            &phid::encode_command(&Command::Draw(frame()).encode()),
            64,
        );
        assert_eq!(h.state.frame, frame());

        h.send(out, &phid::encode_command(&[opcode::GET_BRIGHTNESS]), 64);
        assert_eq!(
            h.take_written(inp),
            [phid::encode_reply(&[opcode::GET_BRIGHTNESS, 51]).to_vec()]
        );
    });
}

#[test]
fn reopening_the_serial_port_drops_a_half_received_frame() {
    with_host(|h| {
        let (out, inp) = serial_eps(h);
        let line_state = |h: &mut Host, dtr: u16| h.control(0x21, 0x22, dtr, 0, 0);
        line_state(h, 1);
        h.send(out, &serial(&Command::Draw(frame()).encode())[..100], 64);
        line_state(h, 0);
        line_state(h, 1);
        h.send(out, &serial(&[opcode::GET_BRIGHTNESS]), 64);
        assert_eq!(
            h.take_written(inp).concat(),
            pserial::encode_reply(&[opcode::GET_BRIGHTNESS, 51]).to_vec()
        );
        assert_eq!(h.state.frame, Frame::BLACK);
    });
}

#[test]
fn closing_the_port_right_after_a_frame_keeps_the_frame() {
    with_host(|h| {
        let (out, _) = serial_eps(h);
        h.control(0x21, 0x22, 1, 0, 0);
        let wire = serial(&Command::Draw(frame()).encode());
        let (head, tail) = wire.split_at(wire.len() / 64 * 64);
        h.send(out, head, 64);
        // The last packet and the close arrive in the same poll.
        let mut s = h.bus.lock().unwrap();
        s.out.entry(out).or_default().push_back(tail.to_vec());
        s.setup = Some([0x21, 0x22, 0, 0, 0, 0, 0, 0]);
        drop(s);
        h.pump();
        assert_eq!(h.state.frame, frame());
    });
}

/// Sends 60 distinct draws in a row, each `packets` OUT packets long, and checks each lands.
fn sixty_draws(eps: fn(&Host) -> (u8, u8), encode: fn(&[u8]) -> Vec<u8>, packets: usize) {
    with_host(|h| {
        let out = eps(h).0;
        for k in 0..60 {
            let frame = Frame::from_codes(std::array::from_fn(|i| (i * 7 + k * 13) as u8));
            let bytes = encode(&Command::Draw(frame.clone()).encode());
            assert_eq!(bytes.len().div_ceil(64), packets);
            h.send(out, &bytes, 64);
            assert_eq!(h.state.frame, frame, "draw {k}");
        }
    });
}

#[test]
fn sixty_serial_draws_of_five_bulk_packets_each() {
    sixty_draws(serial_eps, serial, 5);
}

#[test]
fn sixty_midi_draws_of_eight_bulk_packets_each() {
    sixty_draws(midi_eps, sysex_usb, 8);
}

#[test]
fn sixty_hid_draws_of_five_interrupt_packets_each() {
    sixty_draws(hid_eps, |m| phid::encode_command(m).to_vec(), 5);
}
