//! Commands and replies as bytes, independent of the transport that carries them.
//!
//! A command is an opcode byte followed by its fixed-size argument. Bytes after the argument
//! are ignored, so a transport may pad (HID reports have fixed sizes). A reply starts with the
//! opcode it answers, or [`opcode::ERROR`].

use crate::frame::{Frame, PIXELS};
use crate::Bytes;

pub mod opcode {
    pub const SET_BRIGHTNESS: u8 = 0x01;
    /// The stock firmware's number too, so its tools' bootloader command still works.
    pub const BOOTLOADER: u8 = 0x02;
    pub const GET_BRIGHTNESS: u8 = 0x03;
    pub const GET_VERSION: u8 = 0x04;
    pub const DRAW: u8 = 0x05;
    pub const ERROR: u8 = 0x7F;
}

/// The longest command: a draw.
pub const MAX_COMMAND: usize = 1 + PIXELS;
/// The longest reply: a version.
pub const MAX_REPLY: usize = 6;

// No allocator to box the frame into, and a command is moved once.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Command {
    /// Global brightness, 0–255; scales the driver's current, not the pixel codes.
    SetBrightness(u8),
    GetBrightness,
    GetVersion,
    /// Reboot into the RP2040's ROM UF2 bootloader.
    Bootloader,
    /// Show a whole frame: one code per pixel.
    Draw(Frame),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ErrorCode {
    UnknownOpcode = 1,
    /// Fewer bytes than the opcode's argument needs, or none at all.
    Truncated = 2,
    /// The command exists but not on this transport.
    NotPermitted = 3,
}

/// An error and the opcode of the command that caused it (0 when there was none).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error {
    pub code: ErrorCode,
    pub opcode: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
    pub pre_release: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reply {
    Brightness(u8),
    Version(Version),
    Error(Error),
}

impl Command {
    pub fn decode(bytes: &[u8]) -> Result<Command, Error> {
        let (&op, arg) = bytes.split_first().ok_or(Error {
            code: ErrorCode::Truncated,
            opcode: 0,
        })?;
        let need = |n: usize| {
            arg.get(..n).ok_or(Error {
                code: ErrorCode::Truncated,
                opcode: op,
            })
        };
        Ok(match op {
            opcode::SET_BRIGHTNESS => Command::SetBrightness(need(1)?[0]),
            opcode::GET_BRIGHTNESS => Command::GetBrightness,
            opcode::GET_VERSION => Command::GetVersion,
            opcode::BOOTLOADER => Command::Bootloader,
            opcode::DRAW => Command::Draw(Frame::from_codes(need(PIXELS)?.try_into().unwrap())),
            _ => {
                return Err(Error {
                    code: ErrorCode::UnknownOpcode,
                    opcode: op,
                })
            }
        })
    }

    pub fn encode(&self) -> Bytes<MAX_COMMAND> {
        let mut out = Bytes::new();
        match self {
            Command::SetBrightness(b) => out.extend(&[opcode::SET_BRIGHTNESS, *b]),
            Command::GetBrightness => out.push(opcode::GET_BRIGHTNESS),
            Command::GetVersion => out.push(opcode::GET_VERSION),
            Command::Bootloader => out.push(opcode::BOOTLOADER),
            Command::Draw(frame) => {
                out.push(opcode::DRAW);
                out.extend(frame.codes());
            }
        }
        out
    }
}

impl Reply {
    pub fn encode(&self) -> Bytes<MAX_REPLY> {
        let mut out = Bytes::new();
        match *self {
            Reply::Brightness(b) => out.extend(&[opcode::GET_BRIGHTNESS, b]),
            Reply::Version(v) => out.extend(&[
                opcode::GET_VERSION,
                v.major,
                v.minor,
                v.patch,
                v.pre_release as u8,
                u8::BITS as u8,
            ]),
            Reply::Error(e) => out.extend(&[opcode::ERROR, e.code as u8, e.opcode]),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PIXELS;

    fn every_command() -> [Command; 5] {
        let mut codes = [0u8; PIXELS];
        codes[0] = u8::MAX;
        codes[PIXELS - 1] = 3;
        [
            Command::SetBrightness(200),
            Command::GetBrightness,
            Command::GetVersion,
            Command::Bootloader,
            Command::Draw(Frame::from_codes(codes)),
        ]
    }

    #[test]
    fn commands_round_trip() {
        for c in every_command() {
            assert_eq!(Command::decode(&c.encode()), Ok(c));
        }
    }

    #[test]
    fn a_draw_is_the_opcode_then_the_codes_as_they_are() {
        let codes: [u8; PIXELS] = core::array::from_fn(|i| (i * 5) as u8);
        let wire = Command::Draw(Frame::from_codes(codes)).encode();
        assert_eq!(wire[0], opcode::DRAW);
        assert_eq!(&wire[1..], &codes[..]);
    }

    #[test]
    fn padding_after_a_command_is_ignored() {
        for c in every_command() {
            let mut padded = [0u8; MAX_COMMAND + 10];
            padded[..c.encode().len()].copy_from_slice(&c.encode());
            assert_eq!(Command::decode(&padded), Ok(c));
        }
    }

    #[test]
    fn short_and_unknown_commands_are_errors() {
        let truncated = |opcode| {
            Err(Error {
                code: ErrorCode::Truncated,
                opcode,
            })
        };
        assert_eq!(Command::decode(&[]), truncated(0));
        assert_eq!(
            Command::decode(&[opcode::SET_BRIGHTNESS]),
            truncated(opcode::SET_BRIGHTNESS)
        );
        assert_eq!(
            Command::decode(&[opcode::DRAW; MAX_COMMAND - 1]),
            truncated(5)
        );
        for op in [0x00, 0x06, 0x20, 0x32, 0xFF] {
            assert_eq!(
                Command::decode(&[op, 0, 0]),
                Err(Error {
                    code: ErrorCode::UnknownOpcode,
                    opcode: op
                })
            );
        }
    }

    #[test]
    fn reply_layouts() {
        let v = Version {
            major: 1,
            minor: 2,
            patch: 3,
            pre_release: true,
        };
        assert_eq!(
            Reply::Brightness(7).encode().as_slice(),
            &[opcode::GET_BRIGHTNESS, 7]
        );
        assert_eq!(
            Reply::Version(v).encode().as_slice(),
            &[opcode::GET_VERSION, 1, 2, 3, 1, 8]
        );
        let e = Reply::Error(Error {
            code: ErrorCode::NotPermitted,
            opcode: 2,
        });
        assert_eq!(e.encode().as_slice(), &[opcode::ERROR, 3, 2]);
    }
}
