use core::sync::atomic::{AtomicU32, Ordering};

const RTC_SESSION_MAGIC: u32 = 0x504C5053;
const RTC_SESSION_VERSION: u16 = 1;

pub const RTC_PAYLOAD_CAP: usize = 256;

#[derive(Clone, Copy)]
#[repr(C, align(4))]
struct RtcSession {
    magic: u32,
    version: u16,
    payload_len: u16,
    sequence: u32,
    checksum: u32,
    payload: [u8; RTC_PAYLOAD_CAP],
}

const _: () = assert!(core::mem::size_of::<RtcSession>() <= 512);

impl RtcSession {
    pub const fn zeroed() -> Self {
        Self {
            magic: 0,
            version: 0,
            payload_len: 0,
            sequence: 0,
            checksum: 0,
            payload: [0; RTC_PAYLOAD_CAP],
        }
    }
}

#[derive(Clone, Copy)]
pub struct LoadedSession {
    sequence: u32,
    payload_len: usize,
    payload: [u8; RTC_PAYLOAD_CAP],
}

impl LoadedSession {
    pub fn sequence(&self) -> u32 {
        self.sequence
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload[..self.payload_len]
    }
}

fn checksum(data: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in data {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[unsafe(link_section = ".rtc_fast.persistent")]
static mut RTC_SESSION: RtcSession = RtcSession::zeroed();

static SESSION_CONSUMED: AtomicU32 = AtomicU32::new(0);

pub fn load() -> Option<LoadedSession> {
    if SESSION_CONSUMED.load(Ordering::Relaxed) != 0 {
        return None;
    }

    let session = unsafe {
        let ptr = core::ptr::addr_of!(RTC_SESSION);
        core::ptr::read_volatile(ptr)
    };

    if session.magic != RTC_SESSION_MAGIC || session.version != RTC_SESSION_VERSION {
        return None;
    }

    let payload_len = session.payload_len as usize;
    if payload_len > RTC_PAYLOAD_CAP {
        return None;
    }

    if checksum(&session.payload[..payload_len]) != session.checksum {
        return None;
    }

    SESSION_CONSUMED.store(1, Ordering::Relaxed);

    Some(LoadedSession {
        sequence: session.sequence,
        payload_len,
        payload: session.payload,
    })
}

pub fn save(payload: &[u8]) -> Option<u32> {
    if payload.len() > RTC_PAYLOAD_CAP {
        return None;
    }

    unsafe {
        let ptr = core::ptr::addr_of_mut!(RTC_SESSION);
        let prev = core::ptr::read_volatile(ptr);
        let sequence = if prev.magic == RTC_SESSION_MAGIC || prev.version == RTC_SESSION_VERSION {
            prev.sequence.wrapping_add(1)
        } else {
            1
        };

        let mut session = RtcSession::zeroed();
        session.magic = RTC_SESSION_MAGIC;
        session.version = RTC_SESSION_VERSION;
        session.payload_len = payload.len() as u16;
        session.sequence = sequence;
        session.checksum = checksum(payload);
        session.payload[..payload.len()].copy_from_slice(payload);

        core::ptr::write_volatile(ptr, session);
        Some(sequence)
    }
}

pub fn clear() {
    unsafe {
        let ptr = core::ptr::addr_of_mut!(RTC_SESSION);
        let mut session = core::ptr::read_volatile(ptr);
        session.magic = 0;
        session.payload_len = 0;
        session.checksum = 0;
        core::ptr::write_volatile(ptr, session);
    }
}

pub fn saved_sequence() -> u32 {
    unsafe {
        let ptr = core::ptr::addr_of!(RTC_SESSION);
        core::ptr::read_volatile(core::ptr::addr_of!((*ptr).sequence))
    }
}
