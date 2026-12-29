// Pure proportional line-wrapping and full-justification layout engine.

use smol_epub::html_strip::{
    BOLD_OFF, BOLD_ON, HEADING_OFF, HEADING_ON, IMG_REF, ITALIC_OFF, ITALIC_ON, MARKER, QUOTE_OFF,
    QUOTE_ON,
};

use crate::fonts;
use crate::fonts::bitmap::FIRST_CHAR;
use crate::util::decode_utf8_char;

pub(super) const INDENT_PX: u32 = 24;
pub(super) const DEFAULT_IMG_H: u16 = 350;

#[derive(Clone, Copy)]
pub(super) struct LineSpan {
    pub(super) start: u16,
    pub(super) len: u16,
    pub(super) flags: u8,
    pub(super) indent: u8,
}

impl LineSpan {
    pub(super) const EMPTY: Self = Self {
        start: 0,
        len: 0,
        flags: 0,
        indent: 0,
    };

    pub(super) const FLAG_BOLD: u8 = 1 << 0;
    pub(super) const FLAG_ITALIC: u8 = 1 << 1;
    pub(super) const FLAG_HEADING: u8 = 1 << 2;
    pub(super) const FLAG_IMAGE: u8 = 1 << 3;
    pub(super) const FLAG_JUSTIFY: u8 = 1 << 4;

    #[inline]
    pub(super) fn is_image(&self) -> bool {
        self.flags & Self::FLAG_IMAGE != 0
    }

    #[inline]
    pub(super) fn is_justified(&self) -> bool {
        self.flags & Self::FLAG_JUSTIFY != 0
    }

    #[inline]
    pub(super) fn is_image_origin(&self) -> bool {
        self.is_image() && self.len > 0
    }

    pub(super) fn style_from_flags(flags: u8) -> fonts::Style {
        if flags & Self::FLAG_HEADING != 0 {
            fonts::Style::Heading
        } else if flags & Self::FLAG_BOLD != 0 {
            fonts::Style::Bold
        } else if flags & Self::FLAG_ITALIC != 0 {
            fonts::Style::Italic
        } else {
            fonts::Style::Regular
        }
    }

    pub(super) fn pack_flags(bold: bool, italic: bool, heading: bool) -> u8 {
        (bold as u8) | ((italic as u8) << 1) | ((heading as u8) << 2)
    }
}

pub(super) fn trim_trailing_cr(buf: &[u8], start: usize, end: usize) -> usize {
    if end > start && buf[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

// true if ch is a word-separator for line-wrapping (space, NBSP, etc)
#[inline]
pub(super) fn is_wrap_space(ch: char) -> bool {
    matches!(ch, ' ' | '\u{00A0}')
}

pub(super) fn wrap_proportional(
    buf: &[u8],
    n: usize,
    fonts: &fonts::FontSet,
    lines: &mut [LineSpan],
    max_lines: usize,
    max_width_px: u32,
    img_heights: &[u16],
) -> (usize, usize) {
    let max_l = max_lines.min(lines.len());
    let base_max_w = max_width_px;
    let mut line_count: usize = 0;
    let mut line_start: usize = 0;
    let mut cursor_x: u32 = 0;
    let mut last_space: usize = 0;
    let mut cursor_at_space: u32 = 0;

    let mut bold = false;
    let mut italic = false;
    let mut heading = false;
    // Active style at the start of the current line (line_start) and at the
    // most recent word-break opportunity (last_space). Storing line-start
    // style in LineSpan.flags ensures draw() begins each wrapped line in the
    // exact style active at byte `span.start`.
    let mut line_bold = false;
    let mut line_italic = false;
    let mut line_heading = false;
    let mut line_has_heading = false;
    let mut space_bold = false;
    let mut space_italic = false;
    let mut space_heading = false;
    let mut indent: u8 = 0;
    let mut max_w = base_max_w;
    let mut img_idx: usize = 0;

    #[inline]
    fn current_style(bold: bool, italic: bool, heading: bool) -> fonts::Style {
        LineSpan::style_from_flags(LineSpan::pack_flags(bold, italic, heading))
    }

    macro_rules! emit {
        ($start:expr, $end:expr, $justify:expr) => {
            if line_count < max_l {
                let e = trim_trailing_cr(buf, $start, $end);
                let mut flags = LineSpan::pack_flags(line_bold, line_italic, line_heading);
                if $justify && !line_has_heading {
                    flags |= LineSpan::FLAG_JUSTIFY;
                }
                lines[line_count] = LineSpan {
                    start: ($start) as u16,
                    len: (e - ($start)) as u16,
                    flags,
                    indent,
                };
                line_count += 1;
            }
        };
    }

    let mut i = 0;
    while i < n {
        let b = buf[i];

        if b == MARKER && i + 1 < n {
            if buf[i + 1] == IMG_REF && i + 2 < n {
                let path_len = buf[i + 2] as usize;
                let path_start = i + 3;
                if path_start + path_len <= n && path_len > 0 {
                    if line_start < i {
                        emit!(line_start, i, false);
                        if line_count >= max_l {
                            return (i, line_count);
                        }
                    }

                    let line_h = fonts.line_height(fonts::Style::Regular);
                    // use pre-scanned height if available, else default
                    let img_h = if img_idx < img_heights.len() && img_heights[img_idx] > 0 {
                        img_heights[img_idx]
                    } else {
                        DEFAULT_IMG_H
                    };
                    img_idx += 1;
                    // ceiling division: ensure reserved lines fully cover image height
                    let img_lines = img_h.div_ceil(line_h).max(1) as usize;

                    if line_count < max_l {
                        lines[line_count] = LineSpan {
                            start: path_start as u16,
                            len: path_len as u16,
                            flags: LineSpan::FLAG_IMAGE,
                            indent: 0,
                        };
                        line_count += 1;
                    }

                    for _ in 1..img_lines {
                        if line_count >= max_l {
                            break;
                        }
                        lines[line_count] = LineSpan {
                            start: 0,
                            len: 0,
                            flags: LineSpan::FLAG_IMAGE,
                            indent: 0,
                        };
                        line_count += 1;
                    }

                    i = path_start + path_len;
                    line_start = i;
                    line_bold = bold;
                    line_italic = italic;
                    line_heading = heading;
                    line_has_heading = heading;
                    cursor_x = 0;
                    last_space = line_start;
                    cursor_at_space = 0;
                    if line_count >= max_l {
                        return (line_start, line_count);
                    }
                    continue;
                }
            }

            match buf[i + 1] {
                BOLD_ON => bold = true,
                BOLD_OFF => bold = false,
                ITALIC_ON => italic = true,
                ITALIC_OFF => italic = false,
                HEADING_ON => {
                    heading = true;
                    line_has_heading = true;
                }
                HEADING_OFF => heading = false,
                QUOTE_ON => {
                    indent = indent.saturating_add(1);
                    max_w = base_max_w.saturating_sub(INDENT_PX * indent as u32);
                }
                QUOTE_OFF => {
                    indent = indent.saturating_sub(1);
                    max_w = base_max_w.saturating_sub(INDENT_PX * indent as u32);
                }
                _ => {}
            }
            i += 2;
            continue;
        }

        if b == b'\r' {
            i += 1;
            continue;
        }

        if b == b'\n' {
            emit!(line_start, i, false);
            line_start = i + 1;
            line_bold = bold;
            line_italic = italic;
            line_heading = heading;
            line_has_heading = heading;
            cursor_x = 0;
            last_space = line_start;
            cursor_at_space = 0;
            if line_count >= max_l {
                return (line_start, line_count);
            }
            i += 1;
            continue;
        }

        // UTF-8 multi-byte: decode the full character and measure it
        // using the font's extended glyph tables
        if b >= 0xC0 {
            let (ch, seq_len) = decode_utf8_char(buf, i);

            // soft hyphen (U+00AD): zero-width break opportunity
            if ch == '\u{00AD}' {
                last_space = i + seq_len;
                cursor_at_space = cursor_x;
                space_bold = bold;
                space_italic = italic;
                space_heading = heading;
                i += seq_len;
                continue;
            }

            // NBSP and regular spaces: word-break opportunity
            if is_wrap_space(ch) {
                let sty = current_style(bold, italic, heading);
                cursor_x += fonts.advance(' ', sty) as u32;
                last_space = i + seq_len;
                cursor_at_space = cursor_x;
                space_bold = bold;
                space_italic = italic;
                space_heading = heading;
                if cursor_x > max_w {
                    emit!(line_start, i, true);
                    line_start = i + seq_len;
                    line_bold = bold;
                    line_italic = italic;
                    line_heading = heading;
                    line_has_heading = heading;
                    cursor_x = 0;
                    last_space = line_start;
                    cursor_at_space = 0;
                    if line_count >= max_l {
                        return (line_start, line_count);
                    }
                }
                i += seq_len;
                continue;
            }

            let sty = current_style(bold, italic, heading);
            let adv = fonts.advance(ch, sty) as u32;
            cursor_x += adv;
            if cursor_x > max_w {
                if last_space > line_start {
                    emit!(line_start, last_space, true);
                    cursor_x -= cursor_at_space;
                    line_start = last_space;
                    line_bold = space_bold;
                    line_italic = space_italic;
                    line_heading = space_heading;
                    line_has_heading = space_heading || heading;
                } else {
                    emit!(line_start, i, true);
                    line_start = i;
                    line_bold = bold;
                    line_italic = italic;
                    line_heading = heading;
                    line_has_heading = heading;
                    cursor_x = adv;
                }
                last_space = line_start;
                cursor_at_space = 0;
                if line_count >= max_l {
                    return (line_start, line_count);
                }
            }
            i += seq_len;
            continue;
        }
        if b >= 0x80 {
            // stray continuation byte
            i += 1;
            continue;
        }

        // --- ASCII fast path: batch space and word runs ---
        let sty = current_style(bold, italic, heading);
        let font = fonts.font(sty);
        let glyphs = font.glyphs;

        if b == b' ' {
            let adv = glyphs[(b' ' - FIRST_CHAR) as usize].advance as u32;
            cursor_x += adv;
            last_space = i + 1;
            cursor_at_space = cursor_x;
            space_bold = bold;
            space_italic = italic;
            space_heading = heading;
            if cursor_x > max_w {
                emit!(line_start, i, true);
                line_start = i + 1;
                line_bold = bold;
                line_italic = italic;
                line_heading = heading;
                line_has_heading = heading;
                cursor_x = 0;
                last_space = line_start;
                cursor_at_space = 0;
                if line_count >= max_l {
                    return (line_start, line_count);
                }
            }
            i += 1;
            continue;
        }

        // Printable non-space ASCII (0x21..=0x7E): batch-scan the word run.
        // Find end of contiguous printable non-space ASCII bytes, sum advances.
        let word_start = i;
        let remaining = max_w.saturating_sub(cursor_x);
        let mut run_adv: u32 = 0;
        let mut j = i;
        while j < n {
            let c = buf[j];
            // stop at space, control chars, MARKER, high-bit bytes
            if c <= b' ' || c > 0x7E {
                break;
            }
            let a = glyphs[(c - FIRST_CHAR) as usize].advance as u32;
            if run_adv + a > remaining && j > word_start {
                // would overflow; stop batch here so we handle break properly
                break;
            }
            run_adv += a;
            j += 1;
        }

        if j > i {
            // consumed j - i bytes as a batch
            cursor_x += run_adv;
            i = j;
            if cursor_x > max_w {
                // overflow: break at last space or at word start
                if last_space > line_start {
                    emit!(line_start, last_space, true);
                    cursor_x -= cursor_at_space;
                    line_start = last_space;
                    line_bold = space_bold;
                    line_italic = space_italic;
                    line_heading = space_heading;
                    line_has_heading = space_heading || heading;
                } else {
                    emit!(line_start, word_start, true);
                    line_start = word_start;
                    line_bold = bold;
                    line_italic = italic;
                    line_heading = heading;
                    line_has_heading = heading;
                    // recompute cursor_x from line_start..i
                    cursor_x = 0;
                    for &c in &buf[line_start..i] {
                        if (FIRST_CHAR..=0x7E).contains(&c) {
                            cursor_x += glyphs[(c - FIRST_CHAR) as usize].advance as u32;
                        }
                    }
                }
                last_space = line_start;
                cursor_at_space = 0;
                if line_count >= max_l {
                    return (line_start, line_count);
                }
            }
            continue;
        }

        // single non-printable byte that wasn't caught above; skip
        i += 1;
    }

    if line_start < n && line_count < max_l {
        let e = trim_trailing_cr(buf, line_start, n);
        if e > line_start {
            lines[line_count] = LineSpan {
                start: line_start as u16,
                len: (e - line_start) as u16,
                flags: LineSpan::pack_flags(line_bold, line_italic, line_heading),
                indent,
            };
            line_count += 1;
        }
    }

    (n, line_count)
}

// Cap extra pixels per inter-word space so sparse wrapped lines never form rivers.
const MAX_JUSTIFY_EXTRA_PX: i32 = 12;

/// Measure the rendered width (excluding trailing spaces/markers) and internal
/// word-space count of a wrapped line. Returns `(slack_px, internal_spaces)`
/// when the line should be full-justified, or `(0, 0)` otherwise.
pub(super) fn measure_justify_line(
    line: &[u8],
    initial_flags: u8,
    fs: &fonts::FontSet,
    avail_w: i32,
) -> (i32, usize) {
    if avail_w <= 0 {
        return (0, 0);
    }
    let mut bold = initial_flags & LineSpan::FLAG_BOLD != 0;
    let mut italic = initial_flags & LineSpan::FLAG_ITALIC != 0;
    let mut heading = initial_flags & LineSpan::FLAG_HEADING != 0;
    let mut sty = LineSpan::style_from_flags(initial_flags);

    let mut width: i32 = 0;
    let mut seen_non_space = false;
    let mut spaces_so_far: usize = 0;
    let mut width_end: i32 = 0;
    let mut spaces_end: usize = 0;

    let mut j = 0usize;
    while j < line.len() {
        let b = line[j];
        if b == MARKER && j + 1 < line.len() {
            match line[j + 1] {
                BOLD_ON => bold = true,
                BOLD_OFF => bold = false,
                ITALIC_ON => italic = true,
                ITALIC_OFF => italic = false,
                HEADING_ON => heading = true,
                HEADING_OFF => heading = false,
                _ => {}
            }
            sty = LineSpan::style_from_flags(LineSpan::pack_flags(bold, italic, heading));
            j += 2;
            continue;
        }
        if b >= 0xC0 {
            let (ch, seq_len) = decode_utf8_char(line, j);
            if ch != '\u{00AD}' {
                width += fs.advance(ch, sty) as i32;
                if is_wrap_space(ch) {
                    if seen_non_space {
                        spaces_so_far += 1;
                    }
                } else {
                    seen_non_space = true;
                    width_end = width;
                    spaces_end = spaces_so_far;
                }
            }
            j += seq_len;
            continue;
        }
        if !(FIRST_CHAR..0x80).contains(&b) {
            j += 1;
            continue;
        }
        width += fs.advance(b as char, sty) as i32;
        if b == b' ' {
            if seen_non_space {
                spaces_so_far += 1;
            }
        } else {
            seen_non_space = true;
            width_end = width;
            spaces_end = spaces_so_far;
        }
        j += 1;
    }

    if spaces_end == 0 {
        return (0, 0);
    }
    let slack = avail_w - width_end;
    if slack <= 0 || slack > (spaces_end as i32) * MAX_JUSTIFY_EXTRA_PX {
        return (0, 0);
    }
    (slack, spaces_end)
}

/// Extra pixels to insert after the `space_idx`-th internal word space, using
/// Bresenham distribution so remainder pixels spread evenly across the line.
#[inline]
pub(super) fn justify_extra(slack: i32, spaces: usize, space_idx: usize) -> i32 {
    if spaces == 0 || slack <= 0 {
        return 0;
    }
    let s = spaces as i32;
    let base = slack / s;
    let rem = (slack % s) as usize;
    let bump = ((space_idx + 1) * rem) / spaces - (space_idx * rem) / spaces;
    base + bump as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn justify_extra_sums_exactly_to_slack() {
        for spaces in 1..=12 {
            for slack in 0..=40 {
                let total: i32 = (0..spaces)
                    .map(|idx| justify_extra(slack, spaces, idx))
                    .sum();
                assert_eq!(total, slack);
            }
        }
    }

    #[test]
    fn wrap_sets_justify_only_on_wrapped_body_lines() {
        let fs = fonts::FontSet::for_size(2);
        let text = b"This is a long enough paragraph that must wrap cleanly across multiple lines before ending.\nShort line.";
        let mut lines = [LineSpan::EMPTY; 16];
        let (_, count) = wrap_proportional(text, text.len(), &fs, &mut lines, 16, 260, &[]);
        assert!(count >= 3);
        assert!(lines[0].is_justified());
        assert!(!lines[count - 1].is_justified());
        let short_start = lines[count - 1].start as usize;
        let short_end = short_start + lines[count - 1].len as usize;
        assert_eq!(&text[short_start..short_end], b"Short line.");
    }

    #[test]
    fn wrap_never_justifies_headings() {
        let fs = fonts::FontSet::for_size(2);
        let mut text = alloc::vec::Vec::new();
        text.extend_from_slice(&[MARKER, HEADING_ON]);
        text.extend_from_slice(b"A very long chapter heading that wraps onto a second line");
        text.extend_from_slice(&[MARKER, HEADING_OFF]);
        let mut lines = [LineSpan::EMPTY; 8];
        let (_, count) = wrap_proportional(&text, text.len(), &fs, &mut lines, 8, 220, &[]);
        assert!(count >= 2);
        for line in &lines[..count] {
            assert!(!line.is_justified());
        }
    }

    #[test]
    fn wrap_preserves_inline_style_across_wrapped_lines() {
        let fs = fonts::FontSet::for_size(2);
        let mut text = alloc::vec::Vec::new();
        text.extend_from_slice(b"a ");
        text.extend_from_slice(&[MARKER, ITALIC_ON]);
        text.extend_from_slice(b"short italic phrase spanning across a soft line wrap boundary");
        text.extend_from_slice(&[MARKER, ITALIC_OFF]);
        let mut lines = [LineSpan::EMPTY; 8];
        let (_, count) = wrap_proportional(&text, text.len(), &fs, &mut lines, 8, 220, &[]);
        assert!(count >= 2);
        // Line 0 begins in regular style before ITALIC_ON; line 1 begins inside the italic run.
        assert_eq!(lines[0].flags & LineSpan::FLAG_ITALIC, 0);
        assert_ne!(lines[1].flags & LineSpan::FLAG_ITALIC, 0);
    }

    #[test]
    fn measure_justify_ignores_leading_and_trailing_spaces_and_guards_rivers() {
        let fs = fonts::FontSet::for_size(2);
        let line = b"  alpha beta gamma  ";
        let (slack, spaces) = measure_justify_line(line, LineSpan::FLAG_JUSTIFY, &fs, 260);
        assert_eq!(spaces, 2);
        assert!(slack > 0);
        // Huge slack exceeds river guard (2 * 12 = 24px) -> left-aligned fallback.
        assert_eq!(
            measure_justify_line(line, LineSpan::FLAG_JUSTIFY, &fs, 1000),
            (0, 0)
        );
    }
}
