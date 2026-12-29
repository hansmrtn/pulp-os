use embedded_graphics::{
    geometry::Size,
    mono_font::{MonoTextStyle, ascii::FONT_9X18},
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::PrimitiveStyle,
    text::Text,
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

pub fn mono_text(strip: &mut StripBuffer, rect: Region, label: &str, alignment: Alignment) {
    if !rect.intersects(strip.logical_window()) || label.is_empty() {
        return;
    }
    let max_chars = (rect.w / 9) as usize;
    let label = if label.len() > max_chars {
        &label[..max_chars]
    } else {
        label
    };
    let width = (label.len() as u32) * 9;
    let position = alignment.position(rect, Size::new(width, 18));
    let style = MonoTextStyle::new(&FONT_9X18, BinaryColor::On);
    let _ = Text::new(label, Point::new(position.x, position.y + 14), style).draw(strip);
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
    label: &str,
    font: &BitmapFont,
    lines: usize,
    alignment: Alignment,
) {
    paragraph_aligned_fg(strip, rect, label, font, lines, alignment, BinaryColor::On);
}

pub fn paragraph_aligned_fg(
    strip: &mut StripBuffer,
    rect: Region,
    mut label: &str,
    font: &BitmapFont,
    lines: usize,
    alignment: Alignment,
    foreground: BinaryColor,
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
            text_fg(strip, line, label, font, alignment, foreground);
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
        text_fg(
            strip,
            line,
            label[..end].trim_end(),
            font,
            alignment,
            foreground,
        );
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
