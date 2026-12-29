//! Pure-Rust ESP32-C3 / ESP32-S3 ROM bootloader SLIP protocol.
//!
//! Host-testable with `cargo test` (no browser or WebSerial dependency).

pub const SLIP_END: u8 = 0xC0;
pub const SLIP_ESC: u8 = 0xDB;
pub const SLIP_ESC_END: u8 = 0xDC;
pub const SLIP_ESC_ESC: u8 = 0xDD;

pub const OP_SYNC: u8 = 0x08;
pub const OP_WRITE_REG: u8 = 0x09;
pub const OP_READ_REG: u8 = 0x0A;
pub const OP_SPI_SET_PARAMS: u8 = 0x0B;
pub const OP_SPI_ATTACH: u8 = 0x0D;
pub const OP_FLASH_DEFL_BEGIN: u8 = 0x10;
pub const OP_FLASH_DEFL_DATA: u8 = 0x11;
pub const OP_FLASH_DEFL_END: u8 = 0x12;

pub const CHIP_DETECT_MAGIC_REG: u32 = 0x4000_1000;
pub const WDT_WKEY: u32 = 0x50D8_3AA1;

// Conservative 1 KB compressed block size works across all ESP32-C3/S3 ROM
// revisions without uploading a RAM stub.
pub const ROM_DEFL_BLOCK_SIZE: usize = 0x400;
pub const FLASH_SECTOR_SIZE: usize = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetBoard {
    X4,
    Picco,
}

impl TargetBoard {
    pub const fn chip_name(self) -> &'static str {
        match self {
            Self::X4 => "ESP32-C3",
            Self::Picco => "ESP32-S3",
        }
    }

    pub const fn flash_offset(self) -> u32 {
        match self {
            Self::X4 => 0x0,
            Self::Picco => 0xE0000,
        }
    }

    pub const fn flash_size_bytes(self) -> u32 {
        16 * 1024 * 1024
    }

    pub fn matches_magic(self, magic: u32) -> bool {
        match self {
            Self::X4 => matches!(
                magic,
                0x6921_506F | 0x1B31_506F | 0x4881_606F | 0x4361_606F
            ),
            Self::Picco => magic == 0x0000_0009,
        }
    }

    pub const fn wdt_regs(self) -> (u32, u32) {
        match self {
            Self::X4 => (0x6000_80A8, 0x6000_8090),
            Self::Picco => (0x6000_80B0, 0x6000_8098),
        }
    }
}

pub fn identify_chip(magic: u32) -> Option<TargetBoard> {
    if TargetBoard::X4.matches_magic(magic) {
        Some(TargetBoard::X4)
    } else if TargetBoard::Picco.matches_magic(magic) {
        Some(TargetBoard::Picco)
    } else {
        None
    }
}

/// ESP ROM XOR checksum seeded with 0xEF.
pub fn esp_checksum(data: &[u8]) -> u32 {
    let mut acc = 0xEFu8;
    for &b in data {
        acc ^= b;
    }
    acc as u32
}

/// Encode raw bytes into a SLIP frame delimited by `0xC0`.
pub fn slip_encode(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 16);
    out.push(SLIP_END);
    for &b in raw {
        match b {
            SLIP_END => {
                out.push(SLIP_ESC);
                out.push(SLIP_ESC_END);
            }
            SLIP_ESC => {
                out.push(SLIP_ESC);
                out.push(SLIP_ESC_ESC);
            }
            _ => out.push(b),
        }
    }
    out.push(SLIP_END);
    out
}

/// Streaming SLIP frame decoder.
pub struct SlipDecoder {
    in_frame: bool,
    escaped: bool,
    buf: Vec<u8>,
}

impl Default for SlipDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SlipDecoder {
    pub fn new() -> Self {
        Self {
            in_frame: false,
            escaped: false,
            buf: Vec::with_capacity(128),
        }
    }

    pub fn clear(&mut self) {
        self.in_frame = false;
        self.escaped = false;
        self.buf.clear();
    }

    /// Feed one byte. Returns `Some(frame)` when a non-empty SLIP frame ends.
    pub fn push(&mut self, byte: u8) -> Option<Vec<u8>> {
        if byte == SLIP_END {
            self.escaped = false;
            if self.in_frame && !self.buf.is_empty() {
                self.in_frame = false;
                return Some(core::mem::take(&mut self.buf));
            }
            self.in_frame = true;
            self.buf.clear();
            return None;
        }
        if !self.in_frame {
            return None;
        }
        if self.escaped {
            self.escaped = false;
            match byte {
                SLIP_ESC_END => self.buf.push(SLIP_END),
                SLIP_ESC_ESC => self.buf.push(SLIP_ESC),
                other => self.buf.push(other),
            }
        } else if byte == SLIP_ESC {
            self.escaped = true;
        } else {
            self.buf.push(byte);
        }
        None
    }
}

/// Encode an ESP ROM request packet and wrap it in SLIP framing.
pub fn encode_command(opcode: u8, payload: &[u8], checksum: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity(8 + payload.len());
    raw.push(0x00); // direction = request
    raw.push(opcode);
    raw.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    raw.extend_from_slice(&checksum.to_le_bytes());
    raw.extend_from_slice(payload);
    slip_encode(&raw)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomResponse {
    pub opcode: u8,
    pub value: u32,
    pub status: u8,
    pub error: u8,
}

/// Decode an ESP ROM response frame (after SLIP unescaping).
pub fn decode_response(frame: &[u8]) -> Result<RomResponse, &'static str> {
    if frame.len() < 10 {
        return Err("response too short");
    }
    if frame[0] != 0x01 {
        return Err("not a ROM response");
    }
    let opcode = frame[1];
    let data_len = u16::from_le_bytes([frame[2], frame[3]]) as usize;
    let value = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    if frame.len() < 8 + data_len || data_len < 2 {
        return Err("truncated response data");
    }
    // ROM loader returns 4 trailing status bytes [status, error, 0, 0]
    // (or 2 bytes [status, error] on stub).
    let tail = &frame[8..8 + data_len];
    let (status, error) = if tail.len() >= 4 {
        (tail[tail.len() - 4], tail[tail.len() - 3])
    } else {
        (tail[tail.len() - 2], tail[tail.len() - 1])
    };
    Ok(RomResponse {
        opcode,
        value,
        status,
        error,
    })
}

pub fn cmd_sync() -> Vec<u8> {
    let mut payload = [0x55u8; 36];
    payload[0..4].copy_from_slice(&[0x07, 0x07, 0x12, 0x20]);
    encode_command(OP_SYNC, &payload, 0)
}

pub fn cmd_read_reg(addr: u32) -> Vec<u8> {
    encode_command(OP_READ_REG, &addr.to_le_bytes(), 0)
}

pub fn cmd_write_reg(addr: u32, value: u32) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[0..4].copy_from_slice(&addr.to_le_bytes());
    p[4..8].copy_from_slice(&value.to_le_bytes());
    p[8..12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    encode_command(OP_WRITE_REG, &p, 0)
}

pub fn cmd_spi_attach() -> Vec<u8> {
    encode_command(OP_SPI_ATTACH, &[0u8; 8], 0)
}

pub fn cmd_spi_set_params(total_size: u32) -> Vec<u8> {
    let mut p = [0u8; 24];
    p[0..4].copy_from_slice(&0u32.to_le_bytes()); // fl_id
    p[4..8].copy_from_slice(&total_size.to_le_bytes());
    p[8..12].copy_from_slice(&(64u32 * 1024).to_le_bytes()); // block_size
    p[12..16].copy_from_slice(&(4u32 * 1024).to_le_bytes()); // sector_size
    p[16..20].copy_from_slice(&256u32.to_le_bytes()); // page_size
    p[20..24].copy_from_slice(&0xFFFFu32.to_le_bytes()); // status_mask
    encode_command(OP_SPI_SET_PARAMS, &p, 0)
}

/// Build `FLASH_DEFL_BEGIN` (20 bytes for ESP32-C3 / ESP32-S3 with encryption=0).
pub fn cmd_flash_defl_begin(
    uncompressed_len: u32,
    compressed_len: usize,
    block_size: usize,
    offset: u32,
) -> Vec<u8> {
    let erase_size = (uncompressed_len + (FLASH_SECTOR_SIZE as u32 - 1))
        & !(FLASH_SECTOR_SIZE as u32 - 1);
    let num_blocks = compressed_len.div_ceil(block_size) as u32;
    let mut p = [0u8; 20];
    p[0..4].copy_from_slice(&erase_size.to_le_bytes());
    p[4..8].copy_from_slice(&num_blocks.to_le_bytes());
    p[8..12].copy_from_slice(&(block_size as u32).to_le_bytes());
    p[12..16].copy_from_slice(&offset.to_le_bytes());
    // p[16..20] = 0 (unencrypted)
    encode_command(OP_FLASH_DEFL_BEGIN, &p, 0)
}

pub fn cmd_flash_defl_data(chunk: &[u8], seq: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(16 + chunk.len());
    p.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    p.extend_from_slice(chunk);
    encode_command(OP_FLASH_DEFL_DATA, &p, esp_checksum(chunk))
}

pub fn cmd_flash_defl_end(reboot: bool) -> Vec<u8> {
    // 0 = reboot, 1 = stay in ROM loader
    let flag: u32 = if reboot { 0 } else { 1 };
    encode_command(OP_FLASH_DEFL_END, &flag.to_le_bytes(), 0)
}

/// Compress firmware image with zlib framing for `FLASH_DEFL_*`.
pub fn compress_zlib(image: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(image, 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slip_round_trip_escapes_special_bytes() {
        let raw = [0x01, SLIP_END, 0x42, SLIP_ESC, SLIP_ESC_END, 0xFF];
        let wire = slip_encode(&raw);
        assert_eq!(wire[0], SLIP_END);
        assert_eq!(*wire.last().unwrap(), SLIP_END);

        let mut dec = SlipDecoder::new();
        let mut out = None;
        for &b in &wire {
            if let Some(frame) = dec.push(b) {
                out = Some(frame);
            }
        }
        assert_eq!(out.unwrap(), raw);
    }

    #[test]
    fn chip_magic_identifies_x4_and_picco_exclusively() {
        assert_eq!(identify_chip(0x6921_506F), Some(TargetBoard::X4));
        assert_eq!(identify_chip(0x1B31_506F), Some(TargetBoard::X4));
        assert_eq!(identify_chip(0x0000_0009), Some(TargetBoard::Picco));
        assert_eq!(identify_chip(0xDEAD_BEEF), None);
        assert_eq!(TargetBoard::X4.flash_offset(), 0x0);
        assert_eq!(TargetBoard::Picco.flash_offset(), 0xE0000);
    }

    #[test]
    fn rom_response_decodes_4byte_and_2byte_status_tails() {
        let rom_ok = [0x01, OP_READ_REG, 0x04, 0x00, 0x09, 0x00, 0x00, 0x00, 0, 0, 0, 0];
        let r = decode_response(&rom_ok).unwrap();
        assert_eq!(r.opcode, OP_READ_REG);
        assert_eq!(r.value, 9);
        assert_eq!((r.status, r.error), (0, 0));

        let rom_err = [0x01, OP_FLASH_DEFL_DATA, 0x04, 0x00, 0, 0, 0, 0, 1, 0x07, 0, 0];
        let r = decode_response(&rom_err).unwrap();
        assert_eq!((r.status, r.error), (1, 0x07));
    }

    #[test]
    fn flash_defl_begin_aligns_erase_size_to_4kb() {
        let frame = cmd_flash_defl_begin(5000, 2500, ROM_DEFL_BLOCK_SIZE, 0xE0000);
        let mut dec = SlipDecoder::new();
        let raw = frame.iter().find_map(|&b| dec.push(b)).unwrap();
        assert_eq!(raw[1], OP_FLASH_DEFL_BEGIN);
        assert_eq!(u16::from_le_bytes([raw[2], raw[3]]), 20);
        assert_eq!(u32::from_le_bytes(raw[8..12].try_into().unwrap()), 0x2000);
        assert_eq!(u32::from_le_bytes(raw[12..16].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(raw[20..24].try_into().unwrap()), 0xE0000);
    }
}
