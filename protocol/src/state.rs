use crate::command::{Command, Error, ErrorCode, Reply, Version};
use crate::frame::{Frame, BITS};

/// The stock firmware's default: 20 %.
pub const DEFAULT_BRIGHTNESS: u8 = 51;

/// Everything the host can change.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct State {
    pub frame: Frame,
    pub brightness: u8,
}

/// The link a command arrived on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    Serial,
    Midi,
    Hid,
}

impl Transport {
    /// The one place a command is restricted by link. A browser reaches MIDI and HID, so the
    /// bootloader reset, which leaves the module open to any image, is serial-only.
    pub fn permits(self, command: &Command) -> bool {
        match command {
            Command::Bootloader => self == Transport::Serial,
            _ => true,
        }
    }
}

/// What handling one command produced, for the transport and the firmware to act on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Done,
    /// Send this back over the transport the command came from.
    Reply(Reply),
    /// Reboot into the UF2 bootloader.
    Bootloader,
}

impl Default for State {
    fn default() -> Self {
        State {
            frame: Frame::BLACK,
            brightness: DEFAULT_BRIGHTNESS,
        }
    }
}

impl State {
    /// The one entry point every transport calls with the bytes of one command.
    pub fn respond(&mut self, transport: Transport, command: &[u8]) -> Outcome {
        match Command::decode(command) {
            Ok(c) if transport.permits(&c) => self.handle(c),
            Ok(_) => Outcome::Reply(Reply::Error(Error {
                code: ErrorCode::NotPermitted,
                opcode: command[0],
            })),
            Err(e) => Outcome::Reply(Reply::Error(e)),
        }
    }

    fn handle(&mut self, command: Command) -> Outcome {
        match command {
            Command::SetBrightness(b) => {
                self.brightness = b;
                Outcome::Done
            }
            Command::GetBrightness => Outcome::Reply(Reply::Brightness(self.brightness)),
            Command::GetVersion => Outcome::Reply(Reply::Version(VERSION)),
            Command::Bootloader => Outcome::Bootloader,
            Command::Draw(frame) => {
                self.frame = frame;
                Outcome::Done
            }
        }
    }
}

const fn parse(s: &str) -> u8 {
    let b = s.as_bytes();
    let mut v = 0u8;
    let mut i = 0;
    while i < b.len() {
        v = v * 10 + (b[i] - b'0');
        i += 1;
    }
    v
}

pub const VERSION: Version = Version {
    major: parse(env!("CARGO_PKG_VERSION_MAJOR")),
    minor: parse(env!("CARGO_PKG_VERSION_MINOR")),
    patch: parse(env!("CARGO_PKG_VERSION_PATCH")),
    pre_release: !env!("CARGO_PKG_VERSION_PRE").is_empty(),
    bits_per_pixel: BITS as u8,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::opcode;
    use crate::frame::{MAX_CODE, PIXELS};
    use Transport::*;

    #[test]
    fn brightness_is_set_then_read_back() {
        let mut s = State::default();
        assert_eq!(
            s.respond(Serial, &[opcode::GET_BRIGHTNESS]),
            Outcome::Reply(Reply::Brightness(51))
        );
        assert_eq!(
            s.respond(Serial, &[opcode::SET_BRIGHTNESS, 9]),
            Outcome::Done
        );
        assert_eq!(
            s.respond(Serial, &[opcode::GET_BRIGHTNESS]),
            Outcome::Reply(Reply::Brightness(9))
        );
    }

    #[test]
    fn draw_replaces_the_frame_and_replies_nothing() {
        let mut s = State::default();
        let mut codes = [0u8; PIXELS];
        codes[10] = MAX_CODE;
        let frame = Frame::from_codes(codes);
        assert_eq!(
            s.respond(Serial, &Command::Draw(frame.clone()).encode()),
            Outcome::Done
        );
        assert_eq!(s.frame, frame);
    }

    #[test]
    fn version_reports_the_crate_version_and_bit_depth() {
        let mut s = State::default();
        let Outcome::Reply(Reply::Version(v)) = s.respond(Serial, &[opcode::GET_VERSION]) else {
            panic!()
        };
        assert_eq!((v.major, v.minor, v.patch), (0, 3, 0));
        assert_eq!(v.bits_per_pixel as usize, BITS);
    }

    #[test]
    fn bootloader_asks_for_a_reboot() {
        assert_eq!(
            State::default().respond(Serial, &[opcode::BOOTLOADER]),
            Outcome::Bootloader
        );
    }

    #[test]
    fn midi_and_hid_cannot_reach_the_bootloader() {
        for t in [Midi, Hid] {
            assert_eq!(
                State::default().respond(t, &[opcode::BOOTLOADER]),
                Outcome::Reply(Reply::Error(Error {
                    code: ErrorCode::NotPermitted,
                    opcode: opcode::BOOTLOADER
                }))
            );
        }
    }

    #[test]
    fn every_other_command_works_on_every_transport() {
        for t in [Serial, Midi, Hid] {
            let mut s = State::default();
            assert_eq!(s.respond(t, &[opcode::SET_BRIGHTNESS, 3]), Outcome::Done);
            assert_eq!(
                s.respond(t, &[opcode::GET_BRIGHTNESS]),
                Outcome::Reply(Reply::Brightness(3))
            );
            assert!(matches!(
                s.respond(t, &[opcode::GET_VERSION]),
                Outcome::Reply(Reply::Version(_))
            ));
            assert_eq!(
                s.respond(t, &Command::Draw(Frame::BLACK).encode()),
                Outcome::Done
            );
        }
    }

    #[test]
    fn bad_commands_reply_an_error_and_change_nothing() {
        let mut s = State::default();
        assert_eq!(
            s.respond(Serial, &[0x42]),
            Outcome::Reply(Reply::Error(Error {
                code: ErrorCode::UnknownOpcode,
                opcode: 0x42
            }))
        );
        assert_eq!(s, State::default());
    }
}
