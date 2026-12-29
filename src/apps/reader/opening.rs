use super::{DecodedImage, KernelHandle, PRECACHE_IMG_MAX, ReaderApp, State, cache, work_queue};
use crate::apps::AppContext;
use crate::apps::widgets::{touch_layout, touch_ui};
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::kernel::resource;
use crate::ui::{Alignment, Region, StackFmt};
use alloc::vec::Vec;
use core::fmt::Write;
use smol_epub::ImageFormat;

pub(super) const REGION: Region = Region::new(0, 68, 480, 700);
// Message plus bar: below the artwork, or under the title without a cover.
// Kept small so progress steps can use the panel's fast waveform.
const PROGRESS_REGION: Region = Region::new(24, 408, 432, 80);
const COVER_PROGRESS_REGION: Region = Region::new(24, 592, 432, 80);
const COVER_W: u16 = 240;
const COVER_H: u16 = 360;

pub(super) struct OpeningFeedback {
    pub active: bool,
    pub cover_hash: Option<u32>,
    pub cover_pending: bool,
    pub card_dirty: bool,
    cache_announced: bool,
    cover: Option<DecodedImage>,
    source_fingerprint: Option<u32>,
    preview_valid: bool,
    message: [u8; 32],
    message_len: u8,
    progress: u8,
    spinner: u8,
}

impl OpeningFeedback {
    pub const fn new() -> Self {
        Self {
            active: false,
            cover_hash: None,
            cover_pending: false,
            card_dirty: false,
            cache_announced: false,
            cover: None,
            source_fingerprint: None,
            preview_valid: true,
            message: [0; 32],
            message_len: 0,
            progress: 0,
            spinner: 0,
        }
    }

    pub fn start(&mut self, same_book: bool) {
        if !same_book {
            self.clear_cover();
            self.source_fingerprint = None;
        }
        self.active = true;
        self.preview_valid = true;
        self.card_dirty = true;
        self.cover_hash = None;
        self.cover_pending = false;
        self.cache_announced = false;
        self.message_len = 0;
        self.progress = 0;
        self.spinner = 0;
    }

    pub fn finish(&mut self) {
        self.active = false;
        self.card_dirty = false;
    }

    pub fn clear_cover(&mut self) {
        self.cover = None;
        self.preview_valid = false;
        self.card_dirty = true;
    }

    pub fn set_source(&mut self, fingerprint: u32) {
        if self
            .source_fingerprint
            .is_some_and(|old| old != fingerprint)
        {
            self.cover = None;
            self.card_dirty = true;
        }
        self.source_fingerprint = Some(fingerprint);
    }

    pub fn update(&mut self, message: &str, progress: u8, force: bool) -> bool {
        let n = message.len().min(self.message.len());
        let progress = progress.min(100);
        let changed = self.progress != progress
            || self.message_len as usize != n
            || self.message[..n] != message.as_bytes()[..n];
        self.message[..n].copy_from_slice(&message.as_bytes()[..n]);
        self.message_len = n as u8;
        self.progress = progress;
        if changed || force {
            self.spinner = self.spinner.wrapping_add(1);
        }
        changed || force || self.card_dirty
    }

    pub fn take_dirty_region(&mut self) -> Region {
        if core::mem::take(&mut self.card_dirty) {
            REGION
        } else if self.cover.is_some() {
            COVER_PROGRESS_REGION
        } else {
            PROGRESS_REGION
        }
    }

    pub fn draw(&self, strip: &mut StripBuffer, title: &str, author: &str, font_idx: u8) {
        touch_ui::text(
            strip,
            Region::new(8, touch_layout::HEADER_Y, 44, touch_layout::HEADER_H),
            "<",
            fonts::body_font(2),
            Alignment::Center,
        );

        let message =
            core::str::from_utf8(&self.message[..self.message_len as usize]).unwrap_or("Loading");

        if let Some(image) = &self.cover {
            touch_ui::paragraph_aligned(
                strip,
                Region::new(32, 76, 416, 80),
                title,
                fonts::heading_font(font_idx.clamp(1, 2)),
                2,
                Alignment::Center,
            );
            touch_ui::text(
                strip,
                Region::new(32, 160, 416, 24),
                author,
                fonts::chrome_font(),
                Alignment::Center,
            );
            let cx = (480 - image.width as i32) / 2;
            let cy = 200 + (COVER_H as i32 - image.height as i32) / 2;
            let inverted = strip.is_inverted();
            if image.is_2bpp {
                strip.blit_2bpp(
                    &image.data,
                    image.width as usize,
                    image.height as usize,
                    image.stride,
                    cx,
                    cy,
                    inverted,
                );
            } else {
                if inverted {
                    touch_ui::fill(
                        strip,
                        Region::new(cx as u16, cy as u16, image.width, image.height),
                    );
                }
                strip.blit_1bpp(
                    &image.data,
                    0,
                    image.width as usize,
                    image.height as usize,
                    image.stride,
                    cx,
                    cy,
                    !inverted,
                );
            }
            touch_ui::loading_box(strip, Region::new(90, 608, 300, 44), message, self.spinner);
        } else {
            touch_ui::paragraph_aligned(
                strip,
                Region::new(32, 240, 416, 88),
                title,
                fonts::heading_font(font_idx.clamp(1, 2)),
                2,
                Alignment::Center,
            );
            touch_ui::text(
                strip,
                Region::new(32, 336, 416, 24),
                author,
                fonts::chrome_font(),
                Alignment::Center,
            );
            touch_ui::loading_box(strip, Region::new(90, 424, 300, 44), message, self.spinner);
        }
    }
}

fn cover_preview(image: &DecodedImage) -> Option<DecodedImage> {
    let (w, h) = (image.width as u32, image.height as u32);
    if w == 0 || h == 0 || image.data.len() < image.stride.checked_mul(h as usize)? {
        return None;
    }
    let (width, height) = if w <= COVER_W as u32 && h <= COVER_H as u32 {
        (w, h)
    } else if w * COVER_H as u32 > h * COVER_W as u32 {
        (COVER_W as u32, (h * COVER_W as u32 / w).max(1))
    } else {
        ((w * COVER_H as u32 / h).max(1), COVER_H as u32)
    };
    let stride = if image.is_2bpp {
        (width as usize).div_ceil(4)
    } else {
        (width as usize).div_ceil(8)
    };
    let len = stride * height as usize;
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);
    if image.is_2bpp {
        for y in 0..height as usize {
            let source_y = y * h as usize / height as usize;
            let src_row = source_y * image.stride;
            let dst_row = y * stride;
            for x in 0..width as usize {
                let source_x = x * w as usize / width as usize;
                let level =
                    (image.data[src_row + (source_x >> 2)] >> (6 - ((source_x & 3) * 2))) & 3;
                data[dst_row + (x >> 2)] |= level << (6 - ((x & 3) * 2));
            }
        }
    } else {
        for y in 0..height as usize {
            let source_y = y * h as usize / height as usize;
            for x in 0..width as usize {
                let source_x = x * w as usize / width as usize;
                if image.data[source_y * image.stride + source_x / 8] & (0x80 >> (source_x % 8))
                    != 0
                {
                    data[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
    }
    Some(DecodedImage {
        width: width as u16,
        height: height as u16,
        stride,
        data,
        is_2bpp: image.is_2bpp,
    })
}

impl ReaderApp {
    pub fn opening_feedback_active(&self) -> bool {
        self.opening.active
    }

    pub fn clear_opening_cover(&mut self) {
        self.opening.clear_cover();
    }

    pub(super) fn accept_opening_cover(&mut self, path_hash: u32, image: &DecodedImage) {
        if self.opening.cover_hash == Some(path_hash) {
            self.opening.cover_pending = false;
            let preview_bytes = if image.is_2bpp {
                (COVER_W as usize).div_ceil(4) * COVER_H as usize
            } else {
                (COVER_W as usize).div_ceil(8) * COVER_H as usize
            };
            if self.opening.preview_valid
                && resource::heap_admission(preview_bytes, "opening cover")
            {
                self.opening.cover = cover_preview(image);
                self.opening.card_dirty = true;
            }
        }
    }

    pub(super) fn prepare_opening_cover(&mut self, index: Option<usize>, k: &mut KernelHandle<'_>) {
        if !self.opening.active {
            return;
        }
        let Some(index) = index else { return };
        let path = self.epub.zip.entry_name(index);
        if ImageFormat::from_path(path).is_none() {
            return;
        }
        let path_hash = cache::fnv1a(path.as_bytes());
        self.opening.cover_hash = Some(path_hash);
        if self.opening.preview_valid && self.opening.cover.is_some() {
            return;
        }
        let dir = self.epub.cache_dir_str();
        let image_name = super::images::img_cache_name(path_hash);
        let image_file = super::images::img_cache_str(&image_name);
        if let Ok(image) =
            super::images::load_cached_image(k, dir, image_file, self.epub.source_fingerprint)
        {
            self.accept_opening_cover(path_hash, &image);
            return;
        }
        let size = self.epub.zip.entry(index).uncomp_size;
        if size > PRECACHE_IMG_MAX
            || !work_queue::can_submit_for(
                size as usize,
                self.text_w as u16,
                self.text_area_h,
                work_queue::GIF_DECODE_OVERHEAD,
            )
        {
            return;
        }
        let name = self.name_copy();
        if let Ok(data) = super::extract_zip_entry(k, name.as_str(), &self.epub.zip, index) {
            // Cache the normal reader-sized image, not the smaller loading preview.
            self.opening.cover_pending = work_queue::submit(
                self.epub.work_gen,
                work_queue::WorkTask::DecodeImage {
                    path_hash,
                    data,
                    max_w: self.text_w as u16,
                    max_h: self.text_area_h,
                },
            );
        }
    }

    pub(super) fn poll_opening_cover(&mut self, k: &mut KernelHandle<'_>) {
        if !self.opening.cover_pending {
            return;
        }
        match self.epub_recv_image_result(k) {
            Ok(Some(saved)) => {
                self.opening.cover_pending = false;
                if saved && !self.opening.active {
                    self.image_refresh_pending = true;
                }
            }
            Ok(None) if work_queue::is_idle() => self.opening.cover_pending = false,
            Ok(None) => {}
            Err(error) => {
                log::warn!("opening cover: {}", error);
                self.opening.cover_pending = false;
            }
        }
    }

    pub(super) fn announce_opening_preparation(&mut self, ctx: &mut AppContext) -> bool {
        if !self.opening.active || self.opening.cache_announced {
            return false;
        }
        self.opening.cache_announced = true;
        let mut message = StackFmt::<32>::new();
        let _ = write!(message, "Preparing chapter {}", self.epub.chapter + 1);
        self.opening.update(message.as_str(), 55, true);
        let region = self.opening.take_dirty_region();
        ctx.set_loading(region, message.as_str(), 55);
        true
    }

    pub(super) fn opening_stage(&self) -> &'static str {
        match self.state {
            State::NeedToc => "Reading contents",
            State::NeedCache => "Preparing your book",
            State::NeedIndex => "Preparing page layout",
            State::NeedPage if self.restore_offset.is_some() => "Restoring your place",
            State::NeedPage => "Preparing first page",
            _ => "Reading book details",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_opening_stage_change_actively_refreshes_progress() {
        let mut feedback = OpeningFeedback::new();
        feedback.start(false);
        assert!(feedback.update("Reading book details", 0, true));
        assert_eq!(feedback.take_dirty_region(), REGION);
        assert!(feedback.update("Reading contents", 40, false));
        assert_eq!(feedback.take_dirty_region(), PROGRESS_REGION);
        assert!(feedback.update("Preparing chapter 1", 55, true));
        assert!(feedback.update("Preparing page layout", 75, false));
        assert!(feedback.update("Preparing first page", 90, false));
        assert!(!feedback.update("Preparing first page", 90, false));
        assert!(feedback.update("Restoring your place", 90, false));
    }

    #[test]
    fn warm_cover_is_retained_only_for_the_same_source_and_is_explicitly_invalidatable() {
        let image = || DecodedImage {
            width: 1,
            height: 1,
            stride: 1,
            data: Vec::from([0x80]),
            is_2bpp: false,
        };
        let mut feedback = OpeningFeedback::new();
        feedback.start(false);
        feedback.set_source(17);
        feedback.cover = Some(image());
        feedback.finish();
        feedback.start(true);
        feedback.set_source(17);
        assert!(feedback.cover.is_some());
        feedback.set_source(18);
        assert!(feedback.cover.is_none());
        feedback.cover = Some(image());
        feedback.finish();
        feedback.start(false);
        assert!(feedback.cover.is_none());
        feedback.cover = Some(image());
        feedback.clear_cover();
        feedback.start(true);
        assert!(feedback.cover.is_none());
    }

    #[test]
    fn preview_downsampling_keeps_aspect_ratio_bit_order_and_row_stride() {
        let mut data = Vec::from([0; 60 * 720]);
        data[0] = 0x80;
        data[120] = 0x08;
        data[241] = 0x80;
        data[361] = 0x02;
        let image = DecodedImage {
            width: 480,
            height: 720,
            stride: 60,
            data,
            is_2bpp: false,
        };
        let preview = cover_preview(&image).unwrap();
        assert_eq!((preview.width, preview.height), (240, 360));
        assert_eq!(
            [
                preview.data[0],
                preview.data[30],
                preview.data[60],
                preview.data[90]
            ],
            [0x80, 0x20, 0x08, 0x01]
        );
        assert_eq!(preview.data.iter().filter(|&&byte| byte != 0).count(), 4);
    }
}
