// Framed CRC-32 USB-Serial transfer protocol (for ESP32-C3 / XTEink X4).
//
// Frame wire format:
//   [4B magic "PUL!"] [1B opcode] [1B seq] [2B payload_len LE]
//   [payload_len bytes] [4B IEEE CRC-32 LE over opcode..end of payload]

pub const MAGIC: [u8; 4] = *b"PUL!";
pub const HEADER_LEN: usize = 8;
pub const TRAILER_LEN: usize = 4;
pub const MAX_PAYLOAD: usize = 1024;
pub const MAX_FRAME: usize = HEADER_LEN + MAX_PAYLOAD + TRAILER_LEN;

pub const OP_PING: u8 = 0x01;
pub const OP_LIST: u8 = 0x02;
pub const OP_PUT_BEGIN: u8 = 0x03;
pub const OP_PUT_CHUNK: u8 = 0x04;
pub const OP_PUT_END: u8 = 0x05;
pub const OP_GET_CHUNK: u8 = 0x06;
pub const OP_DELETE: u8 = 0x07;

pub const OP_OK: u8 = 0x80;
pub const OP_ERR: u8 = 0x81;

/// Standard IEEE 802.3 CRC-32 (matches Python `zlib.crc32`).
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

/// Encode a frame into `out`, returning total encoded length.
pub fn encode_frame(opcode: u8, seq: u8, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    if payload.len() > MAX_PAYLOAD || out.len() < HEADER_LEN + payload.len() + TRAILER_LEN {
        return None;
    }
    out[0..4].copy_from_slice(&MAGIC);
    out[4] = opcode;
    out[5] = seq;
    let len_u16 = payload.len() as u16;
    out[6..8].copy_from_slice(&len_u16.to_le_bytes());
    out[HEADER_LEN..HEADER_LEN + payload.len()].copy_from_slice(payload);
    let body_end = HEADER_LEN + payload.len();
    let sum = crc32(&out[4..body_end]);
    out[body_end..body_end + TRAILER_LEN].copy_from_slice(&sum.to_le_bytes());
    Some(body_end + TRAILER_LEN)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedFrame<'a> {
    pub opcode: u8,
    pub seq: u8,
    pub payload: &'a [u8],
}

/// Streaming byte-by-byte frame parser that re-synchronizes on `MAGIC`.
pub struct FrameDecoder {
    buf: [u8; MAX_FRAME],
    pos: usize,
    expected: usize,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub const fn new() -> Self {
        Self {
            buf: [0; MAX_FRAME],
            pos: 0,
            expected: 0,
        }
    }

    pub fn reset(&mut self) {
        self.pos = 0;
        self.expected = 0;
    }

    /// Feed one byte. Returns `Some(Ok(frame))` when a valid CRC-verified frame
    /// completes, `Some(Err(()))` on CRC/length mismatch (and resets), or `None`
    /// while collecting bytes.
    pub fn push(&mut self, byte: u8) -> Option<Result<DecodedFrame<'_>, ()>> {
        if self.pos < MAGIC.len() {
            if byte == MAGIC[self.pos] {
                self.buf[self.pos] = byte;
                self.pos += 1;
            } else if byte == MAGIC[0] {
                self.buf[0] = byte;
                self.pos = 1;
            } else {
                self.pos = 0;
            }
            return None;
        }

        self.buf[self.pos] = byte;
        self.pos += 1;

        if self.pos == HEADER_LEN {
            let plen = u16::from_le_bytes([self.buf[6], self.buf[7]]) as usize;
            if plen > MAX_PAYLOAD {
                self.reset();
                return Some(Err(()));
            }
            self.expected = HEADER_LEN + plen + TRAILER_LEN;
        }

        if self.expected > 0 && self.pos >= self.expected {
            let end = self.expected;
            let body_end = end - TRAILER_LEN;
            let want = u32::from_le_bytes([
                self.buf[body_end],
                self.buf[body_end + 1],
                self.buf[body_end + 2],
                self.buf[body_end + 3],
            ]);
            let got = crc32(&self.buf[4..body_end]);
            self.pos = 0;
            self.expected = 0;
            if got != want {
                return Some(Err(()));
            }
            return Some(Ok(DecodedFrame {
                opcode: self.buf[4],
                seq: self.buf[5],
                payload: &self.buf[HEADER_LEN..body_end],
            }));
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_standard_check_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn encode_and_decode_round_trip_with_leading_noise() {
        let mut wire = [0u8; MAX_FRAME];
        let n = encode_frame(OP_PUT_CHUNK, 7, b"hello epub", &mut wire).unwrap();

        let mut dec = FrameDecoder::new();
        for &noise in b"INFO - boot log\r\nPUL" {
            assert!(dec.push(noise).is_none());
        }
        let mut got = None;
        for &b in &wire[..n] {
            if let Some(Ok(frame)) = dec.push(b) {
                got = Some((frame.opcode, frame.seq, frame.payload.to_vec()));
            }
        }
        let (op, seq, payload) = got.unwrap();
        assert_eq!(op, OP_PUT_CHUNK);
        assert_eq!(seq, 7);
        assert_eq!(payload, b"hello epub");
    }

    #[test]
    fn corrupted_byte_is_rejected_and_decoder_recovers() {
        let mut wire = [0u8; MAX_FRAME];
        let n = encode_frame(OP_PING, 1, b"x", &mut wire).unwrap();
        let mut bad = wire;
        bad[HEADER_LEN] ^= 0xFF;

        let mut dec = FrameDecoder::new();
        let mut err = false;
        for &b in &bad[..n] {
            if let Some(Err(())) = dec.push(b) {
                err = true;
            }
        }
        assert!(err);

        // Next valid frame decodes cleanly after CRC error.
        let mut ok = false;
        for &b in &wire[..n] {
            if let Some(Ok(f)) = dec.push(b) {
                assert_eq!(f.opcode, OP_PING);
                ok = true;
            }
        }
        assert!(ok);
    }
}
