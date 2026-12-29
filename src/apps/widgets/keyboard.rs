// Minimal on-screen keyboard for Wi-Fi SSID and password entry.
// Supports touch (Picco) and 4-way button navigation (X4 and Picco buttons).

use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

use super::touch_ui;
use crate::board::action::{Action, ActionEvent};
use crate::board::caps;
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::ui::{Alignment, Region, StackFmt};
use core::fmt::Write;

const MAX_LEN: usize = 64;
const INPUT_BOX: Region = Region::new(24, 108, 432, 56);
const KB_TOP: u16 = 468;
const KEY_H: u16 = 60;
const KEY_GAP: u16 = 4;
const KEY_STRIDE: u16 = KEY_H + KEY_GAP;
const ROW_COUNT: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Lower,
    Upper,
    Symbols,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Char(u8),
    Shift,
    Symbols,
    Backspace,
    Space,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardEvent {
    None,
    Changed(Region),
    Done,
    Cancel,
}

pub struct Keyboard {
    active: bool,
    title: &'static str,
    done_label: &'static str,
    buf: [u8; MAX_LEN],
    len: usize,
    max_len: usize,
    mode: Mode,
    pressed: Option<Region>,
    focused: bool,
    focus_row: usize,
    focus_col: usize,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyboard {
    pub const fn new() -> Self {
        Self {
            active: false,
            title: "",
            done_label: "Save",
            buf: [0; MAX_LEN],
            len: 0,
            max_len: MAX_LEN,
            mode: Mode::Lower,
            pressed: None,
            focused: false,
            focus_row: 0,
            focus_col: 0,
        }
    }

    pub fn open(
        &mut self,
        title: &'static str,
        done_label: &'static str,
        initial: &str,
        max: usize,
    ) {
        self.active = true;
        self.title = title;
        self.done_label = done_label;
        self.max_len = max.min(MAX_LEN);
        let n = initial.len().min(self.max_len);
        self.buf[..n].copy_from_slice(&initial.as_bytes()[..n]);
        self.len = n;
        self.mode = Mode::Lower;
        self.pressed = None;
        self.focused = !caps::HAS_TOUCH;
        self.focus_row = 0;
        self.focus_col = 0;
    }

    pub fn close(&mut self) {
        self.active = false;
        self.pressed = None;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn text(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    fn for_each_key(&self, mut f: impl FnMut(usize, usize, Region, Key, &str)) {
        let rows: [&[u8]; 2] = match self.mode {
            Mode::Lower => [b"qwertyuiop", b"asdfghjkl"],
            Mode::Upper => [b"QWERTYUIOP", b"ASDFGHJKL"],
            Mode::Symbols => [b"1234567890", b"-_/:;()$&@"],
        };
        for (r, row) in rows.iter().enumerate() {
            let y = KB_TOP + r as u16 * KEY_STRIDE;
            let n = row.len() as u16;
            let kw = (464 - (n - 1) * KEY_GAP) / n;
            let total_w = n * kw + (n - 1) * KEY_GAP;
            let x0 = (480 - total_w) / 2;
            for (c, &ch) in row.iter().enumerate() {
                let rect = Region::new(x0 + c as u16 * (kw + KEY_GAP), y, kw, KEY_H);
                let s = [ch];
                f(
                    r,
                    c,
                    rect,
                    Key::Char(ch),
                    core::str::from_utf8(&s).unwrap_or(""),
                );
            }
        }

        // Row 2
        let y2 = KB_TOP + 2 * KEY_STRIDE;
        match self.mode {
            Mode::Lower | Mode::Upper => {
                let letters: &[u8] = if self.mode == Mode::Upper {
                    b"ZXCVBNM"
                } else {
                    b"zxcvbnm"
                };
                let kw = 44u16;
                let side_w = 66u16;
                let total_w = side_w * 2 + 7 * kw + 8 * KEY_GAP;
                let x0 = (480 - total_w) / 2;
                let shift_label = if self.mode == Mode::Upper {
                    "ABC"
                } else {
                    "abc"
                };
                f(
                    2,
                    0,
                    Region::new(x0, y2, side_w, KEY_H),
                    Key::Shift,
                    shift_label,
                );
                for (c, &ch) in letters.iter().enumerate() {
                    let x = x0 + side_w + KEY_GAP + c as u16 * (kw + KEY_GAP);
                    let s = [ch];
                    f(
                        2,
                        c + 1,
                        Region::new(x, y2, kw, KEY_H),
                        Key::Char(ch),
                        core::str::from_utf8(&s).unwrap_or(""),
                    );
                }
                let bx = x0 + side_w + KEY_GAP + 7 * (kw + KEY_GAP);
                f(
                    2,
                    8,
                    Region::new(bx, y2, side_w, KEY_H),
                    Key::Backspace,
                    "Del",
                );
            }
            Mode::Symbols => {
                let syms = b".,?!'#%*+";
                let kw = 42u16;
                let del_w = 54u16;
                let total_w = 9 * kw + del_w + 9 * KEY_GAP;
                let x0 = (480 - total_w) / 2;
                for (c, &ch) in syms.iter().enumerate() {
                    let x = x0 + c as u16 * (kw + KEY_GAP);
                    let s = [ch];
                    f(
                        2,
                        c,
                        Region::new(x, y2, kw, KEY_H),
                        Key::Char(ch),
                        core::str::from_utf8(&s).unwrap_or(""),
                    );
                }
                let bx = x0 + 9 * (kw + KEY_GAP);
                f(
                    2,
                    9,
                    Region::new(bx, y2, del_w, KEY_H),
                    Key::Backspace,
                    "Del",
                );
            }
        }

        // Row 3: [123/abc] [Space] [Save/Next]
        let y3 = KB_TOP + 3 * KEY_STRIDE;
        let mode_label = if self.mode == Mode::Symbols {
            "abc"
        } else {
            "123"
        };
        f(
            3,
            0,
            Region::new(8, y3, 96, KEY_H),
            Key::Symbols,
            mode_label,
        );
        f(
            3,
            1,
            Region::new(108, y3, 252, KEY_H),
            Key::Space,
            "Space",
        );
        f(
            3,
            2,
            Region::new(364, y3, 108, KEY_H),
            Key::Done,
            self.done_label,
        );
    }

    fn key_at(&self, row: usize, col: usize) -> Option<(Region, Key)> {
        let mut found = None;
        self.for_each_key(|r, c, rect, key, _| {
            if r == row && c == col {
                found = Some((rect, key));
            }
        });
        found
    }

    fn row_len(&self, row: usize) -> usize {
        let mut count = 0;
        self.for_each_key(|r, _, _, _, _| {
            if r == row {
                count += 1;
            }
        });
        count
    }

    fn closest_col_in_row(&self, target_row: usize, target_cx: u16) -> usize {
        let mut best_col = 0;
        let mut best_dist = u16::MAX;
        self.for_each_key(|r, c, rect, _, _| {
            if r == target_row {
                let cx = rect.x + rect.w / 2;
                let dist = cx.abs_diff(target_cx);
                if dist < best_dist {
                    best_dist = dist;
                    best_col = c;
                }
            }
        });
        best_col
    }

    fn activate_key(&mut self, key: Key) -> KeyboardEvent {
        let kb_region = Region::new(0, KB_TOP, 480, ROW_COUNT as u16 * KEY_STRIDE);
        match key {
            Key::Char(ch) => {
                if self.len < self.max_len {
                    self.buf[self.len] = ch;
                    self.len += 1;
                }
                KeyboardEvent::Changed(INPUT_BOX)
            }
            Key::Space => {
                if self.len < self.max_len {
                    self.buf[self.len] = b' ';
                    self.len += 1;
                }
                KeyboardEvent::Changed(INPUT_BOX)
            }
            Key::Backspace => {
                if self.len > 0 {
                    self.len -= 1;
                }
                KeyboardEvent::Changed(INPUT_BOX)
            }
            Key::Shift => {
                self.mode = if self.mode == Mode::Upper {
                    Mode::Lower
                } else {
                    Mode::Upper
                };
                self.focus_col = self.focus_col.min(self.row_len(self.focus_row).saturating_sub(1));
                KeyboardEvent::Changed(kb_region)
            }
            Key::Symbols => {
                self.mode = if self.mode == Mode::Symbols {
                    Mode::Lower
                } else {
                    Mode::Symbols
                };
                self.focus_col = self.focus_col.min(self.row_len(self.focus_row).saturating_sub(1));
                KeyboardEvent::Changed(kb_region)
            }
            Key::Done => KeyboardEvent::Done,
        }
    }

    pub fn on_action(&mut self, event: ActionEvent) -> KeyboardEvent {
        match event {
            ActionEvent::Press(Action::Back) | ActionEvent::LongPress(Action::Back) => {
                self.active = false;
                KeyboardEvent::Cancel
            }
            ActionEvent::Press(Action::Prev) | ActionEvent::Repeat(Action::Prev) => {
                self.move_vertical(-1)
            }
            ActionEvent::Press(Action::Next) | ActionEvent::Repeat(Action::Next) => {
                self.move_vertical(1)
            }
            ActionEvent::Press(Action::PrevJump) | ActionEvent::Repeat(Action::PrevJump) => {
                self.move_horizontal(-1)
            }
            ActionEvent::Press(Action::NextJump) | ActionEvent::Repeat(Action::NextJump) => {
                self.move_horizontal(1)
            }
            ActionEvent::Press(Action::Select) => {
                self.focused = true;
                if let Some((_, key)) = self.key_at(self.focus_row, self.focus_col) {
                    self.activate_key(key)
                } else {
                    KeyboardEvent::None
                }
            }
            _ => KeyboardEvent::None,
        }
    }

    fn move_vertical(&mut self, delta: isize) -> KeyboardEvent {
        let old_rect = self.focused.then(|| self.key_at(self.focus_row, self.focus_col).map(|(r, _)| r)).flatten();
        let cur_cx = self
            .key_at(self.focus_row, self.focus_col)
            .map_or(240, |(r, _)| r.x + r.w / 2);
        let next_row = (self.focus_row as isize + delta).rem_euclid(ROW_COUNT as isize) as usize;
        let next_col = self.closest_col_in_row(next_row, cur_cx);
        self.focused = true;
        self.focus_row = next_row;
        self.focus_col = next_col;
        let new_rect = self.key_at(next_row, next_col).map(|(r, _)| r);
        match (old_rect, new_rect) {
            (Some(a), Some(b)) => KeyboardEvent::Changed(a.union(b)),
            (a, b) => a.or(b).map_or(KeyboardEvent::None, KeyboardEvent::Changed),
        }
    }

    fn move_horizontal(&mut self, delta: isize) -> KeyboardEvent {
        let len = self.row_len(self.focus_row);
        if len == 0 {
            return KeyboardEvent::None;
        }
        let old_rect = self.focused.then(|| self.key_at(self.focus_row, self.focus_col).map(|(r, _)| r)).flatten();
        let next_col = (self.focus_col as isize + delta).rem_euclid(len as isize) as usize;
        self.focused = true;
        self.focus_col = next_col;
        let new_rect = self.key_at(self.focus_row, next_col).map(|(r, _)| r);
        match (old_rect, new_rect) {
            (Some(a), Some(b)) => KeyboardEvent::Changed(a.union(b)),
            (a, b) => a.or(b).map_or(KeyboardEvent::None, KeyboardEvent::Changed),
        }
    }

    #[cfg(feature = "picco")]
    fn hit(&self, x: u16, y: u16) -> Option<(Region, Key)> {
        let p = Region::new(x, y, 1, 1);
        let mut found = None;
        self.for_each_key(|_, _, rect, key, _| {
            if rect.contains(p) {
                found = Some((rect, key));
            }
        });
        found
    }

    #[cfg(feature = "picco")]
    pub fn on_press(&mut self, x: u16, y: u16) -> Option<Region> {
        let next = self.hit(x, y).map(|(r, _)| r);
        if next != self.pressed {
            let old = self.pressed.take();
            self.pressed = next;
            match (old, next) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (a, b) => a.or(b),
            }
        } else {
            None
        }
    }

    #[cfg(feature = "picco")]
    pub fn clear_press(&mut self) -> Option<Region> {
        self.pressed.take()
    }

    #[cfg(feature = "picco")]
    pub fn on_tap(&mut self, x: u16, y: u16) -> KeyboardEvent {
        self.pressed = None;
        self.focused = false;
        if super::touch_layout::contains(super::touch_layout::BACK, x, y) {
            self.active = false;
            return KeyboardEvent::Cancel;
        }
        let Some((_, key)) = self.hit(x, y) else {
            return KeyboardEvent::None;
        };
        self.activate_key(key)
    }

    pub fn draw(&self, strip: &mut StripBuffer, font_idx: u8) {
        touch_ui::header(strip, self.title, "", caps::HAS_TOUCH, font_idx);
        if INPUT_BOX.intersects(strip.logical_window()) {
            let _ = INPUT_BOX
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                .draw(strip);
            let mut shown = StackFmt::<72>::new();
            let _ = write!(shown, "{}_", self.text());
            let input_font = fonts::body_font(0);
            let max_w = INPUT_BOX.w - 24;
            let mut slice = shown.as_str();
            while input_font.measure_str(slice) > max_w {
                let Some((next, _)) = slice.char_indices().nth(1) else {
                    break;
                };
                slice = &slice[next..];
            }
            touch_ui::text(
                strip,
                Region::new(INPUT_BOX.x + 12, INPUT_BOX.y, max_w, INPUT_BOX.h),
                slice,
                input_font,
                Alignment::CenterLeft,
            );
        }

        let font = fonts::chrome_font();
        #[cfg(feature = "x4")]
        touch_ui::text(
            strip,
            Region::new(16, KB_TOP - 32, 448, 24),
            "Vol: row   << >>: key   OK: type   Back: cancel",
            font,
            Alignment::Center,
        );

        self.for_each_key(|r, c, rect, _, label| {
            if !rect.intersects(strip.logical_window()) {
                return;
            }
            let active =
                self.pressed == Some(rect) || (self.focused && r == self.focus_row && c == self.focus_col);
            let fg = touch_ui::press_highlight(strip, rect, active);
            let _ = rect
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                .draw(strip);
            touch_ui::text_fg(strip, rect, label, font, Alignment::Center, fg);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_navigation_types_deletes_and_submits() {
        let mut kb = Keyboard::new();
        kb.open("Wi-Fi Name", "Next", "My", 32);
        assert_eq!(kb.text(), "My");
        // Focus starts on 'q' (0, 0); press Select -> "Myq"
        assert!(matches!(
            kb.on_action(ActionEvent::Press(Action::Select)),
            KeyboardEvent::Changed(_)
        ));
        assert_eq!(kb.text(), "Myq");
        // Move down twice (row 2) and left once (wraps to Del at col 8)
        kb.on_action(ActionEvent::Press(Action::Next));
        kb.on_action(ActionEvent::Press(Action::Next));
        kb.on_action(ActionEvent::Press(Action::PrevJump));
        kb.on_action(ActionEvent::Press(Action::Select));
        assert_eq!(kb.text(), "My");
        // Move down to row 3 (closest to Del is Done) and press Select
        kb.on_action(ActionEvent::Press(Action::Next));
        assert_eq!(
            kb.on_action(ActionEvent::Press(Action::Select)),
            KeyboardEvent::Done
        );
    }
}
