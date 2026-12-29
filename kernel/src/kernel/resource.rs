// Conservative heap admission for work with large, temporary allocations.
//
// The heap allocator cannot predict allocations made inside format/image
// decoders, so callers reserve headroom for those peaks rather than relying
// on an allocation failure to recover.

use esp_alloc::HEAP;

// Keep room for the scheduler, input handling, and error paths.  This is
// deliberately a floor, not a promise about the allocator's fragmentation.
pub const HEAP_SAFETY_RESERVE: usize = 16 * 1024;

#[inline]
pub fn heap_free_bytes() -> usize {
    let stats = HEAP.stats();
    stats.size.saturating_sub(stats.current_usage)
}

#[inline]
pub fn heap_allows(additional: usize) -> bool {
    heap_free_bytes() >= additional.saturating_add(HEAP_SAFETY_RESERVE)
}

#[inline]
pub fn heap_admission(additional: usize, label: &str) -> bool {
    let free = heap_free_bytes();
    let needed = additional.saturating_add(HEAP_SAFETY_RESERVE);
    if free < needed {
        log::warn!(
            "heap: denying {} allocation (need {} KB including reserve, free {} KB)",
            label,
            needed / 1024,
            free / 1024,
        );
        false
    } else {
        true
    }
}
