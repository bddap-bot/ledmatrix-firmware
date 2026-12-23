//! The LED Matrix's command core and wire formats.
//!
//! Every transport hands [`State::respond`] the bytes of one command and sends back the bytes
//! of its reply, each in its own framing ([`serial`], [`midi`], [`hid`]).
#![no_std]

mod bytes;
pub mod command;
pub mod frame;
pub mod hid;
pub mod midi;
pub mod panel;
pub mod serial;
mod state;

pub use bytes::Bytes;
pub use command::{Command, ErrorCode, Reply, Version};
pub use frame::Frame;
pub use state::{Outcome, State, Transport, DEFAULT_BRIGHTNESS, VERSION};
