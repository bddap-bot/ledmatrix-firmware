//! The MIDI transport: one command or reply per system-exclusive message.
//!
//! `F0 7D <message packed into 7-bit bytes> F7`. 0x7D is the manufacturer ID MIDI reserves
//! for non-commercial use. Packing: each group of up to 7 message bytes becomes a leading byte
//! holding their top bits (bit `i` is the top bit of the group's byte `i`) followed by the
//! group's bytes with the top bit cleared, so `n` bytes take `n + ceil(n / 7)`.
//!
//! On USB, MIDI travels as 4-byte event packets (USB MIDI 1.0, section 4): byte 0 is the cable
//! number (0 here) and a code index: 0x4 for three bytes of a SysEx that continues, 0x5, 0x6
//! or 0x7 for the last one, two or three bytes.

use crate::command::{MAX_COMMAND, MAX_REPLY};
use crate::Bytes;

pub const START: u8 = 0xF0;
pub const END: u8 = 0xF7;
pub const MANUFACTURER: u8 = 0x7D;

pub const fn packed_len(n: usize) -> usize {
    n + n.div_ceil(7)
}

pub const fn sysex_len(n: usize) -> usize {
    3 + packed_len(n)
}

/// Event packets needed for a SysEx message of `n` raw bytes.
pub const fn usb_len(n: usize) -> usize {
    4 * n.div_ceil(3)
}

pub const MAX_COMMAND_SYSEX: usize = sysex_len(MAX_COMMAND);
pub const MAX_REPLY_SYSEX: usize = sysex_len(MAX_REPLY);
pub const MAX_REPLY_USB: usize = usb_len(MAX_REPLY_SYSEX);

/// The whole SysEx message for `message`, as a host's MIDI API sends it.
pub fn encode_sysex<const N: usize>(message: &[u8]) -> Bytes<N> {
    let mut out = Bytes::new();
    out.push(START);
    out.push(MANUFACTURER);
    for group in message.chunks(7) {
        let tops = group
            .iter()
            .enumerate()
            .fold(0u8, |t, (i, &b)| t | ((b >> 7) << i));
        out.push(tops);
        group.iter().for_each(|&b| out.push(b & 0x7F));
    }
    out.push(END);
    out
}

/// Parse a complete SysEx message back into the bytes it carries.
pub fn decode_sysex<const N: usize>(sysex: &[u8]) -> Option<Bytes<N>> {
    let [START, MANUFACTURER, packed @ .., END] = sysex else {
        return None;
    };
    let mut out = Bytes::new();
    for group in packed.chunks(8) {
        let (&tops, data) = group.split_first()?;
        if data.is_empty() || group.iter().any(|&b| b & 0x80 != 0) {
            return None;
        }
        for (i, &b) in data.iter().enumerate() {
            if out.len() == N {
                return None;
            }
            out.push(b | (((tops >> i) & 1) << 7));
        }
    }
    Some(out)
}

/// `sysex` cut into USB MIDI event packets on cable 0.
pub fn to_usb<const N: usize>(sysex: &[u8]) -> Bytes<N> {
    let mut out = Bytes::new();
    let mut chunks = sysex.chunks(3).peekable();
    while let Some(c) = chunks.next() {
        let cin = match (chunks.peek().is_some(), c.len()) {
            (true, _) => 0x4,
            (false, n) => 0x4 + n as u8,
        };
        out.push(cin);
        out.extend(c);
        (c.len()..3).for_each(|_| out.push(0));
    }
    out
}

pub fn encode_reply(reply: &[u8]) -> Bytes<MAX_REPLY_USB> {
    to_usb(&encode_sysex::<MAX_REPLY_SYSEX>(reply))
}

/// Reassembles SysEx messages from USB MIDI event packets and unpacks them.
pub struct Decoder<const S: usize, const N: usize> {
    sysex: Bytes<S>,
    overflow: bool,
    message: Bytes<N>,
}

/// The firmware's decoder: commands.
pub type CommandDecoder = Decoder<MAX_COMMAND_SYSEX, MAX_COMMAND>;

impl<const S: usize, const N: usize> Decoder<S, N> {
    pub const fn new() -> Self {
        Decoder {
            sysex: Bytes::new(),
            overflow: false,
            message: Bytes::new(),
        }
    }

    /// Feed one 4-byte event packet; returns the message a SysEx of ours completes.
    /// Everything else, other manufacturers' SysEx and malformed ones included, is ignored.
    pub fn feed(&mut self, packet: [u8; 4]) -> Option<&[u8]> {
        let take = match packet[0] & 0x0F {
            0x4 | 0x7 => 3,
            0x6 => 2,
            0x5 => 1,
            _ => return None,
        };
        let bytes = &packet[1..=take];
        if bytes[0] == START {
            self.sysex = Bytes::new();
            self.overflow = false;
        }
        for &b in bytes {
            if self.sysex.len() == S {
                self.overflow = true;
            } else {
                self.sysex.push(b);
            }
        }
        if packet[0] & 0x0F == 0x4 {
            return None;
        }
        let sysex = core::mem::take(&mut self.sysex);
        if self.overflow {
            return None;
        }
        self.message = decode_sysex::<N>(&sysex)?;
        Some(self.message.as_slice())
    }
}

impl<const S: usize, const N: usize> Default for Decoder<S, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::command::Command;
    use crate::frame::{Frame, MAX_CODE, PIXELS};
    use std::{vec, vec::Vec};

    fn draw() -> Vec<u8> {
        let mut codes = [MAX_CODE; PIXELS];
        codes[1] = 0;
        Command::Draw(Frame::from_codes(codes)).encode().to_vec()
    }

    fn through_usb(message: &[u8]) -> Vec<Vec<u8>> {
        let sysex = encode_sysex::<MAX_COMMAND_SYSEX>(message);
        let usb = to_usb::<{ usb_len(MAX_COMMAND_SYSEX) }>(&sysex);
        let mut d = CommandDecoder::new();
        usb.chunks(4)
            .filter_map(|p| d.feed(p.try_into().unwrap()).map(|m| m.to_vec()))
            .collect()
    }

    #[test]
    fn every_byte_value_survives_packing() {
        let all: Vec<u8> = (0..=255).collect();
        for n in [0, 1, 6, 7, 8, 14, 15, 193] {
            let msg: Vec<u8> = all.iter().cycle().skip(120).take(n).copied().collect();
            let sysex = encode_sysex::<512>(&msg);
            assert_eq!(sysex.len(), sysex_len(n));
            assert!(sysex[1..sysex.len() - 1].iter().all(|&b| b < 0x80));
            assert_eq!(decode_sysex::<256>(&sysex).unwrap().as_slice(), &msg[..]);
        }
    }

    #[test]
    fn packing_layout() {
        assert_eq!(
            encode_sysex::<16>(&[0x81, 0x02, 0xFF]).as_slice(),
            &[0xF0, 0x7D, 0b101, 0x01, 0x02, 0x7F, 0xF7]
        );
    }

    #[test]
    fn a_draw_crosses_usb_whole() {
        let msg = draw();
        assert_eq!(through_usb(&msg), [msg]);
    }

    #[test]
    fn every_end_length_round_trips() {
        for n in 1..=9 {
            let msg: Vec<u8> = (0..n).map(|i| 0x80 | i as u8).collect();
            assert_eq!(through_usb(&msg), [msg], "n {n}");
        }
    }

    #[test]
    fn usb_packet_layout() {
        let usb = to_usb::<16>(&[0xF0, 0x7D, 0x00, 0x02, 0xF7]);
        assert_eq!(
            usb.as_slice(),
            &[0x04, 0xF0, 0x7D, 0x00, 0x06, 0x02, 0xF7, 0x00]
        );
        let usb = to_usb::<16>(&[0xF0, 0x7D, 0xF7]);
        assert_eq!(usb.as_slice(), &[0x07, 0xF0, 0x7D, 0xF7]);
    }

    #[test]
    fn foreign_malformed_and_oversized_sysex_are_ignored() {
        let mut d = CommandDecoder::new();
        let mut feed_all = |sysex: &[u8]| -> Vec<Vec<u8>> {
            to_usb::<1024>(sysex)
                .chunks(4)
                .filter_map(|p| d.feed(p.try_into().unwrap()).map(|m| m.to_vec()))
                .collect()
        };
        assert!(feed_all(&[0xF0, 0x41, 0x10, 0xF7]).is_empty());
        assert_eq!(
            feed_all(&[0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]),
            Vec::<Vec<u8>>::new(),
            "universal identity request"
        );
        assert_eq!(
            feed_all(&[0xF0, 0x7D, 0x00, 0x80]),
            Vec::<Vec<u8>>::new(),
            "cut off by a status byte"
        );
        let mut huge = vec![0xF0, 0x7D];
        huge.extend(std::iter::repeat_n(0, 600));
        huge.push(0xF7);
        assert!(feed_all(&huge).is_empty());
        assert_eq!(feed_all(&encode_sysex::<16>(&[2])), [vec![2]]);
    }

    #[test]
    fn channel_messages_are_ignored() {
        let mut d = CommandDecoder::new();
        assert_eq!(d.feed([0x09, 0x90, 60, 100]), None);
    }
}
