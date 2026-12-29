//! Pure-Rust CRC-32 framed USB-Serial protocol client for XTEink X4.
//! Wire-compatible with `kernel/src/drivers/usb_serial_proto.rs`.

pub const MAGIC: [u8; 4] = *b"PUL!";
pub const HEADER_LEN: usize = 8;
pub const TRAILER_LEN: usize = 4;
pub const MAX_PAYLOAD: usize = 1024;
pub const CHUNK_SIZE: usize = 960;

pub const OP_PING: u8 = 0x01;
pub const OP_LIST: u8 = 0x02;
pub const OP_PUT_BEGIN: u8 = 0x03;
pub const OP_PUT_CHUNK: u8 = 0x04;
pub const OP_PUT_END: u8 = 0x05;
pub const OP_DELETE: u8 = 0x07;

pub const OP_OK: u8 = 0x80;
pub const OP_ERR: u8 = 0x81;

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn encode_frame(opcode: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len() + TRAILER_LEN);
    out.extend_from_slice(&MAGIC);
    out.push(opcode);
    out.push(seq);
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    let sum = crc32(&out[4..]);
    out.extend_from_slice(&sum.to_le_bytes());
    out
}

pub struct FrameDecoder {
    buf: Vec<u8>,
    expected: usize,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

pub struct UsbFrame {
    pub opcode: u8,
    pub seq: u8,
    pub payload: Vec<u8>,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(HEADER_LEN + MAX_PAYLOAD + TRAILER_LEN),
            expected: 0,
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.expected = 0;
    }

    pub fn push(&mut self, byte: u8) -> Option<Result<UsbFrame, ()>> {
        if self.buf.len() < MAGIC.len() {
            if byte == MAGIC[self.buf.len()] {
                self.buf.push(byte);
            } else if byte == MAGIC[0] {
                self.buf.clear();
                self.buf.push(byte);
            } else {
                self.buf.clear();
            }
            return None;
        }

        self.buf.push(byte);

        if self.buf.len() == HEADER_LEN {
            let plen = u16::from_le_bytes([self.buf[6], self.buf[7]]) as usize;
            if plen > MAX_PAYLOAD {
                self.clear();
                return Some(Err(()));
            }
            self.expected = HEADER_LEN + plen + TRAILER_LEN;
        }

        if self.expected > 0 && self.buf.len() >= self.expected {
            let end = self.expected;
            let body_end = end - TRAILER_LEN;
            let want = u32::from_le_bytes([
                self.buf[body_end],
                self.buf[body_end + 1],
                self.buf[body_end + 2],
                self.buf[body_end + 3],
            ]);
            let got = crc32(&self.buf[4..body_end]);
            let opcode = self.buf[4];
            let seq = self.buf[5];
            let payload = self.buf[HEADER_LEN..body_end].to_vec();
            self.clear();
            if got != want {
                return Some(Err(()));
            }
            return Some(Ok(UsbFrame {
                opcode,
                seq,
                payload,
            }));
        }

        None
    }
}

pub fn parse_list_payload(resp: &[u8]) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < resp.len() {
        let nlen = resp[pos] as usize;
        pos += 1;
        if pos + nlen + 4 > resp.len() {
            break;
        }
        let name = String::from_utf8_lossy(&resp[pos..pos + nlen]).into_owned();
        pos += nlen;
        let size = u32::from_le_bytes([resp[pos], resp[pos + 1], resp[pos + 2], resp[pos + 3]]);
        pos += 4;
        out.push((name, size));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_and_list_decode() {
        let mut payload = Vec::new();
        payload.push(8);
        payload.extend_from_slice(b"BOOK.EPU");
        payload.extend_from_slice(&12345u32.to_le_bytes());

        let wire = encode_frame(OP_OK, 3, &payload);
        let mut dec = FrameDecoder::new();
        let frame = wire.iter().find_map(|&b| dec.push(b)).unwrap().unwrap();
        assert_eq!((frame.opcode, frame.seq), (OP_OK, 3));
        assert_eq!(
            parse_list_payload(&frame.payload),
            vec![("BOOK.EPU".to_string(), 12345)]
        );
    }
}
