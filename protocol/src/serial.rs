//! The CDC serial port's framing: `4C 4D <length: u16 little-endian> <message>`, both ways.
//!
//! The length makes a frame independent of how the byte stream is cut into USB packets.
//! Bytes that do not start a header are skipped until the next one.
//!
//! The stock firmware's bootloader command is accepted too, in the stock firmware's own terms:
//! a USB packet holding just `32 AC 02` (its tools add a `00`) while no frame is in progress.
//! Matching whole packets keeps those bytes inside pixel data from rebooting the module.

use crate::command::{opcode, MAX_COMMAND, MAX_REPLY};
use crate::Bytes;

pub const MAGIC: [u8; 2] = *b"LM";
pub const HEADER: usize = 4;
/// The stock framing, `32 AC <opcode> [args]`, of the one command it shares with this one.
pub const STOCK_BOOTLOADER: [u8; 3] = [0x32, 0xAC, opcode::BOOTLOADER];

pub fn encode<const N: usize>(message: &[u8]) -> Bytes<N> {
    let mut out = Bytes::new();
    out.extend(&MAGIC);
    out.extend(&(message.len() as u16).to_le_bytes());
    out.extend(message);
    out
}

pub fn encode_reply(reply: &[u8]) -> Bytes<{ HEADER + MAX_REPLY }> {
    encode(reply)
}

/// Splits a byte stream into messages of at most `N` bytes.
pub struct Decoder<const N: usize> {
    header: [u8; HEADER],
    have: usize,
    len: usize,
    body: [u8; N],
}

pub type CommandDecoder = Decoder<MAX_COMMAND>;

impl<const N: usize> Decoder<N> {
    pub const fn new() -> Self {
        Decoder {
            header: [0; HEADER],
            have: 0,
            len: 0,
            body: [0; N],
        }
    }

    /// Feed one USB packet; `each` gets every message it completes, in order.
    pub fn feed_packet(&mut self, packet: &[u8], mut each: impl FnMut(&[u8])) {
        let stock = packet.len() <= STOCK_BOOTLOADER.len() + 1
            && packet.starts_with(&STOCK_BOOTLOADER)
            && packet[STOCK_BOOTLOADER.len()..].iter().all(|&b| b == 0);
        if self.have == 0 && stock {
            return each(&STOCK_BOOTLOADER[2..]);
        }
        for &b in packet {
            if let Some(message) = self.feed(b) {
                each(message);
            }
        }
    }

    fn feed(&mut self, byte: u8) -> Option<&[u8]> {
        if self.have < HEADER {
            self.header[self.have] = byte;
            self.have += 1;
            if self.have <= MAGIC.len() && byte != MAGIC[self.have - 1] {
                self.resync();
            } else if self.have == HEADER {
                self.len = u16::from_le_bytes([self.header[2], self.header[3]]) as usize;
                if self.len == 0 || self.len > N {
                    self.resync();
                }
            }
            return None;
        }
        self.body[self.have - HEADER] = byte;
        self.have += 1;
        if self.have - HEADER == self.len {
            self.have = 0;
            return Some(&self.body[..self.len]);
        }
        None
    }

    /// Drop the first byte of a rejected header and search again in the rest, so a header
    /// starting inside it is not lost.
    fn resync(&mut self) {
        let (rest, n) = (self.header, self.have);
        self.have = 0;
        for &b in &rest[1..n] {
            self.feed(b);
        }
    }
}

impl<const N: usize> Default for Decoder<N> {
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
    use std::{vec, vec::Vec};

    fn decode(d: &mut CommandDecoder, packets: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for p in packets {
            d.feed_packet(p, |m| out.push(m.to_vec()));
        }
        out
    }

    fn decode_all(stream: &[u8]) -> Vec<Vec<u8>> {
        decode(
            &mut CommandDecoder::new(),
            &stream.chunks(64).collect::<Vec<_>>(),
        )
    }

    fn frame(m: &[u8]) -> Vec<u8> {
        encode::<{ HEADER + MAX_COMMAND }>(m).to_vec()
    }

    fn draw() -> Vec<u8> {
        let mut codes = [0u8; PIXELS];
        codes
            .iter_mut()
            .enumerate()
            .for_each(|(i, c)| *c = (i % 32) as u8);
        Command::Draw(Frame::from_codes(codes)).encode().to_vec()
    }

    #[test]
    fn a_frame_longer_than_a_usb_packet_arrives_whole_in_any_split() {
        let msg = draw();
        let wire = frame(&msg);
        assert!(wire.len() > 64);
        for chunk in [1, 7, 63, 64] {
            let got = decode(
                &mut CommandDecoder::new(),
                &wire.chunks(chunk).collect::<Vec<_>>(),
            );
            assert_eq!(got, std::slice::from_ref(&msg), "chunk {chunk}");
        }
    }

    #[test]
    fn back_to_back_messages_in_one_packet_all_arrive() {
        let mut stream = frame(&[1, 9]);
        stream.extend_from_slice(&frame(&[3]));
        stream.extend_from_slice(&frame(&draw()));
        assert_eq!(decode_all(&stream), [vec![1, 9], vec![3], draw()]);
    }

    #[test]
    fn garbage_and_bad_lengths_are_skipped() {
        let mut stream = vec![0x00, b'L', b'L', b'M', 0xFF, 0xFF]; // oversize length
        stream.extend_from_slice(b"LM\0\0"); // empty message
        stream.extend_from_slice(b"LML"); // header cut short by a new magic
        stream.extend_from_slice(&frame(&[3]));
        assert_eq!(decode_all(&stream), [vec![3]]);
    }

    #[test]
    fn the_stock_tools_bootloader_packet_is_accepted() {
        // inputmodule-control, the Python tools and the web tool all write exactly this.
        let mut d = CommandDecoder::new();
        let ours = frame(&[3]);
        let got = decode(
            &mut d,
            &[&ours, &[0x32, 0xAC, 0x02, 0x00], &[0x32, 0xAC, 0x02], &ours],
        );
        assert_eq!(
            got,
            [
                vec![3],
                vec![opcode::BOOTLOADER],
                vec![opcode::BOOTLOADER],
                vec![3]
            ]
        );
    }

    #[test]
    fn stock_bootloader_bytes_inside_other_data_do_nothing() {
        let mut d = CommandDecoder::new();
        let mut col = vec![0x32, 0xAC, 0x07, 0x00];
        col.extend_from_slice(&[50, 0x32, 0xAC, 0x02, 0x00, 7]);
        assert!(
            decode(&mut d, &[&col]).is_empty(),
            "a stock column draw holding 32 AC 02"
        );
        let half = frame(&draw());
        assert!(decode(&mut d, &[&half[..64]]).is_empty());
        assert!(
            decode(&mut d, &[&[0x32, 0xAC, 0x02, 0x00]]).is_empty(),
            "mid-frame"
        );
    }

    #[test]
    fn other_stock_commands_are_ignored() {
        let stock: [&[u8]; 4] = [
            &[0x32, 0xAC, 0x00, 0x40], // brightness
            &[0x32, 0xAC, 0x01, 0x05], // pattern
            &[0x32, 0xAC, 0x03, 0x01], // sleep
            &[0x32, 0xAC, 0x20],       // version
        ];
        let mut d = CommandDecoder::new();
        assert!(decode(&mut d, &stock).is_empty());
        assert_eq!(decode(&mut d, &[&frame(&[3])]), [vec![3]]);
    }

    #[test]
    fn replies_frame_the_same_way() {
        let wire = encode_reply(&[2, 51]);
        assert_eq!(wire.as_slice(), &[b'L', b'M', 2, 0, 2, 51]);
        let mut d = Decoder::<MAX_REPLY>::new();
        let mut got = Vec::new();
        d.feed_packet(&wire, |m| got.push(m.to_vec()));
        assert_eq!(got, [vec![2, 51]]);
    }
}
