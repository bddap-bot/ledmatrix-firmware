//! Byte-exact examples of every command and reply, as SysEx and as serial frames, in
//! `web/vectors.json`, so the browser page's and the Python example's encoders are checked
//! against the same bytes; the file also carries each code's duty and target luminance,
//! which the calibration analysis reads. `UPDATE_VECTORS=1` rewrites the file after an
//! intended format change.

use ledmatrix_protocol::command::{Command, Error, ErrorCode, Reply};
use ledmatrix_protocol::frame::{luminance, Frame, PIXELS, PWM};
use ledmatrix_protocol::{midi, serial, VERSION};
use serde_json::{json, Value};

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn transports(message: &[u8]) -> Value {
    json!({
        "message": hex(message),
        "sysex": hex(&midi::encode_sysex::<512>(message)),
        "serial": hex(&serial::encode::<512>(message)),
    })
}

fn vectors() -> Value {
    let codes: [u8; PIXELS] = std::array::from_fn(|i| i as u8);
    let commands = [
        ("set_brightness", Command::SetBrightness(0xC8)),
        ("get_brightness", Command::GetBrightness),
        ("get_version", Command::GetVersion),
        ("bootloader", Command::Bootloader),
        ("draw", Command::Draw(Frame::from_codes(codes))),
    ];
    let replies = [
        ("brightness", Reply::Brightness(0x33)),
        ("version", Reply::Version(VERSION)),
        (
            "error",
            Reply::Error(Error {
                code: ErrorCode::NotPermitted,
                opcode: 2,
            }),
        ),
    ];
    json!({
        "draw_codes": codes.to_vec(),
        "pwm": PWM.to_vec(),
        "luminance": (0..=255).map(luminance).collect::<Vec<_>>(),
        "commands": commands.iter().map(|(n, c)| (n.to_string(), transports(&c.encode()))).collect::<serde_json::Map<_, _>>(),
        "replies": replies.iter().map(|(n, r)| (n.to_string(), transports(&r.encode()))).collect::<serde_json::Map<_, _>>(),
    })
}

#[test]
fn vectors_file_matches_the_codecs() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../web/vectors.json");
    let want = serde_json::to_string_pretty(&vectors()).unwrap() + "\n";
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        std::fs::write(path, &want).unwrap();
    }
    let have = std::fs::read_to_string(path).unwrap_or_default();
    assert!(
        have == want,
        "web/vectors.json is stale: rerun with UPDATE_VECTORS=1"
    );
}
