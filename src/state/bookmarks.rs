use crate::drivers::storage::TITLE_CAP;
use crate::kernel::KernelHandle;

pub fn fnv1a_icase(data: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in data {
        h ^= b.to_ascii_lowercase() as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn write_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

pub const BOOKMARK_FILE: &str = "BKMK.BIN";
const BOOKMARK_FILE_A: &str = "BKMKA.BIN";
const BOOKMARK_FILE_B: &str = "BKMKB.BIN";
pub const SLOTS: usize = 16;
pub const RECORD_LEN: usize = 48;
pub const FILE_LEN: usize = SLOTS * RECORD_LEN;
pub const FILENAME_CAP: usize = 32;
const HEADER_LEN: usize = 16;
const FILE_MAGIC: [u8; 4] = *b"PBM2";
const FILE_COMMIT: u32 = 0xC0DE_CAFE;
const MAX_FILE_LEN: usize = HEADER_LEN + FILE_LEN;

fn checksum(data: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for &byte in data {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn generation_is_newer(candidate: u16, current: u16) -> bool {
    candidate != current && candidate.wrapping_sub(current) < 0x8000
}

#[derive(Clone, Copy)]
pub struct BookmarkSlot {
    pub name_hash: u32,
    pub byte_offset: u32,
    pub chapter: u16,
    pub valid: bool,
    pub generation: u16,
    pub name_len: u8,
    pub filename: [u8; FILENAME_CAP],
}

impl BookmarkSlot {
    pub const EMPTY: Self = Self {
        name_hash: 0,
        byte_offset: 0,
        chapter: 0,
        valid: false,
        generation: 0,
        name_len: 0,
        filename: [0u8; FILENAME_CAP],
    };

    pub fn filename_str(&self) -> &str {
        core::str::from_utf8(&self.filename[..self.name_len as usize]).unwrap_or("?")
    }

    fn decode(rec: &[u8]) -> Self {
        if rec.len() < RECORD_LEN {
            return Self::EMPTY;
        }
        let name_len = rec[14].min(FILENAME_CAP as u8);
        let mut filename = [0u8; FILENAME_CAP];
        filename[..name_len as usize].copy_from_slice(&rec[16..16 + name_len as usize]);

        Self {
            name_hash: read_u32_le(rec, 0),
            byte_offset: read_u32_le(rec, 4),
            chapter: read_u16_le(rec, 8),
            valid: read_u16_le(rec, 10) & 1 != 0,
            generation: read_u16_le(rec, 12),
            name_len,
            filename,
        }
    }

    fn encode(&self) -> [u8; RECORD_LEN] {
        let mut rec = [0u8; RECORD_LEN];
        write_u32_le(&mut rec, 0, self.name_hash);
        write_u32_le(&mut rec, 4, self.byte_offset);
        write_u16_le(&mut rec, 8, self.chapter);
        write_u16_le(&mut rec, 10, if self.valid { 1 } else { 0 });
        write_u16_le(&mut rec, 12, self.generation);
        rec[14] = self.name_len;
        rec[16..16 + self.name_len as usize]
            .copy_from_slice(&self.filename[..self.name_len as usize]);
        rec
    }

    fn matches_name(&self, name: &[u8]) -> bool {
        self.name_len as usize == name.len()
            && self.filename[..self.name_len as usize].eq_ignore_ascii_case(name)
    }
}

#[derive(Clone, Copy)]
pub struct BmListEntry {
    pub filename: [u8; FILENAME_CAP],
    pub name_len: u8,
    pub chapter: u16,
    pub title: [u8; TITLE_CAP],
    pub title_len: u8,
}

impl BmListEntry {
    pub const EMPTY: Self = Self {
        filename: [0u8; FILENAME_CAP],
        name_len: 0,
        chapter: 0,
        title: [0u8; TITLE_CAP],
        title_len: 0,
    };

    pub fn filename_str(&self) -> &str {
        core::str::from_utf8(&self.filename[..self.name_len as usize]).unwrap_or("?")
    }

    pub fn display_name(&self) -> &str {
        if self.title_len > 0 {
            core::str::from_utf8(&self.title[..self.title_len as usize])
                .unwrap_or(self.filename_str())
        } else {
            self.filename_str()
        }
    }

    pub fn set_title(&mut self, s: &[u8]) {
        let mut n = s.len().min(TITLE_CAP);
        if n < s.len() {
            while n > 0 && (s[n] & 0xC0) == 0x80 {
                n -= 1;
            }
        }
        self.title[..n].copy_from_slice(&s[..n]);
        self.title_len = n as u8;
    }
}

pub struct BookmarkCache {
    slots: [BookmarkSlot; SLOTS],
    count: usize,
    dirty: bool,
    loaded: bool,
    active_file: u8,
    active_generation: u16,
}

impl Default for BookmarkCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BookmarkCache {
    pub const fn new() -> Self {
        Self {
            slots: [BookmarkSlot::EMPTY; SLOTS],
            count: 0,
            dirty: false,
            loaded: false,
            active_file: 0,
            active_generation: 0,
        }
    }

    pub fn ensure_loaded(&mut self, k: &mut KernelHandle<'_>) {
        if self.loaded {
            return;
        }
        self.force_load(k);
    }

    pub fn force_load(&mut self, k: &mut KernelHandle<'_>) {
        let mut buf = [0u8; MAX_FILE_LEN];
        let mut loaded_new = false;
        let mut best_generation = 0u16;
        let mut best_file = 0u8;
        let mut best_count = 0usize;

        for (file_id, name) in [(0u8, BOOKMARK_FILE_A), (1u8, BOOKMARK_FILE_B)] {
            let (size, n) = match k.read_app_data_start(name, &mut buf) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let size = size as usize;
            if !(HEADER_LEN..=MAX_FILE_LEN).contains(&size)
                || n != size
                || buf[..4] != FILE_MAGIC
                || buf[4] != 2
                || read_u32_le(&buf, 12) != FILE_COMMIT
            {
                continue;
            }

            let count = buf[5] as usize;
            if count > SLOTS
                || size != HEADER_LEN + count * RECORD_LEN
                || read_u32_le(&buf, 8) != checksum(&buf[HEADER_LEN..size])
            {
                continue;
            }

            let generation = read_u16_le(&buf, 6);
            if !loaded_new || generation_is_newer(generation, best_generation) {
                for (i, slot) in self.slots.iter_mut().enumerate().take(count) {
                    let base = HEADER_LEN + i * RECORD_LEN;
                    *slot = BookmarkSlot::decode(&buf[base..base + RECORD_LEN]);
                }
                best_count = count;
                best_generation = generation;
                best_file = file_id;
                loaded_new = true;
            }
        }

        let slot_count = if loaded_new {
            self.active_file = best_file;
            self.active_generation = best_generation;
            best_count
        } else {
            // Compatibility with the pre-transactional single-file format.
            let mut legacy = [0u8; FILE_LEN];
            let count = match k.read_app_data_start(BOOKMARK_FILE, &mut legacy) {
                Ok((_, n)) => (n / RECORD_LEN).min(SLOTS),
                Err(_) => 0,
            };
            for (i, slot) in self.slots.iter_mut().enumerate().take(count) {
                let base = i * RECORD_LEN;
                *slot = BookmarkSlot::decode(&legacy[base..base + RECORD_LEN]);
            }
            self.active_file = 0;
            self.active_generation = 0;
            count
        };

        self.slots[slot_count..SLOTS].fill(BookmarkSlot::EMPTY);

        self.count = slot_count;
        self.dirty = false;
        self.loaded = true;

        log::info!("bookmarks: loaded {} slots from SD", slot_count);
    }

    pub fn find(&self, filename: &[u8]) -> Option<BookmarkSlot> {
        if !self.loaded {
            return None;
        }

        let key = fnv1a_icase(filename);
        for slot in &self.slots[..self.count] {
            if slot.valid && slot.name_hash == key && slot.matches_name(filename) {
                return Some(*slot);
            }
        }
        None
    }

    pub fn load_all(&self, out: &mut [BmListEntry]) -> usize {
        if !self.loaded {
            return 0;
        }

        let mut gens = [0u16; SLOTS];
        let mut count = 0usize;

        for slot in &self.slots[..self.count] {
            if count >= out.len() {
                break;
            }
            if slot.valid && slot.name_len > 0 {
                gens[count] = slot.generation;
                out[count] = BmListEntry {
                    filename: slot.filename,
                    name_len: slot.name_len,
                    chapter: slot.chapter,
                    title: [0u8; TITLE_CAP],
                    title_len: 0,
                };
                count += 1;
            }
        }

        for i in 1..count {
            let key_gen = gens[i];
            let key_entry = out[i];
            let mut j = i;
            while j > 0 && gens[j - 1] < key_gen {
                gens[j] = gens[j - 1];
                out[j] = out[j - 1];
                j -= 1;
            }
            gens[j] = key_gen;
            out[j] = key_entry;
        }

        count
    }

    pub fn save(&mut self, filename: &[u8], byte_offset: u32, chapter: u16) {
        if !self.loaded {
            log::warn!("bookmarks: save called before load, ignoring");
            return;
        }

        let key = fnv1a_icase(filename);

        let mut max_gen: u16 = 0;
        let mut target: Option<usize> = None;
        let mut first_free: Option<usize> = None;
        let mut lru_slot: Option<usize> = None;
        let mut lru_gen: u16 = u16::MAX;

        // Scan all slots so max_gen reflects the newest bookmark across the
        // entire table even when updating an existing slot near index 0.
        for (i, slot) in self.slots[..self.count].iter().enumerate() {
            if !slot.valid {
                if first_free.is_none() {
                    first_free = Some(i);
                }
                continue;
            }

            if slot.generation > max_gen {
                max_gen = slot.generation;
            }
            if slot.generation < lru_gen {
                lru_gen = slot.generation;
                lru_slot = Some(i);
            }

            if target.is_none() && slot.name_hash == key && slot.matches_name(filename) {
                if slot.byte_offset == byte_offset && slot.chapter == chapter {
                    return;
                }
                target = Some(i);
            }
        }

        let write_slot = target.or(first_free).unwrap_or_else(|| {
            if self.count >= SLOTS {
                lru_slot.unwrap_or(0)
            } else {
                self.count
            }
        });

        let generation = max_gen.wrapping_add(1);
        let name_len = filename.len().min(FILENAME_CAP);

        let mut new_slot = BookmarkSlot {
            name_hash: key,
            byte_offset,
            chapter,
            valid: true,
            generation,
            name_len: name_len as u8,
            filename: [0u8; FILENAME_CAP],
        };
        new_slot.filename[..name_len].copy_from_slice(&filename[..name_len]);

        self.slots[write_slot] = new_slot;

        if write_slot >= self.count {
            self.count = write_slot + 1;
        }

        self.dirty = true;

        log::info!(
            "bookmark: cached off={} ch={} gen={} for {:?}",
            byte_offset,
            chapter,
            generation,
            core::str::from_utf8(filename).unwrap_or("?"),
        );
    }

    pub fn remove(&mut self, filename: &[u8]) {
        if !self.loaded {
            return;
        }
        let key = fnv1a_icase(filename);
        for slot in &mut self.slots[..self.count] {
            if slot.valid && slot.name_hash == key && slot.matches_name(filename) {
                slot.valid = false;
                self.dirty = true;
                log::info!(
                    "bookmark: removed {:?}",
                    core::str::from_utf8(filename).unwrap_or("?")
                );
                return;
            }
        }
    }

    pub fn flush(&mut self, k: &mut KernelHandle<'_>) {
        if !self.dirty || !self.loaded {
            return;
        }

        let file_len = self.count * RECORD_LEN;
        let mut buf = [0u8; MAX_FILE_LEN];

        for (i, slot) in self.slots[..self.count].iter().enumerate() {
            let base = HEADER_LEN + i * RECORD_LEN;
            let rec = slot.encode();
            buf[base..base + RECORD_LEN].copy_from_slice(&rec);
        }

        buf[..4].copy_from_slice(&FILE_MAGIC);
        buf[4] = 2;
        buf[5] = self.count as u8;
        let generation = self.active_generation.wrapping_add(1);
        buf[6..8].copy_from_slice(&generation.to_le_bytes());
        let payload_checksum = checksum(&buf[HEADER_LEN..HEADER_LEN + file_len]);
        buf[8..12].copy_from_slice(&payload_checksum.to_le_bytes());
        buf[12..16].copy_from_slice(&FILE_COMMIT.to_le_bytes());

        let (target, target_id) = if self.active_file == 0 {
            (BOOKMARK_FILE_B, 1)
        } else {
            (BOOKMARK_FILE_A, 0)
        };
        match k.write_app_data(target, &buf[..HEADER_LEN + file_len]) {
            Ok(_) => {
                self.dirty = false;
                self.active_file = target_id;
                self.active_generation = generation;
                log::info!("bookmarks: flushed {} slots to SD", self.count);
            }
            Err(e) => {
                log::warn!("bookmarks: flush failed: {}", e);
            }
        }
    }
}
