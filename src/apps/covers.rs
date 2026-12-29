// Persistent 1-bit book cover thumbnails for Home ("Continue") and Files.
// Stored as .pulp/<8hex>/COVER.BIN with an 8-byte header:
//   [width: u16 LE, height: u16 LE, file_size: u32 LE]
// width == 0 && height == 0 records that this EPUB has no usable cover so we
// do not re-parse its ZIP/OPF on every screen visit.

use alloc::vec::Vec;
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};
use smol_epub::{ImageFormat, cache, epub, zip::ZipIndex};

use crate::apps::reader::images::decode_image_streaming;
use crate::apps::widgets::touch_ui;
use crate::drivers::strip::StripBuffer;
use crate::kernel::KernelHandle;
use crate::kernel::resource;
use crate::kernel::work_queue::DecodedImage;
use crate::ui::Region;

pub const HOME_W: u16 = 300;
pub const HOME_H: u16 = 420;
pub const ROW_W: u16 = 44;
pub const ROW_H: u16 = 56;

const COVER_FILE: &str = "COVER5.BIN";
const HEADER_SIZE: usize = 8;
const MAX_CD_SIZE: usize = 512 * 1024;
const MAX_COVER_UNCOMP: u32 = 4 * 1024 * 1024;

pub enum CoverCache {
    Hit(DecodedImage),
    NoCover,
    Missing,
}

pub fn is_epub(name: &str) -> bool {
    let b = name.as_bytes();
    (b.len() >= 5 && b[b.len() - 5] == b'.' && b[b.len() - 4..].eq_ignore_ascii_case(b"EPUB"))
        || (b.len() >= 4 && b[b.len() - 4] == b'.' && b[b.len() - 3..].eq_ignore_ascii_case(b"EPU"))
}

pub fn scale_1bpp(image: &DecodedImage, max_w: u16, max_h: u16) -> Option<DecodedImage> {
    let (w, h) = (image.width as u32, image.height as u32);
    if w == 0 || h == 0 || image.data.len() < image.stride.checked_mul(h as usize)? {
        return None;
    }
    let (mw, mh) = (max_w as u32, max_h as u32);
    let (width, height) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh > h * mw {
        (mw, (h * mw / w).max(1))
    } else {
        ((w * mh / h).max(1), mh)
    };
    let stride = (width as usize).div_ceil(8);
    let len = stride * height as usize;
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);
    for y in 0..height as usize {
        let src_y = y * h as usize / height as usize;
        for x in 0..width as usize {
            let src_x = x * w as usize / width as usize;
            if image.data[src_y * image.stride + src_x / 8] & (0x80 >> (src_x % 8)) != 0 {
                data[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    Some(DecodedImage {
        width: width as u16,
        height: height as u16,
        stride,
        data,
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
    let width = u16::from_le_bytes([hdr[0], hdr[1]]);
    let height = u16::from_le_bytes([hdr[2], hdr[3]]);
    let saved_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if saved_size != file_size {
        return CoverCache::Missing;
    }
    if width == 0 || height == 0 {
        return CoverCache::NoCover;
    }
    if width > HOME_W || height > HOME_H {
        return CoverCache::Missing;
    }
    let stride = (width as usize).div_ceil(8);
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
    CoverCache::Hit(DecodedImage {
        width,
        height,
        stride,
        data,
    })
}

pub fn save_cached(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
    image: Option<&DecodedImage>,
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
            buf.extend_from_slice(&img.width.to_le_bytes());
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

pub fn extract_and_cache(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
) -> Option<DecodedImage> {
    match load_cached(k, epub_name, file_size) {
        CoverCache::Hit(img) => return Some(img),
        CoverCache::NoCover => return None,
        CoverCache::Missing => {}
    }

    let decoded = extract_cover(k, epub_name, file_size);
    save_cached(k, epub_name, file_size, decoded.as_ref());
    decoded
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

fn extract_cover(
    k: &mut KernelHandle<'_>,
    epub_name: &str,
    file_size: u32,
) -> Option<DecodedImage> {
    if file_size < 22 {
        log::warn!("cover: {}: too small ({})", epub_name, file_size);
        return None;
    }
    let tail_size = (file_size as usize).min(4096);
    let tail_offset = file_size - tail_size as u32;
    let mut tail = Vec::new();
    if tail.try_reserve_exact(tail_size).is_err() {
        return None;
    }
    tail.resize(tail_size, 0);
    let n = k.read_chunk(epub_name, tail_offset, &mut tail).ok()?;
    let (cd_offset, cd_size) = match ZipIndex::parse_eocd(&tail[..n], file_size) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("cover: {}: EOCD failed: {}", epub_name, e);
            return None;
        }
    };
    drop(tail);
    let cd_size = cd_size as usize;
    if cd_size > MAX_CD_SIZE || !resource::heap_admission(cd_size, "cover CD") {
        log::warn!("cover: {}: CD too large ({})", epub_name, cd_size);
        return None;
    }
    let mut cd_buf = Vec::new();
    cd_buf.try_reserve_exact(cd_size).ok()?;
    cd_buf.resize(cd_size, 0);
    let mut total = 0usize;
    while total < cd_size {
        let rd = k
            .read_chunk(epub_name, cd_offset + total as u32, &mut cd_buf[total..])
            .ok()?;
        if rd == 0 {
            return None;
        }
        total += rd;
    }
    let mut zip = ZipIndex::new();
    if let Err(e) = zip.parse_central_directory(&cd_buf) {
        log::warn!("cover: {}: CD parse failed: {}", epub_name, e);
        return None;
    }
    drop(cd_buf);

    let mut opf_path_buf = [0u8; epub::OPF_PATH_CAP];
    let opf_path_len = if let Some(ci) = zip.find("META-INF/container.xml") {
        let container =
            smol_epub::zip::extract_entry(zip.entry(ci), zip.entry(ci).local_offset, |off, b| {
                k.read_chunk(epub_name, off, b).map_err(|_| "read")
            })
            .ok()?;
        epub::parse_container(&container, &mut opf_path_buf).ok()?
    } else {
        epub::find_opf_in_zip(&zip, &mut opf_path_buf).ok()?
    };
    let opf_path = core::str::from_utf8(&opf_path_buf[..opf_path_len]).ok()?;
    let opf_idx = zip.find(opf_path).or_else(|| zip.find_icase(opf_path))?;
    let opf_data = smol_epub::zip::extract_entry(
        zip.entry(opf_idx),
        zip.entry(opf_idx).local_offset,
        |off, b| k.read_chunk(epub_name, off, b).map_err(|_| "read"),
    )
    .ok()?;
    let opf_dir = opf_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let opf_cover = epub::find_cover_image(&opf_data, opf_dir, &zip)
        .filter(|&i| ImageFormat::from_path(zip.entry_name(i)).is_some());
    drop(opf_data);

    let Some(cover_idx) = opf_cover.or_else(|| find_cover_in_zip(&zip)) else {
        log::info!("cover: {}: no cover image found", epub_name);
        return None;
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
        return None;
    }
    log::info!(
        "cover: {}: decoding {} ({}B)",
        epub_name,
        cover_path,
        entry.uncomp_size
    );
    drop(zip);
    let decode_w = (HOME_W * 2).min(480);
    let decode_h = (HOME_H * 2).min(720);
    let decoded = match decode_image_streaming(k, epub_name, &entry, decode_w, decode_h) {
        Ok(img) => img,
        Err(e) => {
            log::warn!("cover: {}: decode failed: {}", epub_name, e);
            return None;
        }
    };
    let fitted = if decoded.width <= HOME_W && decoded.height <= HOME_H {
        decoded
    } else {
        scale_1bpp(&decoded, HOME_W, HOME_H)?
    };
    log::info!(
        "cover: {}: ready {}x{}",
        epub_name,
        fitted.width,
        fitted.height
    );
    Some(fitted)
}

pub fn draw_thumb(strip: &mut StripBuffer, slot: Region, image: &DecodedImage, pressed: bool) {
    if !slot.intersects(strip.logical_window()) || image.width == 0 || image.height == 0 {
        return;
    }
    let x = slot.x + slot.w.saturating_sub(image.width) / 2;
    let y = slot.y + slot.h.saturating_sub(image.height) / 2;
    let box_rect = Region::new(x, y, image.width, image.height);
    let inverted = strip.is_inverted();
    if inverted {
        // Pre-invert the cover so the final strip.invert() restores its true artwork.
        touch_ui::fill(strip, box_rect);
    } else if pressed {
        touch_ui::clear(strip, box_rect);
    }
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
    fn scale_1bpp_preserves_aspect_and_bits() {
        let mut data = Vec::from([0u8; 12 * 144]);
        data[0] = 0x80;
        let img = DecodedImage {
            width: 96,
            height: 144,
            stride: 12,
            data,
        };
        let small = scale_1bpp(&img, ROW_W, ROW_H).unwrap();
        assert!(small.width <= ROW_W && small.height <= ROW_H);
        assert_eq!((small.width, small.height), (37, 56));
        assert_eq!(small.data[0] & 0x80, 0x80);
    }
}
