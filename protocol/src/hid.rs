//! The HID transport: a vendor-defined interface with one output and one input report, no
//! report IDs.
//!
//! The output report holds one command, zero-padded to [`MAX_COMMAND`] bytes, so a whole draw
//! is one report. The input report holds one reply, zero-padded to 64 bytes. Full-speed
//! interrupt packets carry 64 bytes, so an output report travels as several packets; the
//! device reassembles it here.

use crate::command::{MAX_COMMAND, MAX_REPLY};

pub const PACKET: usize = 64;
pub const OUTPUT_LEN: usize = MAX_COMMAND;
pub const INPUT_LEN: usize = PACKET;
pub const USAGE_PAGE: u16 = 0xFF4C;

const _: () = assert!(MAX_REPLY <= INPUT_LEN && INPUT_LEN < 256 && OUTPUT_LEN < 1 << 16);

#[rustfmt::skip]
pub const REPORT_DESCRIPTOR: [u8; 28] = [
    0x06, USAGE_PAGE as u8, (USAGE_PAGE >> 8) as u8, // Usage Page (vendor)
    0x09, 0x01,                     // Usage (1)
    0xA1, 0x01,                     // Collection (Application)
    0x15, 0x00,                     //   Logical Minimum (0)
    0x26, 0xFF, 0x00,               //   Logical Maximum (255)
    0x75, 0x08,                     //   Report Size (8)
    0x96, OUTPUT_LEN as u8, (OUTPUT_LEN >> 8) as u8, //   Report Count
    0x09, 0x02,                     //   Usage (2)
    0x91, 0x02,                     //   Output (Data, Variable, Absolute)
    0x95, INPUT_LEN as u8,          //   Report Count
    0x09, 0x03,                     //   Usage (3)
    0x81, 0x02,                     //   Input (Data, Variable, Absolute)
    0xC0,                           // End Collection
];

/// The output report for a command, as a host writes it.
pub fn encode_command(command: &[u8]) -> [u8; OUTPUT_LEN] {
    let mut out = [0u8; OUTPUT_LEN];
    out[..command.len()].copy_from_slice(command);
    out
}

pub fn encode_reply(reply: &[u8]) -> [u8; INPUT_LEN] {
    let mut out = [0u8; INPUT_LEN];
    out[..reply.len()].copy_from_slice(reply);
    out
}

/// Reassembles output reports from interrupt OUT packets.
pub struct Decoder {
    report: [u8; OUTPUT_LEN],
    have: usize,
}

impl Decoder {
    pub const fn new() -> Self {
        Decoder {
            report: [0; OUTPUT_LEN],
            have: 0,
        }
    }

    /// Feed one packet; returns the report it completes. A packet shorter than 64 bytes ends
    /// its report, as it ends a USB transfer, and the rest of the report reads as zero.
    pub fn feed(&mut self, packet: &[u8]) -> Option<&[u8]> {
        let take = packet.len().min(OUTPUT_LEN - self.have);
        self.report[self.have..self.have + take].copy_from_slice(&packet[..take]);
        self.have += take;
        if self.have < OUTPUT_LEN && packet.len() == PACKET {
            return None;
        }
        self.report[self.have..].fill(0);
        self.have = 0;
        Some(&self.report)
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::command::Command;
    use crate::frame::{Frame, PIXELS};
    use std::vec::Vec;

    fn feed_report(d: &mut Decoder, report: &[u8]) -> Vec<Vec<u8>> {
        report
            .chunks(PACKET)
            .filter_map(|p| d.feed(p).map(|m| m.to_vec()))
            .collect()
    }

    fn draw() -> Vec<u8> {
        let codes = core::array::from_fn::<u8, PIXELS, _>(|i| (i * 3) as u8);
        Command::Draw(Frame::from_codes(codes)).encode().to_vec()
    }

    #[test]
    fn a_draw_is_one_report() {
        let msg = draw();
        assert_eq!(msg.len(), OUTPUT_LEN);
        let got = feed_report(&mut Decoder::new(), &encode_command(&msg));
        assert_eq!(got, [msg]);
    }

    #[test]
    fn a_short_command_is_padded_and_decodes() {
        let got = feed_report(&mut Decoder::new(), &encode_command(&[1, 200]));
        assert_eq!(got.len(), 1);
        assert_eq!(Command::decode(&got[0]), Ok(Command::SetBrightness(200)));
    }

    #[test]
    fn a_short_packet_ends_the_report_zero_padded() {
        let mut d = Decoder::new();
        let mut want = [0u8; OUTPUT_LEN];
        want[0] = 2;
        assert_eq!(d.feed(&[2]), Some(&want[..]));
        let report = encode_command(&draw());
        assert_eq!(d.feed(&report[..PACKET]), None);
        let cut = d.feed(&report[PACKET..PACKET + 10]).unwrap();
        assert!(cut[PACKET + 10..].iter().all(|&b| b == 0));
        assert_eq!(feed_report(&mut d, &report), [draw()]);
    }

    #[test]
    fn reply_report_layout() {
        assert_eq!(&encode_reply(&[3, 51])[..3], &[3, 51, 0]);
    }
}
