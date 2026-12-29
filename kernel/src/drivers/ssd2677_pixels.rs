// Retained-frame diff for the SSD2677: pure logic, tested natively.
//
// Each pixel is sent as (old, new). The gray pass reuses the same encoding as
// (hi, lo): 01 = dark gray, 10 = light gray, 00/11 = leave alone. Gray pixels
// are first driven black by the main waveform, then lightened by the gray one.

pub const PLANE_BYTES: usize = 48_000;
pub const PLANES_BYTES: usize = PLANE_BYTES * 5;

pub fn pack_pixels(old: u8, new: u8) -> [u8; 2] {
    fn spread(byte: u8) -> u16 {
        let mut x = byte as u16;
        x = (x | (x << 4)) & 0x0f0f;
        x = (x | (x << 2)) & 0x3333;
        (x | (x << 1)) & 0x5555
    }
    ((spread(old) << 1) | spread(new)).to_be_bytes()
}

pub struct RetainedFrame {
    bw: &'static mut [u8],
    // gray currently visible on the panel
    shown_hi: &'static mut [u8],
    shown_lo: &'static mut [u8],
    // gray the next gray pass has to add
    pending_hi: &'static mut [u8],
    pending_lo: &'static mut [u8],
    gray_pending: bool,
}

impl RetainedFrame {
    pub fn new(planes: &'static mut [u8]) -> Self {
        assert_eq!(planes.len(), PLANES_BYTES);
        let (bw, rest) = planes.split_at_mut(PLANE_BYTES);
        let (shown_hi, rest) = rest.split_at_mut(PLANE_BYTES);
        let (shown_lo, rest) = rest.split_at_mut(PLANE_BYTES);
        let (pending_hi, pending_lo) = rest.split_at_mut(PLANE_BYTES);
        let mut frame = Self {
            bw,
            shown_hi,
            shown_lo,
            pending_hi,
            pending_lo,
            gray_pending: false,
        };
        frame.reset();
        frame
    }

    pub fn reset(&mut self) {
        self.bw.fill(0xff);
        for plane in [
            &mut *self.shown_hi,
            &mut *self.shown_lo,
            &mut *self.pending_hi,
            &mut *self.pending_lo,
        ] {
            plane.fill(0);
        }
        self.gray_pending = false;
    }

    pub fn gray_pending(&self) -> bool {
        self.gray_pending
    }

    pub fn begin(&mut self) {
        self.gray_pending = false;
    }

    // Diff one chunk against the retained frame, retain it, and encode it into
    // `out`. `full` drives every pixel. Returns the number of changed bytes.
    #[inline(never)]
    pub fn pack(
        &mut self,
        start: usize,
        new: &[u8],
        gray: Option<(&[u8], &[u8])>,
        full: bool,
        out: &mut [u8],
    ) -> usize {
        let range = start..start + new.len();
        let bw = &mut self.bw[range.clone()];
        let shown_hi = &mut self.shown_hi[range.clone()];
        let shown_lo = &mut self.shown_lo[range.clone()];
        let pending_hi = &mut self.pending_hi[range.clone()];
        let pending_lo = &mut self.pending_lo[range];
        // Most of a page's strips are plain and unchanged; skip the per-pixel
        // work, which reads five PSRAM planes.
        let plain = |plane: &[u8]| plane.iter().all(|&b| b == 0);
        if !full && gray.is_none() && *bw == *new && plain(shown_hi) && plain(shown_lo) {
            pending_hi.fill(0);
            pending_lo.fill(0);
            for (&pixels, pair) in new.iter().zip(out.chunks_exact_mut(2)) {
                pair.copy_from_slice(&pack_pixels(pixels, pixels));
            }
            return 0;
        }
        let mut changed_bytes = 0;
        let mut any_gray = 0;
        for (i, &new) in new.iter().enumerate() {
            let (hi, lo) = gray.map_or((0, 0), |(hi, lo)| (hi[i], lo[i]));
            let (old, old_hi, old_lo) = (bw[i], shown_hi[i], shown_lo[i]);
            let changed = if full {
                0xff
            } else {
                (old ^ new) | (old_hi ^ hi) | (old_lo ^ lo)
            };
            // Gray has no old/new code of its own, so any pixel that is or
            // becomes gray is driven all the way.
            let drive = if full {
                0xff
            } else {
                changed & (old_hi | old_lo | hi | lo)
            };
            let from = (old & !drive) | (!new & drive);
            changed_bytes += usize::from(changed != 0);
            shown_hi[i] = old_hi & !changed;
            shown_lo[i] = old_lo & !changed;
            pending_hi[i] = hi & changed;
            pending_lo[i] = lo & changed;
            any_gray |= (hi | lo) & changed;
            bw[i] = new;
            out[i * 2..i * 2 + 2].copy_from_slice(&pack_pixels(from, new));
        }
        self.gray_pending |= any_gray != 0;
        changed_bytes
    }

    // Encode one chunk for the single-pass 4-gray full-screen waveform
    // (`00`=black, `01`=dark gray, `10`=light gray, `11`=white) and record
    // the gray planes as already shown so no second pass is needed.
    #[inline(never)]
    pub fn pack_full_gray(
        &mut self,
        start: usize,
        new: &[u8],
        gray: Option<(&[u8], &[u8])>,
        out: &mut [u8],
    ) {
        let range = start..start + new.len();
        let bw = &mut self.bw[range.clone()];
        let shown_hi = &mut self.shown_hi[range.clone()];
        let shown_lo = &mut self.shown_lo[range.clone()];
        let pending_hi = &mut self.pending_hi[range.clone()];
        let pending_lo = &mut self.pending_lo[range];
        pending_hi.fill(0);
        pending_lo.fill(0);
        for (i, &new) in new.iter().enumerate() {
            let (hi, lo) = gray.map_or((0, 0), |(hi, lo)| (hi[i], lo[i]));
            bw[i] = new;
            shown_hi[i] = hi;
            shown_lo[i] = lo;
            out[i * 2..i * 2 + 2].copy_from_slice(&pack_pixels(new | hi, new | lo));
        }
    }

    // Encode one chunk of the gray pass and record it as shown.
    pub fn pack_gray(&mut self, start: usize, out: &mut [u8]) {
        for (i, pair) in out.chunks_exact_mut(2).enumerate() {
            let index = start + i;
            let (hi, lo) = (self.pending_hi[index], self.pending_lo[index]);
            self.shown_hi[index] |= hi;
            self.shown_lo[index] |= lo;
            pair.copy_from_slice(&pack_pixels(hi, lo));
        }
        self.gray_pending = false;
    }
}

// Small enough to be touch feedback: a pressed row, a slider, a progress bar.
pub fn is_feedback_area(area: u32) -> bool {
    area <= 480 * 800 / 4
}

// Mode 3 is fast but weak. It suits touch feedback; using it to erase a page
// of ink or to prepare gray leaves ghosts.
pub fn use_fast_feedback(area: u32, changed_bytes: usize, gray_pending: bool) -> bool {
    !gray_pending && is_feedback_area(area) && changed_bytes <= PLANE_BYTES / 8
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{boxed::Box, vec};

    fn frame() -> RetainedFrame {
        RetainedFrame::new(Box::leak(vec![0u8; PLANES_BYTES].into_boxed_slice()))
    }

    #[test]
    fn encodes_old_in_high_bit_and_new_in_low_bit() {
        for old in 0..=255u8 {
            for new in 0..=255u8 {
                let mut expected = 0u16;
                for bit in (0..8).rev() {
                    expected = (expected << 2)
                        | (((old >> bit) & 1) as u16) << 1
                        | ((new >> bit) & 1) as u16;
                }
                assert_eq!(pack_pixels(old, new), expected.to_be_bytes());
            }
        }
    }

    #[test]
    fn full_gray_packs_all_four_levels_in_one_pass() {
        let mut frame = frame();
        let mut out = [0; 2];
        // bit 7 = white (new=1), bit 6 = light gray (hi=1), bit 5 = dark gray (lo=1), bit 4 = black
        frame.begin();
        frame.pack_full_gray(0, &[0x80], Some((&[0x40], &[0x20])), &mut out);
        assert_eq!(out, pack_pixels(0xc0, 0xa0));
        assert!(!frame.gray_pending());
        // Follow-up partial with identical pixels must see zero changes.
        frame.begin();
        let changed = frame.pack(0, &[0x80], Some((&[0x40], &[0x20])), false, &mut out);
        assert_eq!(changed, 0);
        assert!(!frame.gray_pending());
    }

    #[test]
    fn unchanged_gray_is_left_alone_and_removed_gray_is_driven_out() {
        let mut frame = frame();
        let mut out = [0; 2];
        // black pixel that will become light gray
        frame.begin();
        frame.pack(0, &[0x7f], Some((&[0x80], &[0])), false, &mut out);
        assert_eq!(out, pack_pixels(0xff, 0x7f));
        assert!(frame.gray_pending());
        frame.pack_gray(0, &mut out);
        assert_eq!(out, pack_pixels(0x80, 0));
        assert!(!frame.gray_pending());

        // same frame again: nothing driven, no second gray pass
        frame.begin();
        let changed = frame.pack(0, &[0x7f], Some((&[0x80], &[0])), false, &mut out);
        assert_eq!((changed, out), (0, pack_pixels(0x7f, 0x7f)));
        assert!(!frame.gray_pending());

        // gray -> black has no black/white change but must still be driven
        frame.begin();
        let changed = frame.pack(0, &[0x7f], None, false, &mut out);
        assert_eq!((changed, out), (1, pack_pixels(0xff, 0x7f)));
        assert!(!frame.gray_pending());
    }

    #[test]
    fn a_skipped_gray_pass_is_repeated_by_the_next_frame() {
        let mut frame = frame();
        let mut out = [0; 2];
        for _ in 0..2 {
            frame.begin();
            frame.pack(0, &[0x7f], Some((&[0x80], &[0])), false, &mut out);
            assert!(frame.gray_pending());
            assert_eq!(out, pack_pixels(0xff, 0x7f));
        }
    }

    #[test]
    fn full_frame_drives_every_pixel() {
        let mut frame = frame();
        let mut out = [0; 4];
        frame.begin();
        assert_eq!(frame.pack(8, &[0xf0, 0x0f], None, true, &mut out), 2);
        assert_eq!(out[..2], pack_pixels(0x0f, 0xf0));
        assert_eq!(out[2..], pack_pixels(0xf0, 0x0f));
    }

    #[test]
    fn weak_waveform_is_kept_for_small_feedback() {
        assert!(use_fast_feedback(480 * 60, 400, false));
        assert!(!use_fast_feedback(480 * 60, 400, true));
        // a sparse page behind the shade changes few bytes but is real ink
        assert!(!use_fast_feedback(480 * 360, 400, false));
        assert!(!use_fast_feedback(480 * 60, PLANE_BYTES / 4, false));
    }
}
