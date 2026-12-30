use embedded_graphics::{
    geometry::Size, pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle,
};

use super::touch_layout;
use crate::drivers::strip::StripBuffer;
use crate::fonts::{self, bitmap::BitmapFont};
use crate::ui::{Alignment, Region};

pub fn region([x, y, width, height]: [u16; 4]) -> Region {
    Region::new(x, y, width, height)
}

pub fn clear(strip: &mut StripBuffer, rect: Region) {
    if rect.intersects(strip.logical_window()) {
        let _ = rect
            .to_rect()
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
            .draw(strip);
    }
}

pub fn fill(strip: &mut StripBuffer, rect: Region) {
    if rect.intersects(strip.logical_window()) {
        let _ = rect
            .to_rect()
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(strip);
    }
}

// Invert a pressed row and return the color its content must use.
pub fn press_highlight(strip: &mut StripBuffer, rect: Region, pressed: bool) -> BinaryColor {
    if pressed {
        fill(strip, rect);
        BinaryColor::Off
    } else {
        BinaryColor::On
    }
}

// Solid right-pointing pointer (▸) in the left margin of a focused list row.
pub fn focus_marker(strip: &mut StripBuffer, rect: Region, fg: BinaryColor) {
    use embedded_graphics::primitives::Triangle;
    let cy = rect.y as i32 + (rect.h as i32) / 2;
    let bounds = Region::new(14, (cy - 7).max(0) as u16, 11, 15);
    if !bounds.intersects(strip.logical_window()) {
        return;
    }
    let _ = Triangle::new(
        Point::new(14, cy - 7),
        Point::new(14, cy + 7),
        Point::new(24, cy),
    )
    .into_styled(PrimitiveStyle::with_fill(fg))
    .draw(strip);
}

// Solid flanking pointers (▸ label ◂) outside a centered label region.
pub fn focus_flank(
    strip: &mut StripBuffer,
    text_rect: Region,
    label: &str,
    font: &BitmapFont,
    fg: BinaryColor,
) {
    use embedded_graphics::primitives::Triangle;
    let cy = text_rect.y as i32 + (text_rect.h as i32) / 2;
    let tri_w = 8i32;
    let tri_h = 6i32;
    let gap = 12i32;
    let text_w = font.measure_str(label).min(text_rect.w) as i32;
    let cx = text_rect.x as i32 + (text_rect.w as i32) / 2;
    let left_tip = (cx - text_w / 2 - gap).max(tri_w + 4);
    let right_tip = (cx + text_w / 2 + gap).min(480 - tri_w - 4);
    let bounds = Region::new(
        (left_tip - tri_w).max(0) as u16,
        (cy - tri_h).max(0) as u16,
        (right_tip + tri_w - (left_tip - tri_w) + 1).max(0) as u16,
        (tri_h * 2 + 1) as u16,
    );
    if !bounds.intersects(strip.logical_window()) {
        return;
    }
    let style = PrimitiveStyle::with_fill(fg);
    let _ = Triangle::new(
        Point::new(left_tip - tri_w, cy - tri_h),
        Point::new(left_tip - tri_w, cy + tri_h),
        Point::new(left_tip, cy),
    )
    .into_styled(style)
    .draw(strip);
    let _ = Triangle::new(
        Point::new(right_tip + tri_w, cy - tri_h),
        Point::new(right_tip + tri_w, cy + tri_h),
        Point::new(right_tip, cy),
    )
    .into_styled(style)
    .draw(strip);
}

pub fn button(
    strip: &mut StripBuffer,
    rect: Region,
    label: &str,
    font: &BitmapFont,
    pressed: bool,
) {
    let foreground = press_highlight(strip, rect, pressed);
    text_fg(strip, rect, label, font, Alignment::Center, foreground);
}

#[cfg(feature = "picco")]
pub fn home_bar(strip: &mut StripBuffer) {
    use embedded_graphics::primitives::{CornerRadii, RoundedRectangle};
    const BAR: Region = Region::new(204, 786, 72, 3);
    if !BAR.intersects(strip.logical_window()) {
        return;
    }
    let _ = RoundedRectangle::new(BAR.to_rect(), CornerRadii::new(Size::new(1, 1)))
        .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
        .draw(strip);
}

pub fn rule(strip: &mut StripBuffer, x: u16, y: u16, width: u16) {
    fill(strip, Region::new(x, y, width, 1));
}

pub fn spinner(strip: &mut StripBuffer, cx: i32, cy: i32, frame: u8) {
    const DOTS: [(i32, i32); 8] = [
        (-5, -5),
        (0, -5),
        (5, -5),
        (5, 0),
        (5, 5),
        (0, 5),
        (-5, 5),
        (-5, 0),
    ];
    let head = (frame as usize) & 7;
    for (i, &(dx, dy)) in DOTS.iter().enumerate() {
        let age = (head + 8 - i) & 7;
        if age < 3 {
            fill(
                strip,
                Region::new((cx + dx - 1) as u16, (cy + dy - 1) as u16, 3, 3),
            );
        }
    }
}

pub fn loading_box(strip: &mut StripBuffer, rect: Region, message: &str, frame: u8) {
    if !rect.intersects(strip.logical_window()) {
        return;
    }
    clear(strip, rect);
    let _ = rect
        .to_rect()
        .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
        .draw(strip);
    text(
        strip,
        Region::new(rect.x + 14, rect.y, rect.w.saturating_sub(48), rect.h),
        message,
        fonts::chrome_font(),
        Alignment::CenterLeft,
    );
    spinner(
        strip,
        (rect.x + rect.w - 24) as i32,
        (rect.y + rect.h / 2) as i32,
        frame,
    );
}

fn fitted<'a>(text: &'a str, font: &BitmapFont, width: u16) -> (&'a str, bool) {
    let mut used = 0u16;
    for (i, ch) in text.char_indices() {
        used = used.saturating_add(font.advance(ch) as u16);
        if used > width {
            let reserve = font.measure_str("..");
            let mut used = 0u16;
            let mut end = 0;
            for (position, ch) in text[..i].char_indices() {
                let advance = font.advance(ch) as u16;
                if used.saturating_add(advance).saturating_add(reserve) > width {
                    break;
                }
                used += advance;
                end = position + ch.len_utf8();
            }
            return (&text[..end], true);
        }
    }
    (text, false)
}

pub fn text(
    strip: &mut StripBuffer,
    rect: Region,
    label: &str,
    font: &BitmapFont,
    alignment: Alignment,
) {
    text_fg(strip, rect, label, font, alignment, BinaryColor::On);
}

pub fn text_fg(
    strip: &mut StripBuffer,
    rect: Region,
    label: &str,
    font: &BitmapFont,
    alignment: Alignment,
    foreground: BinaryColor,
) {
    if !rect.intersects(strip.logical_window()) || label.is_empty() {
        return;
    }
    let (label, truncated) = fitted(label, font, rect.w);
    let width = font.measure_str(label) + if truncated { font.measure_str("..") } else { 0 };
    let position = alignment.position(rect, Size::new(width as u32, font.line_height as u32));
    let x = font.draw_str_fg(
        strip,
        label,
        foreground,
        position.x,
        position.y + font.ascent as i32,
    );
    if truncated {
        font.draw_str_fg(strip, "..", foreground, x, position.y + font.ascent as i32);
    }
}

pub fn paragraph(
    strip: &mut StripBuffer,
    rect: Region,
    label: &str,
    font: &BitmapFont,
    lines: usize,
) {
    paragraph_aligned(strip, rect, label, font, lines, Alignment::CenterLeft);
}

pub fn paragraph_aligned(
    strip: &mut StripBuffer,
    rect: Region,
    mut label: &str,
    font: &BitmapFont,
    lines: usize,
    alignment: Alignment,
) {
    for i in 0..lines {
        if label.is_empty() {
            break;
        }
        let line = Region::new(
            rect.x,
            rect.y + i as u16 * font.line_height,
            rect.w,
            font.line_height,
        );
        if i + 1 == lines {
            text(strip, line, label, font, alignment);
            break;
        }
        let mut width = 0u16;
        let mut end = label.len();
        let mut space = None;
        for (position, ch) in label.char_indices() {
            if width.saturating_add(font.advance(ch) as u16) > rect.w {
                end = space.filter(|&p| p > 0).unwrap_or(position);
                break;
            }
            if ch == ' ' {
                space = Some(position);
            }
            width += font.advance(ch) as u16;
        }
        if end == 0 {
            break;
        }
        text(strip, line, label[..end].trim_end(), font, alignment);
        label = label[end..].trim_start();
    }
}

pub fn header(strip: &mut StripBuffer, title: &str, status: &str, back: bool, font_idx: u8) {
    header_with_font(
        strip,
        title,
        status,
        back,
        fonts::heading_font(font_idx.min(2)),
    );
}

pub fn header_with_font(
    strip: &mut StripBuffer,
    title: &str,
    status: &str,
    back: bool,
    font: &BitmapFont,
) {
    if back {
        text(
            strip,
            Region::new(8, touch_layout::HEADER_Y, 44, touch_layout::HEADER_H),
            "<",
            fonts::body_font(2),
            Alignment::Center,
        );
    }
    let left = if back { 56 } else { 24 };
    let status_w = if status.is_empty() { 0 } else { 128 };
    let title_w = 456u16.saturating_sub(left + status_w);
    text(
        strip,
        Region::new(
            left,
            touch_layout::HEADER_Y,
            title_w,
            touch_layout::HEADER_H,
        ),
        title,
        font,
        Alignment::CenterLeft,
    );
    if !status.is_empty() {
        text(
            strip,
            Region::new(
                456 - status_w,
                touch_layout::HEADER_Y,
                status_w,
                touch_layout::HEADER_H,
            ),
            status,
            fonts::chrome_font(),
            Alignment::CenterRight,
        );
    }
}
