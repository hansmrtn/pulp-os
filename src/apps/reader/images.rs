// image decode, cache, and dispatch
//
// scan_chapter_for_image is the shared core: reads chapter data in
// bounded chunks, finds IMG_REF markers, resolves paths, checks cache,
// and either decodes inline (large images) or dispatches to the worker
// (small images). background image precache calls through it.

use alloc::vec::Vec;
use core::ops::ControlFlow;

use crate::kernel::work_queue::DecodedImage;
use embassy_time::{Duration, Instant};
use smol_epub::ImageFormat;
use smol_epub::cache;
use smol_epub::epub;
use smol_epub::html_strip::{IMG_REF, MARKER};
use smol_epub::zip::{self, ZipIndex};

use crate::error::{Error, ErrorKind};
use crate::kernel::KernelHandle;
use crate::kernel::resource;
use crate::kernel::work_queue;

use super::{
    DEFAULT_IMG_H, MAX_IMAGES_PER_PAGE, NO_PREFETCH, PAGE_BUF, PRECACHE_IMG_MAX, ReaderApp,
};

const IMAGE_CACHE_HEADER_SIZE: usize = 8;
const IMAGE_FLAG_2BPP: u16 = 0x8000;
const IMAGE_SKIP_MARKER_SIZE: usize = 8;
// Old unsupported-GIF markers must be retried with the new decoder.
const IMAGE_SKIP_MAGIC: [u8; 4] = *b"SKP2";
const IMAGE_DECODE_OVERHEAD: usize = 16 * 1024;

fn write_image_skip_marker(
    k: &mut KernelHandle<'_>,
    dir: &str,
    name: &str,
    source_fingerprint: u32,
) -> crate::error::Result<()> {
    let mut marker = [0u8; IMAGE_SKIP_MARKER_SIZE];
    marker[..IMAGE_SKIP_MAGIC.len()].copy_from_slice(&IMAGE_SKIP_MAGIC);
    marker[4..].copy_from_slice(&source_fingerprint.to_le_bytes());
    k.write_app_subdir(dir, name, &marker)
}

fn is_image_skip_marker(
    k: &mut KernelHandle<'_>,
    dir: &str,
    name: &str,
    source_fingerprint: u32,
) -> bool {
    if k.file_size_app_subdir(dir, name).ok() != Some(IMAGE_SKIP_MARKER_SIZE as u32) {
        return false;
    }

    let mut marker = [0u8; IMAGE_SKIP_MARKER_SIZE];
    if k.read_app_subdir_chunk(dir, name, 0, &mut marker).ok() != Some(IMAGE_SKIP_MARKER_SIZE) {
        return false;
    }

    marker[..IMAGE_SKIP_MAGIC.len()] == IMAGE_SKIP_MAGIC
        && u32::from_le_bytes([marker[4], marker[5], marker[6], marker[7]]) == source_fingerprint
}

fn from_smol_image(img: smol_epub::DecodedImage) -> DecodedImage {
    DecodedImage {
        width: img.width,
        height: img.height,
        data: img.data,
        stride: img.stride,
        is_2bpp: img.is_2bpp,
    }
}

// result of scanning a chapter for the next uncached image
enum ScanResult {
    // small image dispatched to background worker
    Dispatched { resume_offset: u32 },
    // scanned a bounded chunk and should continue later
    ContinueScan { resume_offset: u32 },
    // no uncached images found from the given offset
    NoneFound,
}

// decode with OOM retry: if the first attempt fails and ch_cache is non-empty,
// release it and retry once
fn decode_with_oom_retry(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    entry: &smol_epub::zip::ZipEntry,
    format: ImageFormat,
    max_w: u16,
    max_h: u16,
    ch_cache: &mut Vec<u8>,
) -> crate::error::Result<DecodedImage> {
    let scratch = if format == ImageFormat::Gif {
        work_queue::GIF_DECODE_OVERHEAD
            + if entry.method == zip::METHOD_DEFLATE {
                64 * 1024
            } else {
                0
            }
    } else {
        IMAGE_DECODE_OVERHEAD
    };
    let peak = work_queue::decoded_image_bytes(max_w, max_h).saturating_add(scratch);
    if !resource::heap_allows(peak) && !ch_cache.is_empty() {
        log::info!(
            "decode: releasing {} KB chapter cache before image admission",
            ch_cache.len() / 1024,
        );
        *ch_cache = Vec::new();
    }
    if !resource::heap_admission(peak, "image decode") {
        return Err(Error::new(
            ErrorKind::OutOfMemory,
            "decode_image: heap admission",
        ));
    }

    let result = decode_image_streaming(k, epub_name, entry, max_w, max_h);
    match result {
        Ok(img) => Ok(img),
        Err(e) if e.kind() == ErrorKind::OutOfMemory && !ch_cache.is_empty() => {
            log::info!(
                "decode: failed ({}), releasing {} KB ch_cache and retrying",
                e,
                ch_cache.len() / 1024,
            );
            *ch_cache = Vec::new();
            if !resource::heap_admission(peak, "image decode retry") {
                return Err(Error::new(
                    ErrorKind::OutOfMemory,
                    "decode_image: retry admission",
                ));
            }
            decode_image_streaming(k, epub_name, entry, max_w, max_h)
        }
        Err(e) => Err(e),
    }
}

// The scanner shares the main loop with touch input.
const SCAN_BUDGET: Duration = Duration::from_millis(20);

// Generous upper bound for one laid-out line including style markers.
const MAX_LINE_BYTES: usize = 128;

// Laid-out heights of recently seen images. Finding one on the card takes
// far longer than laying out a page.
pub(in crate::apps) struct ImageSizes {
    entries: [(u32, u16); 32],
    next: u8,
}

// Heights depend on the book and on the layout they were scaled for.
pub(super) fn image_key(path_hash: u32, book: u32, text_w: u32, text_h: u16) -> u32 {
    path_hash ^ book ^ (text_w << 16 | text_h as u32).rotate_left(5)
}

impl ImageSizes {
    pub(super) const fn new() -> Self {
        Self {
            entries: [(0, 0); 32],
            next: 0,
        }
    }

    fn get(&self, key: u32) -> Option<u16> {
        self.entries
            .iter()
            .find(|&&(k, h)| k == key && h > 0)
            .map(|&(_, h)| h)
    }

    pub(super) fn put(&mut self, key: u32, height: u16) {
        self.entries[self.next as usize] = (key, height);
        self.next = (self.next + 1) % self.entries.len() as u8;
    }

    // decoding an image can replace an estimated height with the real one
    pub(super) fn clear(&mut self) {
        *self = Self::new();
    }
}

impl ReaderApp {
    // decode the image on the current page (if any) for display
    pub(super) fn decode_page_images(&mut self, k: &mut KernelHandle<'_>) {
        self.page_images = [const { None }; MAX_IMAGES_PER_PAGE];
        self.fullscreen_img = false;

        if !self.is_epub || self.epub.spine.is_empty() {
            return;
        }

        {
            let mut image_count = 0;
            let mut has_text = false;
            for span in &self.pg.lines[..self.pg.line_count] {
                if span.is_image() {
                    if span.is_image_origin() {
                        image_count += 1;
                    }
                } else if span.len > 0 {
                    has_text = true;
                }
            }
            self.fullscreen_img = image_count == 1 && !has_text;
        }
        let mut image_index = 0;
        for line in 0..self.pg.line_count {
            if self.pg.lines[line].is_image_origin() {
                self.decode_page_image(k, line, image_index);
                image_index += 1;
                if image_index == MAX_IMAGES_PER_PAGE {
                    break;
                }
            }
        }
    }

    fn decode_page_image(&mut self, k: &mut KernelHandle<'_>, line: usize, image_index: usize) {
        // copy src path to a local buf to avoid borrowing self.buf below
        let mut src_buf = [0u8; 128];
        let mut src_len = 0usize;
        {
            let start = self.pg.lines[line].start as usize;
            let len = self.pg.lines[line].len as usize;
            if start + len <= self.pg.buf_len {
                let n = len.min(src_buf.len());
                src_buf[..n].copy_from_slice(&self.pg.buf[start..start + n]);
                src_len = n;
            }
        }

        if src_len == 0 {
            return;
        }

        let src_str = match core::str::from_utf8(&src_buf[..src_len]) {
            Ok(s) => s,
            Err(_) => return,
        };

        log::info!("reader: decoding image: {}", src_str);

        let ch_dir = self.epub.chapter_dir(self.epub.chapter as usize);

        let mut path_buf = [0u8; 512];
        let path_len = epub::resolve_path(ch_dir, src_str, &mut path_buf);
        let full_path = match core::str::from_utf8(&path_buf[..path_len]) {
            Ok(s) => s,
            Err(_) => return,
        };

        let dir_buf = self.epub.cache_dir;
        let dir = cache::dir_name_str(&dir_buf);
        let img_name = img_cache_name(cache::fnv1a(full_path.as_bytes()));
        let img_file = img_cache_str(&img_name);

        // inline images are capped to a fraction of the text area so
        // they feel proportional to surrounding text.  fullscreen
        // images (sole content on the page) get the full budget.
        let img_budget_h = if self.fullscreen_img {
            self.text_area_h
        } else {
            super::inline_img_max_h(self.text_area_h)
        };

        if let Ok(img) = load_cached_image(k, dir, img_file, self.epub.source_fingerprint) {
            // use the cache if the image already fits the budget;
            // if the cached image is too tall (precache used full
            // text_area_h) fall through to re-decode at inline budget
            if img.height <= img_budget_h {
                log::info!(
                    "reader: image cache hit {} ({}x{})",
                    img_file,
                    img.width,
                    img.height
                );
                self.page_images[image_index] = Some(img);
                return;
            }
            log::info!(
                "reader: cache {}x{} exceeds inline budget {}, re-decoding",
                img.width,
                img.height,
                img_budget_h,
            );
            // drop the oversized image before decoding a smaller one
            drop(img);
        }

        let zip_idx = match self
            .epub
            .zip
            .find(full_path)
            .or_else(|| self.epub.zip.find_icase(full_path))
        {
            Some(idx) => idx,
            None => {
                log::warn!("reader: image not in ZIP: {}", full_path);
                return;
            }
        };

        let entry = *self.epub.zip.entry(zip_idx);
        let epub_name = self.name_copy();

        let Some(format) = ImageFormat::from_path(full_path) else {
            log::warn!("reader: unsupported image format: {}", full_path);
            return;
        };

        // Small images are handled by the worker after the first page is
        // visible. Large images must be decoded here so they never remain
        // blank behind a permanent precache skip marker.
        if self.defer_image_decode {
            if entry.uncomp_size <= PRECACHE_IMG_MAX {
                log::info!(
                    "reader: deferring image decode (bg will handle {})",
                    full_path
                );
                return;
            }
            log::info!("reader: decoding deferred large image {}", full_path);
        }

        let img_max_w = self.text_w as u16;
        let result = decode_with_oom_retry(
            k,
            epub_name.as_str(),
            &entry,
            format,
            img_max_w,
            img_budget_h,
            &mut self.epub.ch_cache,
        );

        match result {
            Ok(img) => {
                log::info!(
                    "reader: decoded {}x{} image ({} bytes {}bpp)",
                    img.width,
                    img.height,
                    img.data.len(),
                    if img.is_2bpp { 2 } else { 1 },
                );
                if let Err(e) =
                    save_cached_image(k, dir, img_file, &img, self.epub.source_fingerprint)
                {
                    log::warn!("reader: image cache write failed: {}", e);
                } else {
                    log::info!("reader: cached image as {}", img_file);
                }
                self.page_images[image_index] = Some(img);
            }
            Err(e) => {
                log::warn!("reader: image decode failed: {}", e);
            }
        }
    }

    // pre-scan the page buffer for IMG_REF markers and look up each
    // image's decoded dimensions (from cache or ZIP headers).
    // populates self.img_heights so wrap_proportional can reserve
    // the exact number of lines for each image.
    //
    // Without a kernel handle (bulk indexing) only sizes seen before are used;
    // process_loaded_page corrects the index if the real ones differ.
    pub(super) fn prescan_image_heights(
        &mut self,
        mut k: Option<&mut KernelHandle<'_>>,
        buf_len: usize,
    ) {
        // the buffer holds several pages; do not touch the card for images
        // that cannot be on this one
        let page_end = self.max_lines as usize * MAX_LINE_BYTES;
        self.img_height_count = 0;

        if !self.is_epub || self.epub.spine.is_empty() {
            return;
        }

        // fast path: skip all setup and SD I/O when the page buffer
        // contains no image markers (the common case for text pages)
        if !self.pg.buf[..buf_len].contains(&MARKER) {
            return;
        }

        let ch_dir = self.epub.chapter_dir(self.epub.chapter as usize);

        let dir = self.epub.cache_dir_str();

        let epub_name = self.name_copy();

        let text_w = self.text_w;
        let text_area_h = self.text_area_h;
        let max_inline_h = super::inline_img_max_h(text_area_h);

        // scan for [MARKER, IMG_REF, len, path...] sequences
        let mut i = 0usize;
        while i + 2 < buf_len && (self.img_height_count as usize) < MAX_IMAGES_PER_PAGE {
            if self.pg.buf[i] != MARKER || self.pg.buf[i + 1] != IMG_REF {
                i += 1;
                continue;
            }
            let path_len = self.pg.buf[i + 2] as usize;
            let path_start = i + 3;
            if path_len == 0 || path_start + path_len > buf_len {
                i += 1;
                continue;
            }

            // resolve image path
            let mut src_buf = [0u8; 128];
            let src_n = path_len.min(src_buf.len());
            src_buf[..src_n].copy_from_slice(&self.pg.buf[path_start..path_start + src_n]);
            let src_str = match core::str::from_utf8(&src_buf[..src_n]) {
                Ok(s) if !s.is_empty() => s,
                _ => {
                    self.img_heights[self.img_height_count as usize] = DEFAULT_IMG_H;
                    self.img_height_count += 1;
                    i = path_start + path_len;
                    continue;
                }
            };

            let mut path_buf = [0u8; 512];
            let plen = epub::resolve_path(ch_dir, src_str, &mut path_buf);
            let full_path = match core::str::from_utf8(&path_buf[..plen]) {
                Ok(s) => s,
                Err(_) => {
                    self.img_heights[self.img_height_count as usize] = DEFAULT_IMG_H;
                    self.img_height_count += 1;
                    i = path_start + path_len;
                    continue;
                }
            };

            let path_hash = cache::fnv1a(full_path.as_bytes());
            let img_name = img_cache_name(path_hash);
            let img_file = img_cache_str(&img_name);

            let key = image_key(path_hash, self.epub.source_fingerprint, text_w, text_area_h);
            let known = self.image_sizes.get(key);
            let out_h = match (known, k.as_deref_mut()) {
                (Some(h), _) => h,
                (None, Some(k)) if i < page_end => {
                    // a cached image is already at its final decoded size
                    let h = peek_cached_image_size(k, dir, img_file, self.epub.source_fingerprint)
                        .map(|(_, h)| h)
                        .unwrap_or_else(|| {
                            peek_source_dimensions(
                                k,
                                epub_name.as_str(),
                                &self.epub.zip,
                                full_path,
                                text_w,
                                text_area_h,
                            )
                        });
                    self.image_sizes.put(key, h);
                    h
                }
                _ => DEFAULT_IMG_H,
            };

            // cap to the inline budget; fullscreen images bypass line
            // reservation entirely and use the full text_area_h
            self.img_heights[self.img_height_count as usize] = out_h.min(max_inline_h);
            self.img_height_count += 1;
            i = path_start + path_len;
        }
    }

    // process one IMG_REF marker found during scan_chapter_for_image.
    // resolves the image path, checks cache, and either skips, decodes
    // inline, or dispatches to the background worker.
    //
    // returns Continue(()) to keep scanning, or Break(ScanResult) to
    // return from the outer scan immediately.
    #[allow(clippy::too_many_arguments)]
    fn process_image_marker(
        &mut self,
        k: &mut KernelHandle<'_>,
        ch: usize,
        dir: &str,
        epub_name: &str,
        src_bytes: &[u8],
        chunk_offset: usize,
        marker_pos: usize,
        marker_end: usize,
    ) -> ControlFlow<ScanResult> {
        let src_str = match core::str::from_utf8(src_bytes) {
            Ok(s) if !s.is_empty() => s,
            _ => return ControlFlow::Continue(()),
        };

        let mut path_buf = [0u8; 512];
        let plen = epub::resolve_path(self.epub.chapter_dir(ch), src_str, &mut path_buf);
        let full_path = match core::str::from_utf8(&path_buf[..plen]) {
            Ok(s) => s,
            Err(_) => return ControlFlow::Continue(()),
        };

        let path_hash = cache::fnv1a(full_path.as_bytes());
        let img_name = img_cache_name(path_hash);
        let img_file = img_cache_str(&img_name);
        let resume = (chunk_offset + marker_end) as u32;

        // Dividers and ornaments repeat throughout a book; check each once.
        if self.epub.checked_images.contains(&path_hash) {
            return ControlFlow::Continue(());
        }

        // already cached or skip-marked
        match k.file_size_app_subdir(dir, img_file) {
            Ok(_) if is_image_skip_marker(k, dir, img_file, self.epub.source_fingerprint) => {
                self.epub.mark_img_checked(path_hash);
                return ControlFlow::Continue(());
            }
            Ok(_)
                if peek_cached_image_size(k, dir, img_file, self.epub.source_fingerprint)
                    .is_some() =>
            {
                self.epub.mark_img_checked(path_hash);
                return ControlFlow::Continue(());
            }
            Ok(_) => {
                let _ = k.delete_app_subdir(dir, img_file);
            }
            Err(_) => {}
        }

        let Some(format) = ImageFormat::from_path(full_path) else {
            log::info!("precache: skip unsupported: {}", full_path);
            let _ = write_image_skip_marker(k, dir, img_file, self.epub.source_fingerprint);
            self.epub.mark_img_checked(path_hash);
            return ControlFlow::Continue(());
        };

        let zip_idx = match self
            .epub
            .zip
            .find(full_path)
            .or_else(|| self.epub.zip.find_icase(full_path))
        {
            Some(idx) => idx,
            None => {
                log::warn!("precache: {} not in ZIP", full_path);
                self.epub.mark_img_checked(path_hash);
                return ControlFlow::Continue(());
            }
        };

        let entry = *self.epub.zip.entry(zip_idx);

        // large images are left for on-demand page decode. background
        // precache should not do long synchronous decodes on the main
        // loop because that makes the device feel hung.
        if entry.uncomp_size > PRECACHE_IMG_MAX {
            log::info!(
                "precache: skip large {} ({} bytes)",
                full_path,
                entry.uncomp_size,
            );
            let _ = write_image_skip_marker(k, dir, img_file, self.epub.source_fingerprint);
            self.epub.mark_img_checked(path_hash);
            return ControlFlow::Continue(());
        }

        // wait for worker to have capacity before the
        // expensive extraction (deflate + alloc)
        if !work_queue::is_idle()
            || !work_queue::can_submit_for(
                entry.uncomp_size as usize,
                self.text_w as u16,
                self.text_area_h,
                if format == ImageFormat::Gif {
                    work_queue::GIF_DECODE_OVERHEAD
                } else {
                    0
                },
            )
        {
            // The current chapter cache is an optional acceleration.  Give
            // the worker priority over it so a deferred image cannot remain
            // permanently blocked by a retained 96 KB chapter.
            self.epub.ch_cache = Vec::new();
            return ControlFlow::Break(ScanResult::Dispatched {
                resume_offset: (chunk_offset + marker_pos) as u32,
            });
        }

        // small images: extract to memory for worker dispatch
        let data = match super::extract_zip_entry(k, epub_name, &self.epub.zip, zip_idx) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("precache: extract failed: {}", e);
                let _ = write_image_skip_marker(k, dir, img_file, self.epub.source_fingerprint);
                self.epub.mark_img_checked(path_hash);
                return ControlFlow::Continue(());
            }
        };

        log::info!("precache: dispatch {} ({} bytes)", full_path, data.len());

        let task = work_queue::WorkTask::DecodeImage {
            path_hash,
            data,
            max_w: self.text_w as u16,
            max_h: self.text_area_h,
        };
        if work_queue::submit(self.epub.work_gen, task) {
            return ControlFlow::Break(ScanResult::Dispatched {
                resume_offset: resume,
            });
        }
        // rare race: channel filled between can_submit() and submit()
        log::info!("precache: queue race, will retry {}", full_path);
        ControlFlow::Break(ScanResult::Dispatched {
            resume_offset: (chunk_offset + marker_pos) as u32,
        })
    }

    // scan one bounded chunk of a chapter from start_offset for the
    // first uncached image. limiting work per call keeps background
    // caching interruptible and avoids long synchronous stalls.
    fn scan_chapter_for_image(
        &mut self,
        k: &mut KernelHandle<'_>,
        ch: usize,
        start_offset: usize,
    ) -> crate::error::Result<ScanResult> {
        if ch >= self.epub.spine.len()
            || ch >= cache::MAX_CACHE_CHAPTERS
            || !self.epub.ch_cached[ch]
        {
            return Ok(ScanResult::NoneFound);
        }
        let ch_size = self.epub.chapter_size(ch) as usize;
        if ch_size == 0 {
            return Ok(ScanResult::NoneFound);
        }

        self.pg.prefetch_page = NO_PREFETCH;
        if self.pg.prefetch.len() < PAGE_BUF {
            if self
                .pg
                .prefetch
                .try_reserve_exact(PAGE_BUF - self.pg.prefetch.len())
                .is_err()
            {
                return Ok(ScanResult::NoneFound);
            }
            self.pg.prefetch.resize(PAGE_BUF, 0);
        }

        let dir_buf = self.epub.cache_dir;
        let dir = cache::dir_name_str(&dir_buf);
        let epub_name = self.name_copy();

        let cf = self.epub.cache_file;
        let cf_str = cache::cache_filename_str(&cf);
        let ch_base = self.epub.chapter_table[ch].0;

        let offset = start_offset.min(ch_size);
        let read_len = PAGE_BUF.min(ch_size - offset);
        let in_ram = ch == self.epub.chapter as usize && self.epub.ch_cache.len() == ch_size;
        let n = if in_ram {
            self.pg.prefetch[..read_len]
                .copy_from_slice(&self.epub.ch_cache[offset..offset + read_len]);
            read_len
        } else {
            k.read_cache_chunk(
                cf_str,
                ch_base + offset as u32,
                &mut self.pg.prefetch[..read_len],
            )?
        };
        if n == 0 {
            return Ok(ScanResult::NoneFound);
        }

        let deadline = Instant::now() + SCAN_BUDGET;
        let mut i = 0;
        while i + 2 < n {
            // each new image costs several directory lookups on the card
            if i > 0 && Instant::now() >= deadline {
                return Ok(ScanResult::ContinueScan {
                    resume_offset: (offset + i) as u32,
                });
            }
            if self.pg.prefetch[i] != MARKER || self.pg.prefetch[i + 1] != IMG_REF {
                i += 1;
                continue;
            }

            let path_len = self.pg.prefetch[i + 2] as usize;
            let path_start = i + 3;
            if path_len == 0 || path_start + path_len > n {
                i += 1;
                continue;
            }

            let mut src_buf = [0u8; 128];
            let src_n = path_len.min(src_buf.len());
            src_buf[..src_n].copy_from_slice(&self.pg.prefetch[path_start..path_start + src_n]);

            match self.process_image_marker(
                k,
                ch,
                dir,
                epub_name.as_str(),
                &src_buf[..src_n],
                offset,
                i,
                path_start + path_len,
            ) {
                ControlFlow::Break(result) => return Ok(result),
                ControlFlow::Continue(()) => {
                    i = path_start + path_len;
                    continue;
                }
            }
        }

        if offset + n >= ch_size {
            return Ok(ScanResult::NoneFound);
        }

        Ok(ScanResult::ContinueScan {
            resume_offset: (offset + n.saturating_sub(128).max(1)) as u32,
        })
    }

    // background image scanner: advances at most one chunk/chapter per
    // call so the UI stays responsive while images cache in the background.
    pub(super) fn epub_find_and_dispatch_image(
        &mut self,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<bool> {
        let spine_len = self.epub.spine.len();

        if (self.epub.img_cache_ch as usize) >= spine_len {
            if !self.epub.img_scan_wrapped && self.epub.chapter > 0 {
                log::info!(
                    "precache: wrapping image scan to ch0 (started at ch{})",
                    self.epub.chapter,
                );
                self.epub.img_cache_ch = 0;
                self.epub.img_cache_offset = 0;
                self.epub.img_scan_wrapped = true;
                return Ok(true);
            }

            log::info!("precache: all images scanned");
            return Ok(false);
        }

        if self.epub.img_scan_wrapped && self.epub.img_cache_ch >= self.epub.chapter {
            log::info!("precache: all images scanned");
            return Ok(false);
        }

        let ch = self.epub.img_cache_ch as usize;
        let start = self.epub.img_cache_offset as usize;

        match self.scan_chapter_for_image(k, ch, start)? {
            ScanResult::Dispatched { resume_offset }
            | ScanResult::ContinueScan { resume_offset } => {
                self.epub.img_cache_offset = resume_offset;
                Ok(true)
            }
            ScanResult::NoneFound => {
                self.epub.img_cache_ch += 1;
                self.epub.img_cache_offset = 0;
                Ok(true)
            }
        }
    }

    // poll worker for a completed image-decode result
    pub(super) fn epub_recv_image_result(
        &mut self,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<Option<bool>> {
        let result = match work_queue::try_recv() {
            Some(r) if r.is_current() => r,
            Some(_) => return Ok(None), // stale generation; discard
            None => return Ok(None),
        };

        match result.outcome {
            work_queue::WorkOutcome::ImageReady { path_hash, image } => {
                #[cfg(feature = "picco")]
                self.accept_opening_cover(path_hash, &image);
                let dir = self.epub.cache_dir_str();
                let img_name = img_cache_name(path_hash);
                let img_file = img_cache_str(&img_name);

                log::info!(
                    "precache: decoded {}x{} ({}B {}bpp)",
                    image.width,
                    image.height,
                    image.data.len(),
                    if image.is_2bpp { 2 } else { 1 },
                );

                self.image_sizes.clear();
                if let Err(e) =
                    save_cached_image(k, dir, img_file, &image, self.epub.source_fingerprint)
                {
                    log::warn!("precache: save failed: {}", e);
                    Ok(Some(false))
                } else {
                    Ok(Some(true))
                }
            }
            work_queue::WorkOutcome::ImageFailed { path_hash, error } => {
                #[cfg(feature = "picco")]
                if self.opening.cover_hash == Some(path_hash) {
                    self.opening.cover_pending = false;
                }
                log::warn!("precache: image {:#010X} failed: {}", path_hash, error);
                let dir = self.epub.cache_dir_str();
                let img_name = img_cache_name(path_hash);
                let img_file = img_cache_str(&img_name);
                let _ = write_image_skip_marker(k, dir, img_file, self.epub.source_fingerprint);
                Ok(Some(false))
            }
        }
    }
}

pub(super) fn img_cache_name(hash: u32) -> [u8; 12] {
    let mut n = *b"00000000.BIN";
    for (i, byte) in n.iter_mut().enumerate().take(8) {
        let nibble = ((hash >> (28 - i * 4)) & 0xF) as u8;
        *byte = if nibble < 10 {
            b'0' + nibble
        } else {
            b'A' + nibble - 10
        };
    }
    n
}

#[inline]
pub(super) fn img_cache_str(buf: &[u8; 12]) -> &str {
    core::str::from_utf8(buf).unwrap_or("00000000.BIN")
}

// decode image directly from EPUB ZIP via streaming 4 KB SD reads over a
// single open FileCursor (avoiding repeated FAT directory/chain walks).
pub fn decode_image_streaming(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    entry: &smol_epub::zip::ZipEntry,
    max_w: u16,
    max_h: u16,
) -> crate::error::Result<DecodedImage> {
    k.with_file_cursor(epub_name, |cursor| {
        let mut hdr = [0u8; 30];
        cursor.read_at(entry.local_offset, &mut hdr)?;
        let skip = ZipIndex::local_header_data_skip(&hdr)
            .map_err(|_| Error::new(ErrorKind::ParseFailed, "decode_image: local header"))?;
        let data_offset = entry.local_offset + skip;

        let read_err = |_: Error| -> &'static str { "read failed" };
        let format = smol_epub::detect_image_format_sd(
            |off, buf| cursor.read_at(off, buf).map_err(read_err),
            data_offset,
            entry.comp_size,
            entry.method == zip::METHOD_DEFLATE,
        )
        .map_err(|msg| Error::from(msg).with_source("image signature"))?;

        let use_2bpp = crate::board::caps::HAS_GRAY_AA;
        let result = match (format, entry.method == zip::METHOD_STORED, use_2bpp) {
            (ImageFormat::Gif, true, true) => smol_epub::gif::decode_gif_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Gif, true, false) => smol_epub::gif::decode_gif_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Gif, false, true) => smol_epub::gif::decode_gif_deflate_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Gif, false, false) => smol_epub::gif::decode_gif_deflate_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Jpeg, true, true) => smol_epub::jpeg::decode_jpeg_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Jpeg, true, false) => smol_epub::jpeg::decode_jpeg_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Jpeg, false, true) => smol_epub::jpeg::decode_jpeg_deflate_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Jpeg, false, false) => smol_epub::jpeg::decode_jpeg_deflate_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Png, true, true) => smol_epub::png::decode_png_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Png, true, false) => smol_epub::png::decode_png_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.uncomp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Png, false, true) => smol_epub::png::decode_png_deflate_sd_2bpp(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                max_w,
                max_h,
            ),
            (ImageFormat::Png, false, false) => smol_epub::png::decode_png_deflate_sd(
                |off, buf| cursor.read_at(off, buf).map_err(read_err),
                data_offset,
                entry.comp_size,
                max_w,
                max_h,
            ),
        };
        result
            .map(from_smol_image)
            .map_err(|msg| Error::from(msg).with_source("decode_image_streaming"))
    })
}

pub(super) fn load_cached_image(
    k: &mut KernelHandle<'_>,
    dir: &str,
    name: &str,
    source_fingerprint: u32,
) -> crate::error::Result<DecodedImage> {
    let size = k.file_size_app_subdir(dir, name)?;
    if size < (IMAGE_CACHE_HEADER_SIZE + 1) as u32 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "load_cached_image: too small",
        ));
    }
    let mut header = [0u8; IMAGE_CACHE_HEADER_SIZE];
    k.read_app_subdir_chunk(dir, name, 0, &mut header)?;
    let raw_w = u16::from_le_bytes([header[0], header[1]]);
    let is_2bpp = (raw_w & IMAGE_FLAG_2BPP) != 0;
    let width = raw_w & !IMAGE_FLAG_2BPP;
    let height = u16::from_le_bytes([header[2], header[3]]);
    let fingerprint = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if fingerprint != source_fingerprint || is_2bpp != crate::board::caps::HAS_GRAY_AA {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "load_cached_image: source or format changed",
        ));
    }
    if width == 0 || height == 0 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "load_cached_image: zero dimensions",
        ));
    }
    let stride = if is_2bpp {
        (width as usize).div_ceil(4)
    } else {
        (width as usize).div_ceil(8)
    };
    let data_len = stride * height as usize;
    if size as usize != IMAGE_CACHE_HEADER_SIZE + data_len {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "load_cached_image: size mismatch",
        ));
    }
    let mut data = Vec::new();
    if !resource::heap_admission(data_len, "cached image") {
        return Err(Error::new(
            ErrorKind::OutOfMemory,
            "load_cached_image: heap admission",
        ));
    }
    data.try_reserve_exact(data_len)
        .map_err(|_| Error::new(ErrorKind::OutOfMemory, "load_cached_image"))?;
    data.resize(data_len, 0);
    k.read_app_subdir_chunk(dir, name, IMAGE_CACHE_HEADER_SIZE as u32, &mut data)?;
    Ok(DecodedImage {
        width,
        height,
        data,
        stride,
        is_2bpp,
    })
}

fn peek_cached_image_size(
    k: &mut KernelHandle<'_>,
    dir: &str,
    name: &str,
    source_fingerprint: u32,
) -> Option<(u16, u16)> {
    let size = k.file_size_app_subdir(dir, name).ok()?;
    if size < (IMAGE_CACHE_HEADER_SIZE + 1) as u32 {
        return None;
    }
    let mut hdr = [0u8; IMAGE_CACHE_HEADER_SIZE];
    k.read_app_subdir_chunk(dir, name, 0, &mut hdr).ok()?;
    let raw_w = u16::from_le_bytes([hdr[0], hdr[1]]);
    let is_2bpp = (raw_w & IMAGE_FLAG_2BPP) != 0;
    let w = raw_w & !IMAGE_FLAG_2BPP;
    let h = u16::from_le_bytes([hdr[2], hdr[3]]);
    let fingerprint = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if w == 0
        || h == 0
        || fingerprint != source_fingerprint
        || is_2bpp != crate::board::caps::HAS_GRAY_AA
    {
        return None;
    }
    Some((w, h))
}

// resolve a ZIP image entry's source dimensions and compute the
// scaled output height that the decoder would produce.
//
// for stored (uncompressed) entries, peeks the source dimensions
// directly from the ZIP stream (29 bytes for PNG, up to 32 KB for
// JPEG).  for deflate-compressed entries, we can't cheaply read the
// raw pixels, so we return DEFAULT_IMG_H as a reasonable fallback
// (the actual decode will happen later and may produce a different
// height, but it's close enough for line reservation).
fn peek_source_dimensions(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    zip: &ZipIndex,
    full_path: &str,
    text_w: u32,
    text_area_h: u16,
) -> u16 {
    let zip_idx = match zip.find(full_path).or_else(|| zip.find_icase(full_path)) {
        Some(idx) => idx,
        None => return DEFAULT_IMG_H,
    };
    let entry = *zip.entry(zip_idx);

    // deflate-compressed images: can't peek dimensions cheaply
    if entry.method != zip::METHOD_STORED {
        return DEFAULT_IMG_H;
    }

    let read_err = |_: crate::error::Error| -> &'static str { "read failed" };
    let dims = k
        .with_file_cursor(epub_name, |cursor| {
            let mut hdr = [0u8; 30];
            cursor.read_at(entry.local_offset, &mut hdr)?;
            let skip = ZipIndex::local_header_data_skip(&hdr)
                .map_err(|_| Error::new(ErrorKind::ParseFailed, "peek: local header"))?;
            let data_offset = entry.local_offset + skip;

            let mut magic = [0u8; 10];
            let n = cursor.read_at(data_offset, &mut magic)?;
            let format = ImageFormat::from_signature(&magic[..n])
                .or_else(|| ImageFormat::from_path(full_path));

            let res = match format {
                Some(ImageFormat::Gif) => smol_epub::gif::peek_gif_dimensions(&magic[..n]),
                Some(ImageFormat::Png) => smol_epub::png::peek_png_dimensions_streaming(
                    |off, buf| cursor.read_at(off, buf).map_err(read_err),
                    data_offset,
                    entry.uncomp_size,
                )
                .map(|(w, h)| (w as u16, h as u16)),
                Some(ImageFormat::Jpeg) => smol_epub::jpeg::peek_jpeg_dimensions_streaming(
                    |off, buf| cursor.read_at(off, buf).map_err(read_err),
                    data_offset,
                    entry.uncomp_size,
                ),
                None => Err("unsupported"),
            };
            res.map_err(Error::from)
        })
        .ok();

    match dims {
        Some((src_w, src_h)) if src_w > 0 && src_h > 0 => {
            // replicate the decoder's integer downscale logic:
            // scale = max(ceil(src_w/max_w), ceil(src_h/max_h), 1)
            let max_w = text_w as u16;
            let max_h = text_area_h;
            let sw = src_w.div_ceil(max_w);
            let sh = src_h.div_ceil(max_h);
            let scale = sw.max(sh).max(1);
            src_h / scale
        }
        _ => DEFAULT_IMG_H,
    }
}

pub(super) fn save_cached_image(
    k: &mut KernelHandle<'_>,
    dir: &str,
    name: &str,
    img: &DecodedImage,
    source_fingerprint: u32,
) -> crate::error::Result<()> {
    let mut header = [0u8; IMAGE_CACHE_HEADER_SIZE];
    let raw_w = img.width | if img.is_2bpp { IMAGE_FLAG_2BPP } else { 0 };
    header[0..2].copy_from_slice(&raw_w.to_le_bytes());
    header[2..4].copy_from_slice(&img.height.to_le_bytes());
    header[4..8].copy_from_slice(&source_fingerprint.to_le_bytes());
    // Keep the fingerprint invalid until all pixels have been written.  A
    // reset can leave a partial file, but it cannot leave a valid header
    // pointing at partial pixels.
    let invalid_header = [0u8; IMAGE_CACHE_HEADER_SIZE];
    k.write_app_subdir(dir, name, &invalid_header)?;
    k.append_app_subdir(dir, name, &img.data)?;
    k.write_app_subdir_at(dir, name, 0, &header)?;
    Ok(())
}
