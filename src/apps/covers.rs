// Persistent book cover thumbnails for Home and Files.
// Stored as .pulp-settings/<8hex>/COVER.BIN with an 8-byte header:
//   [width_and_bpp: u16 LE (bit 15 = 2bpp), height: u16 LE, file_size: u32 LE]
// width == 0 && height == 0 records that this EPUB genuinely has no cover so we
// do not re-parse its ZIP/OPF on every screen visit. Parse/I/O/OOM errors are
// never cached as NoCover.
//
// On boards with native 4-level grayscale (Picco), covers are reconstructed via
// area-averaging and 4-level quantization into 2bpp so they use the panel's
// stock 4-gray waveform instead of coarse 1-bit halftone dithering. On 1-bit
// boards (X4), covers are area-averaged and freshly Floyd-Steinberg dithered at
// the exact target size (eliminating nearest-neighbor moire).

use alloc::vec::Vec;
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};
use smol_epub::{ImageFormat, cache, epub, zip::ZipIndex};

use crate::apps::reader::images::decode_image_streaming;
use crate::apps::widgets::touch_ui;
use crate::board::caps;
use crate::drivers::strip::StripBuffer;
use crate::kernel::KernelHandle;
use crate::kernel::resource;
use crate::kernel::work_queue::DecodedImage;
use crate::ui::Region;

pub const HOME_W: u16 = caps::HOME_COVER_W;
pub const HOME_H: u16 = caps::HOME_COVER_H;
pub const ROW_W: u16 = 44;
pub const ROW_H: u16 = 56;

const COVER_FILE: &str = "COVER.BIN";
const HEADER_SIZE: usize = 8;
const FLAG_2BPP: u16 = 0x8000;
const MAX_CD_SIZE: usize = caps::COVER_MAX_CD;
const MAX_COVER_UNCOMP: u32 = caps::COVER_MAX_UNCOMP;

#[derive(Clone)]
pub struct CoverImage {
    pub width: u16,
    pub height: u16,
    pub stride: usize,
    pub is_2bpp: bool,
    pub data: Vec<u8>,
}

impl CoverImage {
    pub fn to_cached(&self) -> crate::state::cover_cache::CachedBitmap {
        crate::state::cover_cache::CachedBitmap {
            width: self.width,
            height: self.height,
            stride: self.stride,
            is_2bpp: self.is_2bpp,
            data: self.data.clone(),
        }
    }

    pub fn from_cached(c: &crate::state::cover_cache::CachedBitmap) -> Self {
        Self {
            width: c.width,
            height: c.height,
            stride: c.stride,
            is_2bpp: c.is_2bpp,
            data: c.data.clone(),
        }
    }
}

pub enum CoverCache {
    Hit(CoverImage),
    NoCover,
    Missing,
}

pub fn is_epub(name: &str) -> bool {
    crate::state::library::is_epub_name(name.as_bytes())
}

fn fit_dimensions(w: u32, h: u32, max_w: u16, max_h: u16) -> (usize, usize) {
    let (mw, mh) = (max_w as u32, max_h as u32);
    let (width, height) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh > h * mw {
        (mw, (h * mw / w).max(1))
    } else {
        ((w * mh / h).max(1), mh)
    };
    (width as usize, height as usize)
}

// Anti-aliased tent-filtered darkness [0..=255] of the source region mapped to
// output pixel (ox, oy). Weighting closer source pixels higher preserves sharp
// cover typography while smoothly anti-aliasing diagonal edges and reconstructing
// soft luminance from the 1-bit decoded image.
fn sample_darkness_1bpp(
    src: &DecodedImage,
    ox: usize,
    oy: usize,
    out_w: usize,
    out_h: usize,
) -> i32 {
    let sw = src.width as usize;
    let sh = src.height as usize;
    // Exact center in Q4 source pixels, plus footprint half-radius (at least 1.5 px).
    let cx = ((ox * 2 + 1) * sw * 8) / out_w;
    let cy = ((oy * 2 + 1) * sh * 8) / out_h;
    let rx = ((sw * 16) / out_w).max(24);
    let ry = ((sh * 16) / out_h).max(24);

    let x0 = cx.saturating_sub(rx) >> 4;
    let x1 = ((cx + rx + 15) >> 4).min(sw);
    let y0 = cy.saturating_sub(ry) >> 4;
    let y1 = ((cy + ry + 15) >> 4).min(sh);

    let mut sum = 0u32;
    let mut wsum = 0u32;
    for sy in y0..y1 {
        let dy = ((sy << 4) + 8).abs_diff(cy);
        let wy = (ry + 16).saturating_sub(dy) as u32;
        if wy == 0 {
            continue;
        }
        let row = sy * src.stride;
        for sx in x0..x1 {
            let dx = ((sx << 4) + 8).abs_diff(cx);
            let wx = (rx + 16).saturating_sub(dx) as u32;
            if wx == 0 {
                continue;
            }
            let w = (wx * wy) >> 4;
            if src.data[row + (sx >> 3)] & (0x80 >> (sx & 7)) != 0 {
                sum += 255 * w;
            }
            wsum += w;
        }
    }
    if wsum == 0 {
        return 0;
    }
    let raw = (sum / wsum) as i32;
    // Subtle shadow-detail lift so dark covers stay clear without washing out blacks.
    (raw - ((raw * (255 - raw)) >> 10)).clamp(0, 255)
}

fn sample_darkness_cover(
    src: &CoverImage,
    ox: usize,
    oy: usize,
    out_w: usize,
    out_h: usize,
) -> i32 {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let x0 = ox * sw / out_w;
    let x1 = ((ox + 1) * sw / out_w).max(x0 + 1).min(sw);
    let y0 = oy * sh / out_h;
    let y1 = ((oy + 1) * sh / out_h).max(y0 + 1).min(sh);
    let mut sum = 0u32;
    let mut count = 0u32;
    for sy in y0..y1 {
        let row = sy * src.stride;
        for sx in x0..x1 {
            if src.is_2bpp {
                const PHYS: [u32; 4] = [0, 145, 205, 255];
                let shift = 6 - ((sx & 3) * 2);
                let lvl = ((src.data[row + (sx >> 2)] >> shift) & 3) as usize;
                sum += PHYS[lvl];
            } else if src.data[row + (sx >> 3)] & (0x80 >> (sx & 7)) != 0 {
                sum += 255;
            }
            count += 1;
        }
    }
    sum.checked_div(count).unwrap_or(0) as i32
}

// Reconstruct a crisp 4-level grayscale (2bpp) cover on Picco or clean
// area-averaged 1bpp Floyd-Steinberg cover on X4.
fn build_cover_from_sample(
    width: usize,
    height: usize,
    use_2bpp: bool,
    sample: impl Fn(usize, usize) -> i32,
) -> Option<CoverImage> {
    let stride = if use_2bpp {
        width.div_ceil(4)
    } else {
        width.div_ceil(8)
    };
    let len = stride.checked_mul(height)?;
    if !resource::heap_admission(len + width * 4, "cover quantize") {
        return None;
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);

    let mut cur_err = Vec::new();
    cur_err.try_reserve_exact(width + 2).ok()?;
    cur_err.resize(width + 2, 0i16);
    let mut next_err = Vec::new();
    next_err.try_reserve_exact(width + 2).ok()?;
    next_err.resize(width + 2, 0i16);

    for y in 0..height {
        next_err.fill(0);
        let row = y * stride;
        // Serpentine scan eliminates directional Floyd-Steinberg streaks on soft gradients.
        let rtl = (y & 1) == 1;
        for step in 0..width {
            let x = if rtl { width - 1 - step } else { step };
            let val = (sample(x, y) + cur_err[x + 1] as i32).clamp(0, 255);
            let (level, quant) = if use_2bpp {
                // Calibrated to SSD2677 GRAY_WAVEFORM physical darkness:
                // 0=white (0), 1=light gray (4 white frames, ~145),
                // 2=dark gray (3 white frames, ~205), 3=black (255).
                if val < 72 {
                    (0, 0)
                } else if val < 175 {
                    (1, 145)
                } else if val < 230 {
                    (2, 205)
                } else {
                    (3, 255)
                }
            } else if val >= 128 {
                (1, 255)
            } else {
                (0, 0)
            };
            let err = if use_2bpp {
                (val - quant) * 7 / 8
            } else {
                val - quant
            };
            if rtl {
                cur_err[x] = cur_err[x].saturating_add((err * 7 / 16) as i16);
                next_err[x + 2] = next_err[x + 2].saturating_add((err * 3 / 16) as i16);
                next_err[x + 1] = next_err[x + 1].saturating_add((err * 5 / 16) as i16);
                next_err[x] = next_err[x].saturating_add((err / 16) as i16);
            } else {
                cur_err[x + 2] = cur_err[x + 2].saturating_add((err * 7 / 16) as i16);
                next_err[x] = next_err[x].saturating_add((err * 3 / 16) as i16);
                next_err[x + 1] = next_err[x + 1].saturating_add((err * 5 / 16) as i16);
                next_err[x + 2] = next_err[x + 2].saturating_add((err / 16) as i16);
            }

            if use_2bpp {
                if level != 0 {
                    let shift = 6 - ((x & 3) * 2);
                    data[row + (x >> 2)] |= (level as u8) << shift;
                }
            } else if level != 0 {
                data[row + (x >> 3)] |= 0x80 >> (x & 7);
            }
        }
        core::mem::swap(&mut cur_err, &mut next_err);
    }

    Some(CoverImage {
        width: width as u16,
        height: height as u16,
        stride,
        is_2bpp: use_2bpp,
        data,
    })
}

pub fn scale_cover(image: &CoverImage, max_w: u16, max_h: u16) -> Option<CoverImage> {
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let (width, height) = fit_dimensions(image.width as u32, image.height as u32, max_w, max_h);
    build_cover_from_sample(width, height, caps::HAS_GRAY_AA, |x, y| {
        sample_darkness_cover(image, x, y, width, height)
    })
}

fn convert_decoded(image: DecodedImage, max_w: u16, max_h: u16) -> Option<CoverImage> {
    let (w, h) = (image.width as u32, image.height as u32);
    if w == 0 || h == 0 || image.data.len() < image.stride.checked_mul(h as usize)? {
        return None;
    }
    // When already decoded directly from 8-bit luma to 2-bpp 4-gray, avoid the
    // lossy 1-bit tent-filter round-trip: use directly if it already fits, or
    // area-average in native 4-gray space.
    if image.is_2bpp {
        let cover = CoverImage {
            width: image.width,
            height: image.height,
            stride: image.stride,
            is_2bpp: true,
            data: image.data,
        };
        if cover.width <= max_w && cover.height <= max_h {
            return Some(cover);
        }
        return scale_cover(&cover, max_w, max_h);
    }
    let (width, height) = fit_dimensions(w, h, max_w, max_h);
    build_cover_from_sample(width, height, caps::HAS_GRAY_AA, |x, y| {
        sample_darkness_1bpp(&image, x, y, width, height)
    })
}

fn cache_dir_buf(epub_name: &str) -> [u8; 8] {
    cache::dir_name_for_hash(cache::fnv1a(epub_name.as_bytes()))
}

pub fn load_cached(k: &mut KernelHandle<'_>, epub_name: &str, file_size: u32) -> CoverCache {
    if !is_epub(epub_name) || file_size == 0 {
        return CoverCache::NoCover;
    }
    let dir_buf = cache_dir_buf(epub_name);
    let dir = cache::dir_name_str(&dir_buf);
    let Ok(size) = k.file_size_app_subdir(dir, COVER_FILE) else {
        return CoverCache::Missing;
    };
    if (size as usize) < HEADER_SIZE {
        return CoverCache::Missing;
    }
    let mut hdr = [0u8; HEADER_SIZE];
    if k.read_app_subdir_chunk(dir, COVER_FILE, 0, &mut hdr).ok() != Some(HEADER_SIZE) {
        return CoverCache::Missing;
    }
    let raw_w = u16::from_le_bytes([hdr[0], hdr[1]]);
    let is_2bpp = (raw_w & FLAG_2BPP) != 0;
    let width = raw_w & !FLAG_2BPP;
    let height = u16::from_le_bytes([hdr[2], hdr[3]]);
    let saved_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if saved_size != file_size {
        return CoverCache::Missing;
    }
    if width == 0 || height == 0 {
        return CoverCache::NoCover;
    }
    if width > HOME_W || height > HOME_H || (is_2bpp && !caps::HAS_GRAY_AA) {
        return CoverCache::Missing;
    }
    let stride = if is_2bpp {
        (width as usize).div_ceil(4)
    } else {
        (width as usize).div_ceil(8)
    };
    let data_len = stride * height as usize;
    if size as usize != HEADER_SIZE + data_len {
        return CoverCache::Missing;
    }
    if !resource::heap_admission(data_len, "cover load") {
        return CoverCache::Missing;
    }
    let mut data = Vec::new();
    if data.try_reserve_exact(data_len).is_err() {
        return CoverCache::Missing;
    }
    data.resize(data_len, 0);
    let mut off = 0usize;
    while off < data_len {
        match k.read_app_subdir_chunk(
            dir,
            COVER_FILE,
            (HEADER_SIZE + off) as u32,
            &mut data[off..],
        ) {
            Ok(0) | Err(_) => return CoverCache::Missing,
            Ok(n) => off += n,
        }
    }
    CoverCache::Hit(CoverImage {
        width,
        height,
        stride,
        is_2bpp,
        data,
    })
}

pub fn save_cached(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
    image: Option<&CoverImage>,
) {
    let dir_buf = cache_dir_buf(epub_name);
    let dir = cache::dir_name_str(&dir_buf);
    let _ = k.ensure_app_subdir(dir);
    match image {
        Some(img) => {
            let mut buf = Vec::new();
            let total = HEADER_SIZE + img.data.len();
            if buf.try_reserve_exact(total).is_err() {
                return;
            }
            let raw_w = img.width | if img.is_2bpp { FLAG_2BPP } else { 0 };
            buf.extend_from_slice(&raw_w.to_le_bytes());
            buf.extend_from_slice(&img.height.to_le_bytes());
            buf.extend_from_slice(&file_size.to_le_bytes());
            buf.extend_from_slice(&img.data);
            let _ = k.write_app_subdir(dir, COVER_FILE, &buf);
        }
        None => {
            let mut hdr = [0u8; HEADER_SIZE];
            hdr[4..8].copy_from_slice(&file_size.to_le_bytes());
            let _ = k.write_app_subdir(dir, COVER_FILE, &hdr);
        }
    }
}

pub fn delete_cached(k: &mut KernelHandle<'_>, epub_name: &str) {
    let dir_buf = cache_dir_buf(epub_name);
    let dir = cache::dir_name_str(&dir_buf);
    let _ = k.delete_app_subdir(dir, COVER_FILE);
}

enum CoverExtract {
    Found(CoverImage),
    Absent,
    Failed,
}

pub fn extract_and_cache(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
) -> Option<CoverImage> {
    match load_cached(k, epub_name, file_size) {
        CoverCache::Hit(img) => return Some(img),
        CoverCache::NoCover => return None,
        CoverCache::Missing => {}
    }

    match extract_cover(k, epub_name, file_size) {
        CoverExtract::Found(img) => {
            save_cached(k, epub_name, file_size, Some(&img));
            Some(img)
        }
        CoverExtract::Absent => {
            save_cached(k, epub_name, file_size, None);
            None
        }
        CoverExtract::Failed => None,
    }
}

fn find_cover_in_zip(zip: &ZipIndex) -> Option<usize> {
    let mut best = None;
    for i in 0..zip.count() {
        let name = zip.entry_name(i);
        if ImageFormat::from_path(name).is_none() {
            continue;
        }
        let base = name.rsplit('/').next().unwrap_or(name);
        if base
            .as_bytes()
            .windows(5)
            .any(|w| w.eq_ignore_ascii_case(b"cover"))
        {
            return Some(i);
        }
        if best.is_none() {
            best = Some(i);
        }
    }
    best
}

pub(crate) struct OpenedOpf {
    pub zip: ZipIndex,
    pub opf_data: Vec<u8>,
    opf_dir_buf: [u8; epub::OPF_PATH_CAP],
    opf_dir_len: usize,
}

impl OpenedOpf {
    pub fn opf_dir(&self) -> &str {
        core::str::from_utf8(&self.opf_dir_buf[..self.opf_dir_len]).unwrap_or("")
    }
}

// Parse an EPUB's central directory and extract its OPF over a single open
// FileCursor (avoiding repeated FAT directory scans and cluster walks).
pub(crate) fn open_epub_opf(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
) -> Option<OpenedOpf> {
    if file_size < 22 {
        return None;
    }
    match k.with_file_cursor(epub_name, |cursor| {
        let tail_size = (file_size as usize).min(4096);
        let tail_offset = file_size - tail_size as u32;
        let mut tail = Vec::new();
        tail.try_reserve_exact(tail_size)
            .map_err(|_| crate::error::Error::new(crate::error::ErrorKind::OutOfMemory, "opf: tail"))?;
        tail.resize(tail_size, 0);
        let n = cursor.read_at(tail_offset, &mut tail)?;
        let (cd_offset, cd_size) = ZipIndex::parse_eocd(&tail[..n], file_size)?;
        drop(tail);

        let cd_size = cd_size as usize;
        if cd_size > MAX_CD_SIZE || !resource::heap_admission(cd_size, "epub CD") {
            return Err(crate::error::Error::new(
                crate::error::ErrorKind::OutOfMemory,
                "opf: CD too large",
            ));
        }
        let mut cd_buf = Vec::new();
        cd_buf
            .try_reserve_exact(cd_size)
            .map_err(|_| crate::error::Error::new(crate::error::ErrorKind::OutOfMemory, "opf: CD"))?;
        cd_buf.resize(cd_size, 0);
        let mut total = 0usize;
        while total < cd_size {
            let rd = cursor.read_at(cd_offset + total as u32, &mut cd_buf[total..])?;
            if rd == 0 {
                return Err(crate::error::Error::new(
                    crate::error::ErrorKind::InvalidData,
                    "opf: CD truncated",
                ));
            }
            total += rd;
        }
        let mut zip = ZipIndex::new();
        zip.parse_central_directory(&cd_buf)?;
        drop(cd_buf);

        let mut opf_path_buf = [0u8; epub::OPF_PATH_CAP];
        let opf_path_len = if let Some(ci) = zip
            .find("META-INF/container.xml")
            .or_else(|| zip.find_icase("META-INF/container.xml"))
        {
            let container = smol_epub::zip::extract_entry(
                zip.entry(ci),
                zip.entry(ci).local_offset,
                |off, b| cursor.read_at(off, b).map_err(|_| "read"),
            )?;
            match epub::parse_container(&container, &mut opf_path_buf) {
                Ok(n) => n,
                Err(_) => epub::find_opf_in_zip(&zip, &mut opf_path_buf)?,
            }
        } else {
            epub::find_opf_in_zip(&zip, &mut opf_path_buf)?
        };
        let opf_path = core::str::from_utf8(&opf_path_buf[..opf_path_len])
            .map_err(|_| crate::error::Error::new(crate::error::ErrorKind::BadEncoding, "opf: path"))?;
        let opf_idx = zip
            .find(opf_path)
            .or_else(|| zip.find_icase(opf_path))
            .ok_or(crate::error::Error::new(
                crate::error::ErrorKind::NotFound,
                "opf: missing",
            ))?;
        let opf_data = smol_epub::zip::extract_entry(
            zip.entry(opf_idx),
            zip.entry(opf_idx).local_offset,
            |off, b| cursor.read_at(off, b).map_err(|_| "read"),
        )?;
        let dir_len = opf_path.rsplit_once('/').map(|(d, _)| d.len()).unwrap_or(0);
        Ok(OpenedOpf {
            zip,
            opf_data,
            opf_dir_buf: opf_path_buf,
            opf_dir_len: dir_len,
        })
    }) {
        Ok(opened) => Some(opened),
        Err(e) => {
            log::warn!("cover: {}: open_epub_opf failed: {}", epub_name, e);
            None
        }
    }
}

fn extract_cover(k: &mut KernelHandle<'_>, epub_name: &str, file_size: u32) -> CoverExtract {
    let Some(opened) = open_epub_opf(k, epub_name, file_size) else {
        return CoverExtract::Failed;
    };
    let opf_cover = epub::find_cover_image(&opened.opf_data, opened.opf_dir(), &opened.zip)
        .filter(|&i| ImageFormat::from_path(opened.zip.entry_name(i)).is_some());
    let zip = opened.zip;
    drop(opened.opf_data);

    let Some(cover_idx) = opf_cover.or_else(|| find_cover_in_zip(&zip)) else {
        log::info!("cover: {}: no cover image found", epub_name);
        return CoverExtract::Absent;
    };

    let cover_path = zip.entry_name(cover_idx);
    let entry = *zip.entry(cover_idx);
    if entry.uncomp_size == 0 || entry.uncomp_size > MAX_COVER_UNCOMP {
        log::warn!(
            "cover: {}: {} too large ({}B)",
            epub_name,
            cover_path,
            entry.uncomp_size
        );
        return CoverExtract::Failed;
    }
    log::info!(
        "cover: {}: decoding {} ({}B)",
        epub_name,
        cover_path,
        entry.uncomp_size
    );
    drop(zip);
    let started = embassy_time::Instant::now();
    let decoded = match decode_image_streaming(
        k,
        epub_name,
        &entry,
        caps::COVER_DECODE_W,
        caps::COVER_DECODE_H,
    ) {
        Ok(img) => img,
        Err(e) => {
            log::warn!("cover: {}: decode failed: {}", epub_name, e);
            return CoverExtract::Failed;
        }
    };
    let Some(fitted) = convert_decoded(decoded, HOME_W, HOME_H) else {
        log::warn!("cover: {}: convert/scale failed", epub_name);
        return CoverExtract::Failed;
    };
    log::info!(
        "cover: {}: ready {}x{} ({}bpp) in {}ms",
        epub_name,
        fitted.width,
        fitted.height,
        if fitted.is_2bpp { 2 } else { 1 },
        embassy_time::Instant::now()
            .duration_since(started)
            .as_millis(),
    );
    CoverExtract::Found(fitted)
}

pub fn draw_thumb(strip: &mut StripBuffer, slot: Region, image: &CoverImage, pressed: bool) {
    if !slot.intersects(strip.logical_window()) || image.width == 0 || image.height == 0 {
        return;
    }
    let x = slot.x + slot.w.saturating_sub(image.width) / 2;
    let y = slot.y + slot.h.saturating_sub(image.height) / 2;
    let box_rect = Region::new(x, y, image.width, image.height);
    let inverted = strip.is_inverted();
    if !image.is_2bpp {
        if inverted {
            touch_ui::fill(strip, box_rect);
        } else if pressed {
            touch_ui::clear(strip, box_rect);
        }
    }

    #[cfg(feature = "picco")]
    if image.is_2bpp {
        strip.blit_2bpp(
            &image.data,
            image.width as usize,
            image.height as usize,
            image.stride,
            x as i32,
            y as i32,
            inverted,
        );
    } else {
        strip.blit_1bpp(
            &image.data,
            0,
            image.width as usize,
            image.height as usize,
            image.stride,
            x as i32,
            y as i32,
            !inverted,
        );
    }

    #[cfg(feature = "x4")]
    strip.blit_1bpp(
        &image.data,
        0,
        image.width as usize,
        image.height as usize,
        image.stride,
        x as i32,
        y as i32,
        !inverted,
    );

    let border = if pressed {
        BinaryColor::Off
    } else {
        BinaryColor::On
    };
    let _ = box_rect
        .to_rect()
        .into_styled(PrimitiveStyle::with_stroke(border, 1))
        .draw(strip);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_epub_accepts_fat_8_3_and_long_extensions() {
        assert!(is_epub("BLOOD~20.EPU"));
        assert!(is_epub("book.epu"));
        assert!(is_epub("COVER.EPUB"));
        assert!(!is_epub("BOOK00.TXT"));
    }

    #[test]
    fn cover_conversion_preserves_aspect_and_produces_4gray_on_picco() {
        let mut data = Vec::from([0u8; 12 * 144]);
        data[0] = 0xFF;
        data[12] = 0xFF;
        let img = DecodedImage {
            width: 96,
            height: 144,
            stride: 12,
            data,
            is_2bpp: false,
        };
        let cover = convert_decoded(img, HOME_W, HOME_H).unwrap();
        assert_eq!(cover.is_2bpp, caps::HAS_GRAY_AA);
        let small = scale_cover(&cover, ROW_W, ROW_H).unwrap();
        assert!(small.width <= ROW_W && small.height <= ROW_H);
        assert_eq!((small.width, small.height), (37, 56));
    }
}
