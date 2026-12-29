// OS-level bounded RAM LRU ring cache for decoded book covers.
//
// Keeps small 44x56 list thumbnails (~616 B each on Picco, ~336 B on X4) and
// recent full-size Home covers resident in RAM across app transitions and book
// explorer page turns so revisiting or paging through Files renders all cached
// covers in a single frame with zero SD I/O or CPU rescaling.

use alloc::vec::Vec;

use crate::board::caps;

// Bounded capacities tuned to each board's heap (Picco: 4 MB PSRAM, X4: 170 KB DRAM).
pub const THUMB_SLOTS: usize = if caps::HAS_PSRAM { 32 } else { 16 };
pub const HERO_SLOTS: usize = if caps::HAS_PSRAM { 4 } else { 1 };

#[derive(Clone)]
pub struct CachedBitmap {
    pub width: u16,
    pub height: u16,
    pub stride: usize,
    pub is_2bpp: bool,
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub enum CoverLookup<'a> {
    Hit(&'a CachedBitmap),
    NoCover,
    Miss,
}

struct Slot {
    hash: u32,
    file_size: u32,
    stamp: u32,
    occupied: bool,
    bitmap: Option<CachedBitmap>,
}

impl Slot {
    const EMPTY: Self = Self {
        hash: 0,
        file_size: 0,
        stamp: 0,
        occupied: false,
        bitmap: None,
    };
}

struct RingPool<const N: usize> {
    slots: [Slot; N],
    clock: u32,
}

impl<const N: usize> RingPool<N> {
    const fn new() -> Self {
        Self {
            slots: [const { Slot::EMPTY }; N],
            clock: 0,
        }
    }

    fn next_stamp(&mut self) -> u32 {
        self.clock = self.clock.wrapping_add(1);
        if self.clock == 0 {
            // Avoid wrap collision by resetting stamps monotonically.
            for (i, s) in self.slots.iter_mut().enumerate() {
                if s.occupied {
                    s.stamp = (i + 1) as u32;
                }
            }
            self.clock = (N + 1) as u32;
        }
        self.clock
    }

    fn get(&mut self, hash: u32, file_size: u32) -> CoverLookup<'_> {
        let mut hit_idx = None;
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.occupied && slot.hash == hash && slot.file_size == file_size {
                hit_idx = Some(i);
                break;
            }
        }
        let Some(idx) = hit_idx else {
            return CoverLookup::Miss;
        };
        let stamp = self.next_stamp();
        self.slots[idx].stamp = stamp;
        match self.slots[idx].bitmap.as_ref() {
            Some(bmp) => CoverLookup::Hit(bmp),
            None => CoverLookup::NoCover,
        }
    }

    fn put(&mut self, hash: u32, file_size: u32, bitmap: Option<CachedBitmap>) {
        // Update existing entry for this book hash in place if present.
        let mut target = None;
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.occupied && slot.hash == hash {
                target = Some(i);
                break;
            }
        }
        // Otherwise pick the first empty slot, or evict the least-recently-used slot.
        let idx = target.unwrap_or_else(|| {
            let mut best_idx = 0usize;
            let mut oldest = u32::MAX;
            for (i, slot) in self.slots.iter().enumerate() {
                if !slot.occupied {
                    return i;
                }
                if slot.stamp < oldest {
                    oldest = slot.stamp;
                    best_idx = i;
                }
            }
            best_idx
        });

        let stamp = self.next_stamp();
        self.slots[idx] = Slot {
            hash,
            file_size,
            stamp,
            occupied: true,
            bitmap,
        };
    }

    fn evict(&mut self, hash: u32) {
        for slot in &mut self.slots {
            if slot.occupied && slot.hash == hash {
                *slot = Slot::EMPTY;
            }
        }
    }

    fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = Slot::EMPTY;
        }
        self.clock = 0;
    }
}

pub struct CoverRingCache {
    thumbs: RingPool<THUMB_SLOTS>,
    heroes: RingPool<HERO_SLOTS>,
}

impl Default for CoverRingCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CoverRingCache {
    pub const fn new() -> Self {
        Self {
            thumbs: RingPool::new(),
            heroes: RingPool::new(),
        }
    }

    pub fn get_thumb(&mut self, hash: u32, file_size: u32) -> CoverLookup<'_> {
        self.thumbs.get(hash, file_size)
    }

    pub fn put_thumb(&mut self, hash: u32, file_size: u32, bitmap: Option<CachedBitmap>) {
        self.thumbs.put(hash, file_size, bitmap);
    }

    pub fn get_hero(&mut self, hash: u32, file_size: u32) -> CoverLookup<'_> {
        self.heroes.get(hash, file_size)
    }

    pub fn put_hero(&mut self, hash: u32, file_size: u32, bitmap: Option<CachedBitmap>) {
        self.heroes.put(hash, file_size, bitmap);
    }

    pub fn evict(&mut self, hash: u32) {
        self.thumbs.evict(hash);
        self.heroes.evict(hash);
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.heroes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: u16) -> CachedBitmap {
        CachedBitmap {
            width: w,
            height: 56,
            stride: 11,
            is_2bpp: true,
            data: Vec::from([0xAA; 16]),
        }
    }

    #[test]
    fn hit_nocover_size_invalidation_and_eviction() {
        let mut cache = CoverRingCache::new();
        assert!(matches!(cache.get_thumb(1, 100), CoverLookup::Miss));

        cache.put_thumb(1, 100, Some(sample(40)));
        assert!(matches!(
            cache.get_thumb(1, 100),
            CoverLookup::Hit(b) if b.width == 40
        ));
        // Changed file_size invalidates automatically.
        assert!(matches!(cache.get_thumb(1, 200), CoverLookup::Miss));

        // NoCover sentinel caches cleanly too.
        cache.put_thumb(2, 50, None);
        assert!(matches!(cache.get_thumb(2, 50), CoverLookup::NoCover));

        cache.evict(1);
        assert!(matches!(cache.get_thumb(1, 100), CoverLookup::Miss));
        assert!(matches!(cache.get_thumb(2, 50), CoverLookup::NoCover));
    }

    #[test]
    fn lru_evicts_oldest_untouched_slot() {
        let mut pool = RingPool::<2>::new();
        pool.put(10, 1, Some(sample(10)));
        pool.put(20, 1, Some(sample(20)));
        // Touch 10 so 20 becomes least recently used.
        assert!(matches!(pool.get(10, 1), CoverLookup::Hit(_)));
        pool.put(30, 1, Some(sample(30)));

        assert!(matches!(pool.get(10, 1), CoverLookup::Hit(_)));
        assert!(matches!(pool.get(30, 1), CoverLookup::Hit(_)));
        assert!(matches!(pool.get(20, 1), CoverLookup::Miss));
    }
}
