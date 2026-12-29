// strip-based rendering buffer for e-paper
// 4 KB strip instead of 48 KB framebuffer; display split into horizontal bands
// widgets draw to logical coords, clipped here

use embedded_graphics_core::{
    Pixel,
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::BinaryColor,
    primitives::Rectangle,
};

use super::ssd1677::{HEIGHT, Rotation, WIDTH};
use crate::ui::Region;

pub const STRIP_ROWS: u16 = 40;
pub const PHYS_BYTES_PER_ROW: usize = (WIDTH as usize) / 8;

pub const STRIP_BUF_SIZE: usize = PHYS_BYTES_PER_ROW * STRIP_ROWS as usize;
pub const STRIP_COUNT: u16 = HEIGHT / STRIP_ROWS;

#[cfg(feature = "picco")]
pub struct AaBlit<'a> {
    pub lo_bitmaps: &'a [u8],
    pub hi_bitmaps: &'a [u8],
    pub offset: usize,
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    pub gx: i32,
    pub gy: i32,
}

#[cfg(feature = "picco")]
struct AaColArgs<'a> {
    lo_bitmaps: &'a [u8],
    hi_bitmaps: &'a [u8],
    src_col_base: usize,
    src_bit: u8,
    stride: usize,
    y0: usize,
    y1: usize,
    y_bias: i32,
}

pub struct StripBuffer {
    buf: [u8; STRIP_BUF_SIZE],
    #[cfg(feature = "picco")]
    gray_hi: [u8; STRIP_BUF_SIZE],
    #[cfg(feature = "picco")]
    gray_lo: [u8; STRIP_BUF_SIZE],
    #[cfg(feature = "picco")]
    has_gray: bool,
    rotation: Rotation,
    win_x: u16,
    win_y: u16,
    win_w: u16,
    win_h: u16,
    row_bytes: u16,
    #[cfg(feature = "picco")]
    antialias: bool,
    inverted: bool,
}

impl StripBuffer {
    pub const fn new() -> Self {
        Self {
            buf: [0xFF; STRIP_BUF_SIZE],
            #[cfg(feature = "picco")]
            gray_hi: [0; STRIP_BUF_SIZE],
            #[cfg(feature = "picco")]
            gray_lo: [0; STRIP_BUF_SIZE],
            #[cfg(feature = "picco")]
            has_gray: false,
            rotation: Rotation::Deg270,
            win_x: 0,
            win_y: 0,
            win_w: WIDTH,
            win_h: STRIP_ROWS,
            row_bytes: (WIDTH / 8),
            #[cfg(feature = "picco")]
            antialias: false,
            inverted: false,
        }
    }

    #[cfg(feature = "picco")]
    pub fn set_antialias(&mut self, enabled: bool) {
        self.antialias = enabled;
    }

    pub fn set_inverted(&mut self, enabled: bool) {
        self.inverted = enabled;
    }

    pub fn is_inverted(&self) -> bool {
        self.inverted
    }

    pub fn invert(&mut self) {
        let total = self.row_bytes as usize * self.win_h as usize;
        for byte in &mut self.buf[..total] {
            *byte = !*byte;
        }
    }

    #[cfg(feature = "picco")]
    pub fn antialias(&self) -> bool {
        self.antialias
    }

    #[cfg(feature = "picco")]
    pub fn has_gray(&self) -> bool {
        self.has_gray
    }

    #[cfg(feature = "picco")]
    pub fn gray_hi(&self) -> &[u8] {
        let total = self.row_bytes as usize * self.win_h as usize;
        &self.gray_hi[..total]
    }

    #[cfg(feature = "picco")]
    pub fn gray_lo(&self) -> &[u8] {
        let total = self.row_bytes as usize * self.win_h as usize;
        &self.gray_lo[..total]
    }

    pub fn begin_strip(&mut self, rotation: Rotation, strip_idx: u16) {
        self.rotation = rotation;
        self.win_x = 0;
        self.win_y = strip_idx * STRIP_ROWS;
        self.win_w = WIDTH;
        self.win_h = STRIP_ROWS;
        self.row_bytes = PHYS_BYTES_PER_ROW as u16;

        self.buf[..STRIP_BUF_SIZE].fill(0xFF);
        #[cfg(feature = "picco")]
        {
            if self.has_gray {
                self.gray_hi[..STRIP_BUF_SIZE].fill(0);
                self.gray_lo[..STRIP_BUF_SIZE].fill(0);
                self.has_gray = false;
            }
        }
    }

    pub fn begin_window(&mut self, rotation: Rotation, x: u16, y: u16, w: u16, mut h: u16) {
        let rb = (w / 8) as usize;
        if rb == 0 {
            self.win_w = 0;
            self.win_h = 0;
            self.row_bytes = 0;
            return;
        }
        let max_h = (STRIP_BUF_SIZE / rb) as u16;
        if h > max_h {
            log::warn!(
                "begin_window: {}x{} exceeds strip buf, clamping h -> {}",
                w,
                h,
                max_h
            );
            h = max_h;
        }
        let total = rb * h as usize;

        self.rotation = rotation;
        self.win_x = x;
        self.win_y = y;
        self.win_w = w;
        self.win_h = h;
        self.row_bytes = rb as u16;

        self.buf[..total].fill(0xFF);
        #[cfg(feature = "picco")]
        {
            if self.has_gray {
                self.gray_hi[..total].fill(0);
                self.gray_lo[..total].fill(0);
                self.has_gray = false;
            }
        }
    }

    pub fn data(&self) -> &[u8] {
        let total = self.row_bytes as usize * self.win_h as usize;
        &self.buf[..total]
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        let total = self.row_bytes as usize * self.win_h as usize;
        &mut self.buf[..total]
    }

    pub fn window(&self) -> (u16, u16, u16, u16) {
        (self.win_x, self.win_y, self.win_w, self.win_h)
    }

    pub fn logical_window(&self) -> Region {
        match self.rotation {
            Rotation::Deg0 => Region::new(self.win_x, self.win_y, self.win_w, self.win_h),
            Rotation::Deg90 => Region::new(
                self.win_y,
                WIDTH - self.win_x - self.win_w,
                self.win_h,
                self.win_w,
            ),
            Rotation::Deg180 => Region::new(
                WIDTH - self.win_x - self.win_w,
                HEIGHT - self.win_y - self.win_h,
                self.win_w,
                self.win_h,
            ),
            Rotation::Deg270 => Region::new(
                HEIGHT - self.win_y - self.win_h,
                self.win_x,
                self.win_h,
                self.win_w,
            ),
        }
    }

    pub const fn strip_count() -> u16 {
        STRIP_COUNT
    }

    pub fn max_rows_for_width(width: u16) -> u16 {
        let rb = (width / 8) as usize;
        if rb == 0 {
            return 0;
        }
        (STRIP_BUF_SIZE / rb) as u16
    }

    fn to_physical(&self, lx: u16, ly: u16) -> (u16, u16) {
        match self.rotation {
            Rotation::Deg0 => (lx, ly),
            Rotation::Deg90 => (WIDTH - 1 - ly, lx),
            Rotation::Deg180 => (WIDTH - 1 - lx, HEIGHT - 1 - ly),
            Rotation::Deg270 => (ly, HEIGHT - 1 - lx),
        }
    }

    fn set_pixel_physical(&mut self, px: u16, py: u16, black: bool) {
        if px < self.win_x || px >= self.win_x + self.win_w {
            return;
        }
        if py < self.win_y || py >= self.win_y + self.win_h {
            return;
        }

        let local_x = (px - self.win_x) as usize;
        let local_y = (py - self.win_y) as usize;
        let idx = (local_x / 8) + (local_y * self.row_bytes as usize);
        let bit = 7 - (local_x as u16 % 8);

        if black {
            self.buf[idx] &= !(1 << bit);
        } else {
            self.buf[idx] |= 1 << bit;
        }
        #[cfg(feature = "picco")]
        if self.has_gray {
            let inv = !(1u8 << bit);
            self.gray_hi[idx] &= inv;
            self.gray_lo[idx] &= inv;
        }
    }

    #[cfg(feature = "picco")]
    fn set_gray_physical(&mut self, px: u16, py: u16, level: u8) {
        if level == 0
            || px < self.win_x
            || px >= self.win_x + self.win_w
            || py < self.win_y
            || py >= self.win_y + self.win_h
        {
            return;
        }
        let local_x = (px - self.win_x) as usize;
        let local_y = (py - self.win_y) as usize;
        let idx = (local_x / 8) + (local_y * self.row_bytes as usize);
        let mask = 1u8 << (7 - (local_x & 7));
        let inv = !mask;
        // All non-white AA levels are inked black in the base B/W pass.
        self.buf[idx] &= inv;
        match level {
            1 => {
                // Light gray -> code 10 (gray_hi=1, gray_lo=0)
                self.gray_hi[idx] |= mask;
                self.gray_lo[idx] &= inv;
                self.has_gray = true;
            }
            2 => {
                // Dark gray -> code 01 (gray_hi=0, gray_lo=1)
                self.gray_hi[idx] &= inv;
                self.gray_lo[idx] |= mask;
                self.has_gray = true;
            }
            _ => {
                // Solid black -> code 00 (no gray lightening)
                self.gray_hi[idx] &= inv;
                self.gray_lo[idx] &= inv;
            }
        }
    }

    #[cfg(feature = "picco")]
    #[inline(never)]
    pub fn blit_aa_2bpp(&mut self, args: &AaBlit<'_>) {
        if args.w == 0
            || args.h == 0
            || args.offset + args.stride * args.h > args.lo_bitmaps.len()
            || args.offset + args.stride * args.h > args.hi_bitmaps.len()
        {
            return;
        }
        match self.rotation {
            Rotation::Deg270 => self.blit_aa_2bpp_270(args),
            _ => self.blit_aa_2bpp_generic(args),
        }
    }

    #[cfg(feature = "picco")]
    #[inline(never)]
    fn blit_aa_2bpp_270(&mut self, args: &AaBlit<'_>) {
        let wx = self.win_x as i32;
        let wy = self.win_y as i32;
        let wx2 = wx + self.win_w as i32;
        let wy2 = wy + self.win_h as i32;
        let rb = self.row_bytes as usize;

        let y0 = (wx - args.gy).clamp(0, args.h as i32) as usize;
        let y1 = (wx2 - args.gy).clamp(0, args.h as i32) as usize;
        if y0 >= y1 {
            return;
        }

        let x0 = (HEIGHT as i32 - args.gx - wy2).clamp(0, args.w as i32) as usize;
        let x1 = (HEIGHT as i32 - args.gx - wy).clamp(0, args.w as i32) as usize;
        if x0 >= x1 {
            return;
        }

        let base_buf_y = (HEIGHT as i32 - 1 - args.gx - wy) as usize;
        let mut any_gray = self.has_gray;

        for x in x0..x1 {
            let dst_row = (base_buf_y - x) * rb;
            let col_args = AaColArgs {
                lo_bitmaps: args.lo_bitmaps,
                hi_bitmaps: args.hi_bitmaps,
                src_col_base: args.offset + x / 8,
                src_bit: 1u8 << (7 - (x & 7)),
                stride: args.stride,
                y0,
                y1,
                y_bias: args.gy - wx,
            };
            any_gray |= Self::blit_aa_col_270(
                &mut self.buf[dst_row..dst_row + rb],
                &mut self.gray_hi[dst_row..dst_row + rb],
                &mut self.gray_lo[dst_row..dst_row + rb],
                &col_args,
            );
        }
        self.has_gray = any_gray;
    }

    #[cfg(feature = "picco")]
    #[inline(never)]
    fn blit_aa_col_270(
        dst_buf: &mut [u8],
        dst_hi: &mut [u8],
        dst_lo: &mut [u8],
        a: &AaColArgs<'_>,
    ) -> bool {
        let mut any_gray = false;
        for y in a.y0..a.y1 {
            let src = a.src_col_base + y * a.stride;
            let lo = a.lo_bitmaps[src] & a.src_bit != 0;
            let hi = a.hi_bitmaps[src] & a.src_bit != 0;
            if !lo && !hi {
                continue;
            }
            let buf_x = (a.y_bias + y as i32) as usize;
            let col = buf_x >> 3;
            let mask = 1u8 << (7 - (buf_x & 7));
            let inv = !mask;
            dst_buf[col] &= inv;
            if hi && lo {
                dst_hi[col] &= inv;
                dst_lo[col] &= inv;
            } else if hi {
                dst_hi[col] &= inv;
                dst_lo[col] |= mask;
                any_gray = true;
            } else {
                dst_hi[col] |= mask;
                dst_lo[col] &= inv;
                any_gray = true;
            }
        }
        any_gray
    }

    #[cfg(feature = "picco")]
    fn blit_aa_2bpp_generic(&mut self, args: &AaBlit<'_>) {
        let (lw, lh) = match self.rotation {
            Rotation::Deg0 | Rotation::Deg180 => (WIDTH as i32, HEIGHT as i32),
            Rotation::Deg90 | Rotation::Deg270 => (HEIGHT as i32, WIDTH as i32),
        };
        for y in 0..args.h {
            let ly = args.gy + y as i32;
            if ly < 0 || ly >= lh {
                continue;
            }
            let row = args.offset + y * args.stride;
            for x in 0..args.w {
                let lx = args.gx + x as i32;
                if lx < 0 || lx >= lw {
                    continue;
                }
                let idx = row + x / 8;
                let bit = 1u8 << (7 - (x & 7));
                let level = (((args.hi_bitmaps[idx] & bit) != 0) as u8) << 1
                    | (((args.lo_bitmaps[idx] & bit) != 0) as u8);
                if level != 0 {
                    let (px, py) = self.to_physical(lx as u16, ly as u16);
                    self.set_gray_physical(px, py, level);
                }
            }
        }
    }

    #[cfg(feature = "picco")]
    fn set_gray_physical_inverted(&mut self, px: u16, py: u16, level: u8) {
        if px < self.win_x
            || px >= self.win_x + self.win_w
            || py < self.win_y
            || py >= self.win_y + self.win_h
        {
            return;
        }
        let local_x = (px - self.win_x) as usize;
        let local_y = (py - self.win_y) as usize;
        let idx = (local_x / 8) + (local_y * self.row_bytes as usize);
        let mask = 1u8 << (7 - (local_x & 7));
        let inv = !mask;
        // After strip.invert() flips buf, level 0 becomes white (buf=1) and
        // levels 1..=3 become inked (buf=0) with identical gray_hi/gray_lo codes.
        if level == 0 {
            self.buf[idx] &= inv;
            self.gray_hi[idx] &= inv;
            self.gray_lo[idx] &= inv;
            return;
        }
        self.buf[idx] |= mask;
        match level {
            1 => {
                self.gray_hi[idx] |= mask;
                self.gray_lo[idx] &= inv;
                self.has_gray = true;
            }
            2 => {
                self.gray_hi[idx] &= inv;
                self.gray_lo[idx] |= mask;
                self.has_gray = true;
            }
            _ => {
                self.gray_hi[idx] &= inv;
                self.gray_lo[idx] &= inv;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "picco")]
    pub fn blit_2bpp(
        &mut self,
        pixels: &[u8],
        w: usize,
        h: usize,
        stride: usize,
        gx: i32,
        gy: i32,
        pre_invert: bool,
    ) {
        if w == 0 || h == 0 || stride * h > pixels.len() {
            return;
        }
        if matches!(self.rotation, Rotation::Deg270) {
            self.blit_2bpp_270(pixels, w, h, stride, gx, gy, pre_invert);
            return;
        }
        let log = self.logical_window();
        let x0 = (log.x as i32 - gx).max(0) as usize;
        let x1 = ((log.x + log.w) as i32 - gx).min(w as i32).max(0) as usize;
        let y0 = (log.y as i32 - gy).max(0) as usize;
        let y1 = ((log.y + log.h) as i32 - gy).min(h as i32).max(0) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let row = y * stride;
            let ly = (gy + y as i32) as u16;
            for x in x0..x1 {
                let shift = 6 - ((x & 3) * 2);
                let level = (pixels[row + (x >> 2)] >> shift) & 3;
                let (px, py) = self.to_physical((gx + x as i32) as u16, ly);
                if pre_invert {
                    self.set_gray_physical_inverted(px, py, level);
                } else if level == 0 {
                    self.set_pixel_physical(px, py, false);
                } else {
                    self.set_gray_physical(px, py, level);
                }
            }
        }
    }

    #[cfg(feature = "picco")]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn blit_2bpp_270(
        &mut self,
        pixels: &[u8],
        w: usize,
        h: usize,
        stride: usize,
        gx: i32,
        gy: i32,
        pre_invert: bool,
    ) {
        let wx = self.win_x as i32;
        let wy = self.win_y as i32;
        let wx2 = wx + self.win_w as i32;
        let wy2 = wy + self.win_h as i32;
        let rb = self.row_bytes as usize;

        let y0 = (wx - gy).clamp(0, h as i32) as usize;
        let y1 = (wx2 - gy).clamp(0, h as i32) as usize;
        if y0 >= y1 {
            return;
        }
        let x0 = (HEIGHT as i32 - gx - wy2).clamp(0, w as i32) as usize;
        let x1 = (HEIGHT as i32 - gx - wy).clamp(0, w as i32) as usize;
        if x0 >= x1 {
            return;
        }

        let base_buf_y = (HEIGHT as i32 - 1 - gx - wy) as usize;
        let y_bias = gy - wx;
        let mut any_gray = self.has_gray;

        for x in x0..x1 {
            let dst_row = (base_buf_y - x) * rb;
            let dst_buf = &mut self.buf[dst_row..dst_row + rb];
            let dst_hi = &mut self.gray_hi[dst_row..dst_row + rb];
            let dst_lo = &mut self.gray_lo[dst_row..dst_row + rb];
            let src_col = x >> 2;
            let src_shift = 6 - ((x & 3) * 2);

            for y in y0..y1 {
                let level = (pixels[y * stride + src_col] >> src_shift) & 3;
                let buf_x = (y_bias + y as i32) as usize;
                let col = buf_x >> 3;
                let mask = 1u8 << (7 - (buf_x & 7));
                let inv = !mask;
                let ink_bit = (level == 0) ^ pre_invert;
                if ink_bit {
                    dst_buf[col] |= mask;
                } else {
                    dst_buf[col] &= inv;
                }
                match level {
                    1 => {
                        dst_hi[col] |= mask;
                        dst_lo[col] &= inv;
                        any_gray = true;
                    }
                    2 => {
                        dst_hi[col] &= inv;
                        dst_lo[col] |= mask;
                        any_gray = true;
                    }
                    _ => {
                        dst_hi[col] &= inv;
                        dst_lo[col] &= inv;
                    }
                }
            }
        }
        self.has_gray = any_gray;
    }

    pub fn blit_1bpp(
        &mut self,
        bitmaps: &[u8],
        offset: usize,
        w: usize,
        h: usize,
        stride: usize,
        gx: i32,
        gy: i32,
        black: bool,
    ) {
        if w == 0 || h == 0 || offset + stride * h > bitmaps.len() {
            return;
        }
        match self.rotation {
            Rotation::Deg270 => self.blit_1bpp_270(bitmaps, offset, w, h, stride, gx, gy, black),
            _ => self.blit_1bpp_generic(bitmaps, offset, w, h, stride, gx, gy, black),
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn blit_1bpp_270(
        &mut self,
        bitmaps: &[u8],
        offset: usize,
        w: usize,
        h: usize,
        stride: usize,
        gx: i32,
        gy: i32,
        black: bool,
    ) {
        // window bounds (wx, wy = origin; wx2, wy2 = extent; rb = row bytes)
        let wx = self.win_x as i32;
        let wy = self.win_y as i32;
        let wx2 = wx + self.win_w as i32;
        let wy2 = wy + self.win_h as i32;
        let rb = self.row_bytes as usize;

        // clip glyph rows (y axis) against physical-x window
        let y0 = (wx - gy).clamp(0, h as i32) as usize;
        let y1 = (wx2 - gy).clamp(0, h as i32) as usize;
        if y0 >= y1 {
            return;
        }

        // clip glyph cols (x axis) against physical-y window
        // phys_y = HEIGHT-1-gx-x, decreasing with x
        let x0 = (HEIGHT as i32 - gx - wy2).clamp(0, w as i32) as usize;
        let x1 = (HEIGHT as i32 - gx - wy).clamp(0, w as i32) as usize;
        if x0 >= x1 {
            return;
        }

        // buf_y for x=0: physical row offset into window
        let base_buf_y_i = HEIGHT as i32 - 1 - gx - wy;
        debug_assert!(base_buf_y_i >= 0, "blit_1bpp_270: base_buf_y underflow");
        debug_assert!(gy + y0 as i32 >= wx, "blit_1bpp_270: buf_x underflow");
        let base_buf_y = base_buf_y_i as usize;

        // loop order: x-outer (strip rows, sequential memory), y-inner
        // (strip columns, nearby bytes in same row). this is the opposite
        // of the source row-major order but gives much better cache locality
        // for the destination strip buffer writes.
        for x in x0..x1 {
            let src_byte_idx = x / 8;
            let src_bit = 1u8 << (7 - (x & 7));
            let dst_row_base = (base_buf_y - x) * rb;

            if black {
                for y in y0..y1 {
                    if bitmaps[offset + y * stride + src_byte_idx] & src_bit != 0 {
                        let buf_x = (gy + y as i32 - wx) as usize;
                        let byte_col = buf_x / 8;
                        let inv_mask = !(1u8 << (7 - (buf_x & 7)));
                        let dst = dst_row_base + byte_col;
                        self.buf[dst] &= inv_mask;
                        #[cfg(feature = "picco")]
                        if self.has_gray {
                            self.gray_hi[dst] &= inv_mask;
                            self.gray_lo[dst] &= inv_mask;
                        }
                    }
                }
            } else {
                for y in y0..y1 {
                    if bitmaps[offset + y * stride + src_byte_idx] & src_bit != 0 {
                        let buf_x = (gy + y as i32 - wx) as usize;
                        let byte_col = buf_x / 8;
                        let mask = 1u8 << (7 - (buf_x & 7));
                        let dst = dst_row_base + byte_col;
                        self.buf[dst] |= mask;
                        #[cfg(feature = "picco")]
                        if self.has_gray {
                            self.gray_hi[dst] &= !mask;
                            self.gray_lo[dst] &= !mask;
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_1bpp_generic(
        &mut self,
        bitmaps: &[u8],
        offset: usize,
        w: usize,
        h: usize,
        stride: usize,
        gx: i32,
        gy: i32,
        black: bool,
    ) {
        let (lw, lh) = match self.rotation {
            Rotation::Deg0 | Rotation::Deg180 => (WIDTH as i32, HEIGHT as i32),
            Rotation::Deg90 | Rotation::Deg270 => (HEIGHT as i32, WIDTH as i32),
        };

        for y in 0..h {
            let ly = gy + y as i32;
            if ly < 0 || ly >= lh {
                continue;
            }
            let row = offset + y * stride;
            for x in 0..w {
                let lx = gx + x as i32;
                if lx < 0 || lx >= lw {
                    continue;
                }
                if bitmaps[row + x / 8] & (1 << (7 - (x & 7))) != 0 {
                    let (px, py) = self.to_physical(lx as u16, ly as u16);
                    self.set_pixel_physical(px, py, black);
                }
            }
        }
    }

    fn fill_physical_rect(&mut self, px0: u16, py0: u16, px1: u16, py1: u16, black: bool) {
        let cx0 = px0.max(self.win_x);
        let cx1 = px1.min(self.win_x + self.win_w);
        let cy0 = py0.max(self.win_y);
        let cy1 = py1.min(self.win_y + self.win_h);
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }

        let lx0 = (cx0 - self.win_x) as usize;
        let lx1 = (cx1 - self.win_x) as usize;
        let ly0 = (cy0 - self.win_y) as usize;
        let ly1 = (cy1 - self.win_y) as usize;
        let rb = self.row_bytes as usize;

        let first_byte = lx0 / 8;
        let last_byte = (lx1 - 1) / 8;
        let first_mask: u8 = 0xFF >> (lx0 & 7);
        let last_mask: u8 = 0xFF << (7 - ((lx1 - 1) & 7));

        let (fill, edge_op): (u8, fn(&mut u8, u8)) = if black {
            (0x00, |b, m| *b &= !m)
        } else {
            (0xFF, |b, m| *b |= m)
        };

        for ly in ly0..ly1 {
            let row = ly * rb;
            if first_byte == last_byte {
                let m = first_mask & last_mask;
                edge_op(&mut self.buf[row + first_byte], m);
                #[cfg(feature = "picco")]
                if self.has_gray {
                    self.gray_hi[row + first_byte] &= !m;
                    self.gray_lo[row + first_byte] &= !m;
                }
            } else {
                edge_op(&mut self.buf[row + first_byte], first_mask);
                #[cfg(feature = "picco")]
                if self.has_gray {
                    self.gray_hi[row + first_byte] &= !first_mask;
                    self.gray_lo[row + first_byte] &= !first_mask;
                }
                for b in first_byte + 1..last_byte {
                    self.buf[row + b] = fill;
                    #[cfg(feature = "picco")]
                    if self.has_gray {
                        self.gray_hi[row + b] = 0;
                        self.gray_lo[row + b] = 0;
                    }
                }
                edge_op(&mut self.buf[row + last_byte], last_mask);
                #[cfg(feature = "picco")]
                if self.has_gray {
                    self.gray_hi[row + last_byte] &= !last_mask;
                    self.gray_lo[row + last_byte] &= !last_mask;
                }
            }
        }
    }
}

impl Default for StripBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for StripBuffer {
    fn size(&self) -> Size {
        match self.rotation {
            Rotation::Deg0 | Rotation::Deg180 => Size::new(WIDTH as u32, HEIGHT as u32),
            Rotation::Deg90 | Rotation::Deg270 => Size::new(HEIGHT as u32, WIDTH as u32),
        }
    }
}

impl DrawTarget for StripBuffer {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let size = self.size();
        let log_w = size.width as i32;
        let log_h = size.height as i32;

        for Pixel(coord, color) in pixels {
            if coord.x < 0 || coord.x >= log_w || coord.y < 0 || coord.y >= log_h {
                continue;
            }

            let (px, py) = self.to_physical(coord.x as u16, coord.y as u16);
            self.set_pixel_physical(px, py, color == BinaryColor::On);
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let size = self.size();
        let sw = size.width as u16;
        let sh = size.height as u16;

        let lx0 = (area.top_left.x.max(0) as u16).min(sw);
        let ly0 = (area.top_left.y.max(0) as u16).min(sh);
        let lx1 = ((area.top_left.x.saturating_add(area.size.width as i32)).max(0) as u16).min(sw);
        let ly1 = ((area.top_left.y.saturating_add(area.size.height as i32)).max(0) as u16).min(sh);
        if lx0 >= lx1 || ly0 >= ly1 {
            return Ok(());
        }

        let black = color == BinaryColor::On;

        match self.rotation {
            Rotation::Deg0 => {
                self.fill_physical_rect(lx0, ly0, lx1, ly1, black);
            }
            Rotation::Deg90 => {
                self.fill_physical_rect(WIDTH - ly1, lx0, WIDTH - ly0, lx1, black);
            }
            Rotation::Deg180 => {
                self.fill_physical_rect(
                    WIDTH - lx1,
                    HEIGHT - ly1,
                    WIDTH - lx0,
                    HEIGHT - ly0,
                    black,
                );
            }
            Rotation::Deg270 => {
                self.fill_physical_rect(ly0, HEIGHT - lx1, ly1, HEIGHT - lx0, black);
            }
        }
        Ok(())
    }

    fn fill_contiguous<I>(&mut self, area: &Rectangle, colors: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Self::Color>,
    {
        let w = area.size.width as i32;
        if w == 0 {
            return Ok(());
        }
        let mut x = area.top_left.x;
        let mut y = area.top_left.y;
        let x_end = x + w;
        let size = self.size();
        let log_w = size.width as i32;
        let log_h = size.height as i32;

        for color in colors {
            if x >= 0 && x < log_w && y >= 0 && y < log_h {
                let (px, py) = self.to_physical(x as u16, y as u16);
                self.set_pixel_physical(px, py, color == BinaryColor::On);
            }
            x += 1;
            if x >= x_end {
                x = area.top_left.x;
                y += 1;
            }
        }
        Ok(())
    }
}
