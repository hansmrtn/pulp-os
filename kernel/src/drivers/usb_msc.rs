// USB Mass Storage Class (Bulk-Only Transport + SCSI Transparent Command Set).
//
// `MscEngine<S>` implements the BOT/SCSI state machine purely over `BlockStore`
// so it can be unit-tested on host without USB hardware. `UsbMscClass` wraps it
// as a `usb_device::class_prelude::UsbClass` on Picco (ESP32-S3 USB-OTG).

use alloc::boxed::Box;

pub const SECTOR_SIZE: usize = 512;
pub const MAX_PACKET_SIZE: usize = 64;
// 32-sector (16 KB) multi-block cache maximizes SD SPI DMA throughput on USB FS.
pub const CACHE_SECTORS: usize = 32;
pub const CACHE_BYTES: usize = SECTOR_SIZE * CACHE_SECTORS;

pub const CBW_SIGNATURE: u32 = 0x4342_5355; // "USBC" LE
pub const CSW_SIGNATURE: u32 = 0x5342_5355; // "USBS" LE
pub const CBW_LEN: usize = 31;
pub const CSW_LEN: usize = 13;

pub const CSW_STATUS_PASSED: u8 = 0x00;
pub const CSW_STATUS_FAILED: u8 = 0x01;
pub const CSW_STATUS_PHASE_ERROR: u8 = 0x02;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockError;

pub trait BlockStore {
    fn num_blocks(&mut self) -> Result<u32, BlockError>;
    fn read_blocks(&mut self, lba: u32, buf: &mut [u8]) -> Result<(), BlockError>;
    fn write_blocks(&mut self, lba: u32, buf: &[u8]) -> Result<(), BlockError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    DataIn,
    DataOut,
    Status,
    Fault,
}

#[derive(Clone, Copy, Debug)]
struct Sense {
    key: u8,
    asc: u8,
    ascq: u8,
}

impl Sense {
    const NONE: Self = Self {
        key: 0x00,
        asc: 0x00,
        ascq: 0x00,
    };
    const NOT_READY_NO_MEDIUM: Self = Self {
        key: 0x02,
        asc: 0x3A,
        ascq: 0x00,
    };
    const MEDIUM_READ_ERROR: Self = Self {
        key: 0x03,
        asc: 0x11,
        ascq: 0x00,
    };
    const MEDIUM_WRITE_ERROR: Self = Self {
        key: 0x03,
        asc: 0x0C,
        ascq: 0x00,
    };
    const ILLEGAL_OPCODE: Self = Self {
        key: 0x05,
        asc: 0x20,
        ascq: 0x00,
    };
    const ILLEGAL_LBA: Self = Self {
        key: 0x05,
        asc: 0x21,
        ascq: 0x00,
    };
    const ILLEGAL_FIELD: Self = Self {
        key: 0x05,
        asc: 0x24,
        ascq: 0x00,
    };
}

enum State {
    Idle,
    SendSmall {
        buf: [u8; 36],
        len: usize,
        pos: usize,
    },
    ReadBlocks {
        next_lba: u32,
        blocks_left: u32,
        cache_len: usize,
        cache_pos: usize,
    },
    WriteBlocks {
        next_lba: u32,
        blocks_left: u32,
        cache_len: usize,
        had_error: bool,
    },
    SendCsw {
        status: u8,
        residue: u32,
        stall_in: bool,
        stall_out: bool,
    },
    Fault,
}

pub struct MscEngine<S: BlockStore> {
    store: S,
    num_blocks: u32,
    state: State,
    tag: u32,
    expected_len: u32,
    transferred: u32,
    dir_in: bool,
    sense: Sense,
    cache: Box<[u8; CACHE_BYTES]>,
    pub host_seen: bool,
    pub ejected: bool,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub last_fail_op: u8,
}

impl<S: BlockStore> MscEngine<S> {
    pub fn new(mut store: S) -> Result<Self, S> {
        let Ok(num_blocks) = store.num_blocks() else {
            return Err(store);
        };
        Ok(Self {
            store,
            num_blocks,
            state: State::Idle,
            tag: 0,
            expected_len: 0,
            transferred: 0,
            dir_in: false,
            sense: Sense::NONE,
            cache: Box::new([0u8; CACHE_BYTES]),
            host_seen: false,
            ejected: false,
            bytes_read: 0,
            bytes_written: 0,
            last_fail_op: 0,
        })
    }

    pub fn into_store(self) -> S {
        self.store
    }

    pub fn reset_bot(&mut self) {
        self.state = State::Idle;
        self.expected_len = 0;
        self.transferred = 0;
    }

    pub fn phase(&self) -> Phase {
        match self.state {
            State::Idle => Phase::Idle,
            State::SendSmall { .. } | State::ReadBlocks { .. } => Phase::DataIn,
            State::WriteBlocks { .. } => Phase::DataOut,
            State::SendCsw { .. } => Phase::Status,
            State::Fault => Phase::Fault,
        }
    }

    pub fn num_blocks(&self) -> u32 {
        self.num_blocks
    }

    fn finish_ok(&mut self) {
        let residue = self.expected_len.saturating_sub(self.transferred);
        // BOT §6.7.2 Case 5: if a short Data-In response ended on a max-packet
        // boundary (or sent 0 bytes when data was expected), stall IN before CSW
        // so the host terminates the data phase instead of reading CSW as data.
        let stall_in = self.dir_in
            && residue > 0
            && (self.transferred == 0
                || self.transferred.is_multiple_of(MAX_PACKET_SIZE as u32));
        self.state = State::SendCsw {
            status: CSW_STATUS_PASSED,
            residue,
            stall_in,
            stall_out: false,
        };
    }

    fn finish_fail(&mut self, op: u8, sense: Sense) {
        self.sense = sense;
        self.last_fail_op = op;
        let residue = self.expected_len.saturating_sub(self.transferred);
        // BOT §6.7: stall the active data endpoint when a command fails with
        // remaining expected bytes so the host clears the halt and then reads CSW.
        let stall_in = self.dir_in && residue > 0;
        let stall_out = !self.dir_in && residue > 0;
        self.state = State::SendCsw {
            status: CSW_STATUS_FAILED,
            residue,
            stall_in,
            stall_out,
        };
    }

    /// Take pending BOT §6.7 endpoint stall requirement before transmitting CSW.
    /// Returns `(stall_in, stall_out)`.
    pub fn take_pending_stall(&mut self) -> (bool, bool) {
        if let State::SendCsw {
            stall_in,
            stall_out,
            ..
        } = &mut self.state
        {
            let si = core::mem::take(stall_in);
            let so = core::mem::take(stall_out);
            (si, so)
        } else {
            (false, false)
        }
    }

    /// Handle a packet received on the Bulk OUT endpoint.
    pub fn on_out_packet(&mut self, packet: &[u8]) {
        match self.state {
            State::Idle => self.handle_cbw(packet),
            State::WriteBlocks { .. } => self.handle_write_data(packet),
            _ => {
                self.state = State::Fault;
            }
        }
    }

    /// Produce the next Bulk IN packet (up to 64 bytes), if one is ready.
    /// Returns the number of bytes written into `out`, or `None` when nothing
    /// is queued to send.
    pub fn next_in_packet(&mut self, out: &mut [u8; MAX_PACKET_SIZE]) -> Option<usize> {
        match &mut self.state {
            State::SendSmall { buf, len, pos } => {
                let n = (*len - *pos).min(MAX_PACKET_SIZE);
                out[..n].copy_from_slice(&buf[*pos..*pos + n]);
                *pos += n;
                self.transferred += n as u32;
                if *pos >= *len {
                    self.finish_ok();
                }
                Some(n)
            }
            State::ReadBlocks {
                next_lba,
                blocks_left,
                cache_len,
                cache_pos,
            } => {
                if *cache_pos >= *cache_len {
                    if *blocks_left == 0 {
                        self.finish_ok();
                        return self.next_in_packet(out);
                    }
                    let chunk_blocks = (*blocks_left).min(CACHE_SECTORS as u32);
                    let chunk_bytes = chunk_blocks as usize * SECTOR_SIZE;
                    if self
                        .store
                        .read_blocks(*next_lba, &mut self.cache[..chunk_bytes])
                        .is_err()
                    {
                        self.finish_fail(0x28, Sense::MEDIUM_READ_ERROR);
                        return self.next_in_packet(out);
                    }
                    *next_lba += chunk_blocks;
                    *blocks_left -= chunk_blocks;
                    *cache_len = chunk_bytes;
                    *cache_pos = 0;
                }
                let rem_expected = self.expected_len.saturating_sub(self.transferred) as usize;
                let n = (*cache_len - *cache_pos)
                    .min(MAX_PACKET_SIZE)
                    .min(rem_expected);
                out[..n].copy_from_slice(&self.cache[*cache_pos..*cache_pos + n]);
                *cache_pos += n;
                self.transferred += n as u32;
                self.bytes_read += n as u64;
                if *cache_pos >= *cache_len && *blocks_left == 0
                    || self.transferred >= self.expected_len
                {
                    self.finish_ok();
                }
                Some(n)
            }
            State::SendCsw {
                status,
                residue,
                stall_in: false,
                stall_out: false,
            } => {
                out[0..4].copy_from_slice(&CSW_SIGNATURE.to_le_bytes());
                out[4..8].copy_from_slice(&self.tag.to_le_bytes());
                out[8..12].copy_from_slice(&residue.to_le_bytes());
                out[12] = *status;
                self.state = State::Idle;
                Some(CSW_LEN)
            }
            State::SendCsw { .. } | State::Idle | State::WriteBlocks { .. } | State::Fault => None,
        }
    }

    fn handle_cbw(&mut self, pkt: &[u8]) {
        if pkt.len() != CBW_LEN {
            self.state = State::Fault;
            return;
        }
        let sig = u32::from_le_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
        let lun = pkt[13];
        let cb_len = pkt[14];
        if sig != CBW_SIGNATURE || lun != 0 || cb_len == 0 || cb_len > 16 {
            self.state = State::Fault;
            return;
        }

        self.host_seen = true;
        self.tag = u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        self.expected_len = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        self.transferred = 0;
        let dir_in = (pkt[12] & 0x80) != 0;
        self.dir_in = dir_in;
        let cb = &pkt[15..31];
        let op = cb[0];

        match op {
            // TEST UNIT READY
            0x00 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                } else {
                    self.sense = Sense::NONE;
                    self.finish_ok();
                }
            }
            // REQUEST SENSE
            0x03 => {
                let mut buf = [0u8; 36];
                buf[0] = 0x70; // current errors, fixed format
                buf[2] = self.sense.key;
                buf[7] = 10; // additional sense length (total 18 bytes)
                buf[12] = self.sense.asc;
                buf[13] = self.sense.ascq;
                self.sense = Sense::NONE;
                self.send_small(buf, 18);
            }
            // READ (6)
            0x08 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let lba = (((cb[1] & 0x1F) as u32) << 16) | ((cb[2] as u32) << 8) | (cb[3] as u32);
                let blocks = if cb[4] == 0 { 256 } else { cb[4] as u32 };
                if !dir_in || lba.saturating_add(blocks) > self.num_blocks {
                    self.finish_fail(op, Sense::ILLEGAL_LBA);
                    return;
                }
                self.sense = Sense::NONE;
                self.state = State::ReadBlocks {
                    next_lba: lba,
                    blocks_left: blocks,
                    cache_len: 0,
                    cache_pos: 0,
                };
            }
            // WRITE (6)
            0x0A => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let lba = (((cb[1] & 0x1F) as u32) << 16) | ((cb[2] as u32) << 8) | (cb[3] as u32);
                let blocks = if cb[4] == 0 { 256 } else { cb[4] as u32 };
                if dir_in || lba.saturating_add(blocks) > self.num_blocks {
                    self.finish_fail(op, Sense::ILLEGAL_LBA);
                    return;
                }
                self.sense = Sense::NONE;
                self.state = State::WriteBlocks {
                    next_lba: lba,
                    blocks_left: blocks,
                    cache_len: 0,
                    had_error: false,
                };
            }
            // INQUIRY (standard + EVPD pages 0x00 & 0x80)
            0x12 => {
                if (cb[1] & 0x01) != 0 {
                    let mut buf = [0u8; 36];
                    match cb[2] {
                        0x00 => {
                            // Supported VPD pages: 0x00, 0x80
                            buf[1] = 0x00;
                            buf[3] = 2;
                            buf[4] = 0x00;
                            buf[5] = 0x80;
                            self.sense = Sense::NONE;
                            self.send_small(buf, 6);
                        }
                        0x80 => {
                            // Unit serial number
                            buf[1] = 0x80;
                            buf[3] = 8;
                            buf[4..12].copy_from_slice(b"PULP0001");
                            self.sense = Sense::NONE;
                            self.send_small(buf, 12);
                        }
                        _ => {
                            self.finish_fail(op, Sense::ILLEGAL_FIELD);
                        }
                    }
                    return;
                }
                let mut buf = [0u8; 36];
                buf[0] = 0x00; // Direct-access block device
                buf[1] = 0x80; // Removable medium
                buf[2] = 0x02; // SPC-2 / SCSI-2
                buf[3] = 0x02; // Response data format
                buf[4] = 31; // Additional length
                buf[8..16].copy_from_slice(b"PULP    ");
                buf[16..32].copy_from_slice(b"Pulp OS SD Card ");
                buf[32..36].copy_from_slice(b"1.0 ");
                self.sense = Sense::NONE;
                self.send_small(buf, 36);
            }
            // MODE SENSE (6)
            0x1A => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let mut buf = [0u8; 36];
                buf[0] = 3; // mode data length following this byte
                buf[1] = 0; // default medium
                buf[2] = 0; // read/write (bit 7 = WP = 0)
                buf[3] = 0; // no block descriptors
                self.sense = Sense::NONE;
                self.send_small(buf, 4);
            }
            // MODE SENSE (10)
            0x5A => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let mut buf = [0u8; 36];
                buf[1] = 6; // mode data length following first 2 bytes
                self.sense = Sense::NONE;
                self.send_small(buf, 8);
            }
            // START STOP UNIT (host eject sends LoEj=1, Start=0 -> cb[4] & 0x03 == 0x02)
            0x1B => {
                let start = (cb[4] & 0x01) != 0;
                let loej = (cb[4] & 0x02) != 0;
                if loej && !start {
                    self.ejected = true;
                }
                self.sense = Sense::NONE;
                self.finish_ok();
            }
            // PREVENT ALLOW MEDIUM REMOVAL
            0x1E => {
                self.sense = Sense::NONE;
                self.finish_ok();
            }
            // READ FORMAT CAPACITIES
            0x23 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let mut buf = [0u8; 36];
                buf[3] = 8; // capacity list length
                buf[4..8].copy_from_slice(&self.num_blocks.to_be_bytes());
                buf[8] = 0x02; // formatted media
                buf[9..12].copy_from_slice(&(SECTOR_SIZE as u32).to_be_bytes()[1..4]);
                self.sense = Sense::NONE;
                self.send_small(buf, 12);
            }
            // READ CAPACITY (10)
            0x25 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let last_lba = self.num_blocks.saturating_sub(1);
                let mut buf = [0u8; 36];
                buf[0..4].copy_from_slice(&last_lba.to_be_bytes());
                buf[4..8].copy_from_slice(&(SECTOR_SIZE as u32).to_be_bytes());
                self.sense = Sense::NONE;
                self.send_small(buf, 8);
            }
            // SERVICE ACTION IN (16): READ CAPACITY (16) (service action 0x10)
            0x9E if (cb[1] & 0x1F) == 0x10 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let last_lba = self.num_blocks.saturating_sub(1) as u64;
                let mut buf = [0u8; 36];
                buf[0..8].copy_from_slice(&last_lba.to_be_bytes());
                buf[8..12].copy_from_slice(&(SECTOR_SIZE as u32).to_be_bytes());
                self.sense = Sense::NONE;
                self.send_small(buf, 32);
            }
            // REPORT LUNS
            0xA0 => {
                let mut buf = [0u8; 36];
                buf[3] = 8; // 1 LUN entry (LUN 0, all zeros in bytes 8..16)
                self.sense = Sense::NONE;
                self.send_small(buf, 16);
            }
            // READ (10)
            0x28 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let lba = u32::from_be_bytes([cb[2], cb[3], cb[4], cb[5]]);
                let blocks = u16::from_be_bytes([cb[7], cb[8]]) as u32;
                if blocks == 0 || self.expected_len == 0 {
                    self.sense = Sense::NONE;
                    self.finish_ok();
                    return;
                }
                if !dir_in || lba.saturating_add(blocks) > self.num_blocks {
                    self.finish_fail(op, Sense::ILLEGAL_LBA);
                    return;
                }
                self.sense = Sense::NONE;
                self.state = State::ReadBlocks {
                    next_lba: lba,
                    blocks_left: blocks,
                    cache_len: 0,
                    cache_pos: 0,
                };
            }
            // WRITE (10)
            0x2A => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                    return;
                }
                let lba = u32::from_be_bytes([cb[2], cb[3], cb[4], cb[5]]);
                let blocks = u16::from_be_bytes([cb[7], cb[8]]) as u32;
                if blocks == 0 || self.expected_len == 0 {
                    self.sense = Sense::NONE;
                    self.finish_ok();
                    return;
                }
                if dir_in || lba.saturating_add(blocks) > self.num_blocks {
                    self.finish_fail(op, Sense::ILLEGAL_LBA);
                    return;
                }
                self.sense = Sense::NONE;
                self.state = State::WriteBlocks {
                    next_lba: lba,
                    blocks_left: blocks,
                    cache_len: 0,
                    had_error: false,
                };
            }
            // VERIFY (10) / SYNCHRONIZE CACHE (10)
            0x2F | 0x35 => {
                if self.ejected {
                    self.finish_fail(op, Sense::NOT_READY_NO_MEDIUM);
                } else {
                    self.sense = Sense::NONE;
                    self.finish_ok();
                }
            }
            _ => {
                self.finish_fail(op, Sense::ILLEGAL_OPCODE);
            }
        }
    }

    fn send_small(&mut self, buf: [u8; 36], len: usize) {
        let clamped = len.min(self.expected_len as usize);
        if clamped == 0 {
            self.finish_ok();
        } else {
            self.state = State::SendSmall {
                buf,
                len: clamped,
                pos: 0,
            };
        }
    }

    fn handle_write_data(&mut self, pkt: &[u8]) {
        let State::WriteBlocks {
            next_lba,
            blocks_left,
            cache_len,
            had_error,
        } = &mut self.state
        else {
            return;
        };

        let mut src_off = 0usize;
        while src_off < pkt.len() && *blocks_left > 0 {
            let max_bytes = ((*blocks_left) as usize * SECTOR_SIZE).min(CACHE_BYTES);
            let space = max_bytes - *cache_len;
            let take = (pkt.len() - src_off).min(space);
            self.cache[*cache_len..*cache_len + take].copy_from_slice(&pkt[src_off..src_off + take]);
            *cache_len += take;
            src_off += take;
            self.transferred += take as u32;
            self.bytes_written += take as u64;

            if *cache_len >= max_bytes {
                let flush_blocks = (*cache_len / SECTOR_SIZE) as u32;
                let flush_bytes = flush_blocks as usize * SECTOR_SIZE;
                if !*had_error
                    && self
                        .store
                        .write_blocks(*next_lba, &self.cache[..flush_bytes])
                        .is_err()
                {
                    *had_error = true;
                }
                *next_lba += flush_blocks;
                *blocks_left -= flush_blocks;
                *cache_len = 0;
            }
        }

        if *blocks_left == 0 || self.transferred >= self.expected_len {
            if *had_error {
                self.finish_fail(0x2A, Sense::MEDIUM_WRITE_ERROR);
            } else {
                self.finish_ok();
            }
        }
    }
}

#[cfg(feature = "picco")]
mod usb_class {
    use super::*;
    use usb_device::class_prelude::*;

    const USB_CLASS_MSC: u8 = 0x08;
    const MSC_SUBCLASS_SCSI: u8 = 0x06;
    const MSC_PROTOCOL_BOT: u8 = 0x50;

    const REQ_BOT_RESET: u8 = 0xFF;
    const REQ_GET_MAX_LUN: u8 = 0xFE;

    pub struct UsbMscClass<'a, B: UsbBus, S: BlockStore> {
        iface: InterfaceNumber,
        ep_in: EndpointIn<'a, B>,
        ep_out: EndpointOut<'a, B>,
        engine: MscEngine<S>,
        in_pending: [u8; MAX_PACKET_SIZE],
        in_pending_len: usize,
        waiting_in_unstall: bool,
        waiting_out_unstall: bool,
    }

    impl<'a, B: UsbBus, S: BlockStore> UsbMscClass<'a, B, S> {
        pub fn new(alloc: &'a UsbBusAllocator<B>, engine: MscEngine<S>) -> Self {
            Self {
                iface: alloc.interface(),
                ep_in: alloc.bulk(MAX_PACKET_SIZE as u16),
                ep_out: alloc.bulk(MAX_PACKET_SIZE as u16),
                engine,
                in_pending: [0; MAX_PACKET_SIZE],
                in_pending_len: 0,
                waiting_in_unstall: false,
                waiting_out_unstall: false,
            }
        }

        pub fn engine(&self) -> &MscEngine<S> {
            &self.engine
        }

        pub fn into_store(self) -> S {
            self.engine.into_store()
        }

        pub fn ep_in_index(&self) -> usize {
            self.ep_in.address().index()
        }

        pub fn ep_out_index(&self) -> usize {
            self.ep_out.address().index()
        }

        /// Pump pending Bulk IN/OUT traffic. Returns `(active, unstalled_in, unstalled_out)`.
        pub fn service(&mut self, bus: &B) -> (bool, bool, bool) {
            let mut active = false;

            if self.engine.phase() == Phase::Fault {
                self.ep_in.stall();
                self.ep_out.stall();
                return (false, false, false);
            }

            // Wait for host CLEAR_FEATURE(ENDPOINT_HALT) after a BOT §6.7 stall.
            // Return immediately on unstall so caller resets SD0PID BEFORE CSW write.
            if self.waiting_in_unstall {
                if bus.is_stalled(self.ep_in.address()) {
                    return (false, false, false);
                }
                self.waiting_in_unstall = false;
                return (true, true, false);
            }
            if self.waiting_out_unstall {
                if bus.is_stalled(self.ep_out.address()) {
                    return (false, false, false);
                }
                self.waiting_out_unstall = false;
                return (true, false, true);
            }

            if self.in_pending_len > 0 {
                match self.ep_in.write(&self.in_pending[..self.in_pending_len]) {
                    Ok(_) => {
                        self.in_pending_len = 0;
                        active = true;
                    }
                    Err(UsbError::WouldBlock) => return (active, false, false),
                    Err(_) => return (active, false, false),
                }
            }

            if matches!(self.engine.phase(), Phase::Idle | Phase::DataOut) {
                let mut rx = [0u8; MAX_PACKET_SIZE];
                match self.ep_out.read(&mut rx) {
                    Ok(n) => {
                        self.engine.on_out_packet(&rx[..n]);
                        active = true;
                    }
                    Err(UsbError::WouldBlock) => {}
                    Err(_) => {}
                }
            }

            // If the command transitioned to SendCsw with a BOT §6.7 stall
            // requirement, stall the endpoint now and hold the CSW until host
            // clears the halt.
            if self.in_pending_len == 0 {
                let (stall_in, stall_out) = self.engine.take_pending_stall();
                if stall_in {
                    self.ep_in.stall();
                    self.waiting_in_unstall = true;
                    return (true, false, false);
                }
                if stall_out {
                    self.ep_out.stall();
                    self.waiting_out_unstall = true;
                    return (true, false, false);
                }
            }

            if matches!(self.engine.phase(), Phase::DataIn | Phase::Status) {
                let mut tx = [0u8; MAX_PACKET_SIZE];
                if let Some(n) = self.engine.next_in_packet(&mut tx) {
                    match self.ep_in.write(&tx[..n]) {
                        Ok(_) => active = true,
                        Err(UsbError::WouldBlock) => {
                            self.in_pending[..n].copy_from_slice(&tx[..n]);
                            self.in_pending_len = n;
                        }
                        Err(_) => {}
                    }
                }
            }

            (active, false, false)
        }
    }

    impl<B: UsbBus, S: BlockStore> UsbClass<B> for UsbMscClass<'_, B, S> {
        fn get_configuration_descriptors(
            &self,
            writer: &mut DescriptorWriter,
        ) -> usb_device::Result<()> {
            writer.interface(
                self.iface,
                USB_CLASS_MSC,
                MSC_SUBCLASS_SCSI,
                MSC_PROTOCOL_BOT,
            )?;
            writer.endpoint(&self.ep_in)?;
            writer.endpoint(&self.ep_out)?;
            Ok(())
        }

        fn reset(&mut self) {
            self.engine.reset_bot();
            self.in_pending_len = 0;
            self.waiting_in_unstall = false;
            self.waiting_out_unstall = false;
        }

        fn control_in(&mut self, xfer: ControlIn<B>) {
            let req = xfer.request();
            if req.request_type == control::RequestType::Class
                && req.recipient == control::Recipient::Interface
                && req.index == u8::from(self.iface) as u16
                && req.request == REQ_GET_MAX_LUN
            {
                let _ = xfer.accept_with(&[0u8]);
            }
        }

        fn control_out(&mut self, xfer: ControlOut<B>) {
            let req = xfer.request();
            if req.request_type == control::RequestType::Class
                && req.recipient == control::Recipient::Interface
                && req.index == u8::from(self.iface) as u16
                && req.request == REQ_BOT_RESET
            {
                self.engine.reset_bot();
                self.in_pending_len = 0;
                self.waiting_in_unstall = false;
                self.waiting_out_unstall = false;
                let _ = xfer.accept();
            }
        }

        fn endpoint_out(&mut self, _addr: EndpointAddress) {}

        fn endpoint_in_complete(&mut self, _addr: EndpointAddress) {}
    }
}

#[cfg(feature = "picco")]
pub use usb_class::UsbMscClass;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    struct MemDisk {
        data: Vec<u8>,
    }

    impl MemDisk {
        fn new(blocks: u32) -> Self {
            Self {
                data: vec![0u8; blocks as usize * SECTOR_SIZE],
            }
        }
    }

    impl BlockStore for MemDisk {
        fn num_blocks(&mut self) -> Result<u32, BlockError> {
            Ok((self.data.len() / SECTOR_SIZE) as u32)
        }
        fn read_blocks(&mut self, lba: u32, buf: &mut [u8]) -> Result<(), BlockError> {
            let start = lba as usize * SECTOR_SIZE;
            let end = start + buf.len();
            if end > self.data.len() {
                return Err(BlockError);
            }
            buf.copy_from_slice(&self.data[start..end]);
            Ok(())
        }
        fn write_blocks(&mut self, lba: u32, buf: &[u8]) -> Result<(), BlockError> {
            let start = lba as usize * SECTOR_SIZE;
            let end = start + buf.len();
            if end > self.data.len() {
                return Err(BlockError);
            }
            self.data[start..end].copy_from_slice(buf);
            Ok(())
        }
    }

    fn cbw(tag: u32, len: u32, dir_in: bool, cb: &[u8]) -> [u8; CBW_LEN] {
        let mut p = [0u8; CBW_LEN];
        p[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        p[4..8].copy_from_slice(&tag.to_le_bytes());
        p[8..12].copy_from_slice(&len.to_le_bytes());
        p[12] = if dir_in { 0x80 } else { 0x00 };
        p[13] = 0;
        p[14] = cb.len() as u8;
        p[15..15 + cb.len()].copy_from_slice(cb);
        p
    }

    fn drain_in<S: BlockStore>(eng: &mut MscEngine<S>) -> (Vec<u8>, [u8; CSW_LEN]) {
        let mut data = Vec::new();
        let mut pkt = [0u8; MAX_PACKET_SIZE];
        while eng.phase() == Phase::DataIn {
            let n = eng.next_in_packet(&mut pkt).unwrap();
            data.extend_from_slice(&pkt[..n]);
        }
        assert_eq!(eng.phase(), Phase::Status);
        let _ = eng.take_pending_stall();
        let n = eng.next_in_packet(&mut pkt).unwrap();
        assert_eq!(n, CSW_LEN);
        let mut csw = [0u8; CSW_LEN];
        csw.copy_from_slice(&pkt[..CSW_LEN]);
        assert_eq!(eng.phase(), Phase::Idle);
        (data, csw)
    }

    #[test]
    fn inquiry_and_read_capacity_return_valid_scsi_responses() {
        let mut eng = MscEngine::new(MemDisk::new(64)).ok().unwrap();

        eng.on_out_packet(&cbw(1, 36, true, &[0x12, 0, 0, 0, 36, 0]));
        let (inq, csw) = drain_in(&mut eng);
        assert_eq!(inq.len(), 36);
        assert_eq!(&inq[8..12], b"PULP");
        assert_eq!(csw[12], CSW_STATUS_PASSED);

        eng.on_out_packet(&cbw(2, 8, true, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        let (cap, csw) = drain_in(&mut eng);
        assert_eq!(u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]), 63);
        assert_eq!(u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]), 512);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
    }

    #[test]
    fn write_10_and_read_10_round_trip_multi_sector_data() {
        let mut eng = MscEngine::new(MemDisk::new(64)).ok().unwrap();
        let blocks = 40u16; // spans >1 cache chunk (32 + 8 sectors)
        let total = blocks as usize * SECTOR_SIZE;
        let payload: Vec<u8> = (0..total).map(|i| ((i * 7 + 13) & 0xFF) as u8).collect();

        // WRITE (10) at LBA 3
        let mut cmd = [0u8; 10];
        cmd[0] = 0x2A;
        cmd[2..6].copy_from_slice(&3u32.to_be_bytes());
        cmd[7..9].copy_from_slice(&blocks.to_be_bytes());
        eng.on_out_packet(&cbw(10, total as u32, false, &cmd));
        for chunk in payload.chunks(MAX_PACKET_SIZE) {
            eng.on_out_packet(chunk);
        }
        let (_, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert_eq!(eng.bytes_written, total as u64);

        // READ (10) back from LBA 3
        cmd[0] = 0x28;
        eng.on_out_packet(&cbw(11, total as u32, true, &cmd));
        let (read_back, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert_eq!(read_back, payload);
        assert_eq!(eng.bytes_read, total as u64);
    }

    #[test]
    fn eject_marks_medium_not_present_and_reports_sense() {
        let mut eng = MscEngine::new(MemDisk::new(8)).ok().unwrap();
        // START STOP UNIT: LoEj=1, Start=0
        eng.on_out_packet(&cbw(20, 0, false, &[0x1B, 0, 0, 0, 0x02, 0]));
        let (_, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert!(eng.ejected);

        // TEST UNIT READY fails with NOT READY / MEDIUM NOT PRESENT
        eng.on_out_packet(&cbw(21, 0, false, &[0x00, 0, 0, 0, 0, 0]));
        let (_, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_FAILED);

        eng.on_out_packet(&cbw(22, 18, true, &[0x03, 0, 0, 0, 18, 0]));
        let (sense, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert_eq!((sense[2], sense[12], sense[13]), (0x02, 0x3A, 0x00));
    }

    #[test]
    fn out_of_range_lba_stalls_in_before_sending_failed_csw() {
        let mut eng = MscEngine::new(MemDisk::new(4)).ok().unwrap();
        let mut cmd = [0u8; 10];
        cmd[0] = 0x28;
        cmd[2..6].copy_from_slice(&3u32.to_be_bytes());
        cmd[7..9].copy_from_slice(&2u16.to_be_bytes());
        eng.on_out_packet(&cbw(30, 1024, true, &cmd));
        // Must request Bulk-IN STALL before exposing the CSW (BOT §6.7).
        let mut pkt = [0u8; MAX_PACKET_SIZE];
        assert!(eng.next_in_packet(&mut pkt).is_none());
        assert_eq!(eng.take_pending_stall(), (true, false));
        let (_, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_FAILED);
    }

    #[test]
    fn inquiry_evpd_and_read_capacity_16_succeed() {
        let mut eng = MscEngine::new(MemDisk::new(100)).ok().unwrap();
        eng.on_out_packet(&cbw(40, 12, true, &[0x12, 0x01, 0x80, 0, 12, 0]));
        let (vpd, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert_eq!(&vpd[4..12], b"PULP0001");

        let mut c16 = [0u8; 16];
        c16[0] = 0x9E;
        c16[1] = 0x10;
        c16[13] = 32;
        eng.on_out_packet(&cbw(41, 32, true, &c16));
        let (cap, csw) = drain_in(&mut eng);
        assert_eq!(csw[12], CSW_STATUS_PASSED);
        assert_eq!(u64::from_be_bytes(cap[0..8].try_into().unwrap()), 99);
    }
}
