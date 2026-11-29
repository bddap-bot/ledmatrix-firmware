//! The factory serial number, in the last 4K block of the first 1 MB of flash.

const RECORD: usize = 0x1000_0000 + 0xFF000;
const LEN: usize = 18;

#[repr(C, packed)]
struct Record {
    revision: u8,
    serialnum: [u8; LEN],
    crc32: [u8; 4],
}

pub fn read() -> Option<&'static str> {
    // SAFETY: flash is memory-mapped and this block is never written by the firmware.
    let record = unsafe { &*(RECORD as *const Record) };
    if record.revision != 1 {
        return None;
    }
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);
    let mut digest = crc.digest();
    digest.update(&[record.revision]);
    digest.update(&record.serialnum);
    if digest.finalize() != u32::from_le_bytes(record.crc32) {
        return None;
    }
    core::str::from_utf8(&record.serialnum).ok()
}
