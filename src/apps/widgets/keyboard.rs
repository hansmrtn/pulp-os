// Minimal on-screen touch keyboard for Wi-Fi SSID and password entry on Picco.

use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

use super::touch_ui;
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

    fn for_each_key(&self, mut f: impl FnMut(Region, Key, &str)) {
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
                f(rect, Key::Char(ch), core::str::from_utf8(&s).unwrap_or(""));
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
                f(Region::new(x0, y2, side_w, KEY_H), Key::Shift, shift_label);
                for (c, &ch) in letters.iter().enumerate() {
                    let x = x0 + side_w + KEY_GAP + c as u16 * (kw + KEY_GAP);
                    let s = [ch];
                    f(
                        Region::new(x, y2, kw, KEY_H),
                        Key::Char(ch),
                        core::str::from_utf8(&s).unwrap_or(""),
                    );
                }
                let bx = x0 + side_w + KEY_GAP + 7 * (kw + KEY_GAP);
                f(Region::new(bx, y2, side_w, KEY_H), Key::Backspace, "Del");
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
                        Region::new(x, y2, kw, KEY_H),
                        Key::Char(ch),
                        core::str::from_utf8(&s).unwrap_or(""),
                    );
                }
                let bx = x0 + 9 * (kw + KEY_GAP);
                f(Region::new(bx, y2, del_w, KEY_H), Key::Backspace, "Del");
            }
        }

        // Row 3: [123/abc] [Space] [Save/Next]
        let y3 = KB_TOP + 3 * KEY_STRIDE;
        let mode_label = if self.mode == Mode::Symbols {
            "abc"
        } else {
            "123"
        };
        f(Region::new(8, y3, 96, KEY_H), Key::Symbols, mode_label);
        f(Region::new(108, y3, 252, KEY_H), Key::Space, "Space");
        f(Region::new(364, y3, 108, KEY_H), Key::Done, self.done_label);
    }

    fn hit(&self, x: u16, y: u16) -> Option<(Region, Key)> {
        let p = Region::new(x, y, 1, 1);
        let mut found = None;
        self.for_each_key(|rect, key, _| {
            if rect.contains(p) {
                found = Some((rect, key));
            }
        });
        found
    }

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

    pub fn clear_press(&mut self) -> Option<Region> {
        self.pressed.take()
    }

    pub fn on_tap(&mut self, x: u16, y: u16) -> KeyboardEvent {
        self.pressed = None;
        if super::touch_layout::contains(super::touch_layout::BACK, x, y) {
            self.active = false;
            return KeyboardEvent::Cancel;
        }
        let Some((_, key)) = self.hit(x, y) else {
            return KeyboardEvent::None;
        };
        let kb_region = Region::new(0, KB_TOP, 480, 4 * KEY_STRIDE);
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
                KeyboardEvent::Changed(kb_region)
            }
            Key::Symbols => {
                self.mode = if self.mode == Mode::Symbols {
                    Mode::Lower
                } else {
                    Mode::Symbols
                };
                KeyboardEvent::Changed(kb_region)
            }
            Key::Done => KeyboardEvent::Done,
        }
    }

    pub fn draw(&self, strip: &mut StripBuffer, font_idx: u8) {
        touch_ui::header(strip, self.title, "", true, font_idx);
        if INPUT_BOX.intersects(strip.logical_window()) {
            let _ = INPUT_BOX
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                .draw(strip);
            let mut shown = StackFmt::<72>::new();
            let _ = write!(shown, "{}_", self.text());
            touch_ui::text(
                strip,
                Region::new(INPUT_BOX.x + 12, INPUT_BOX.y, INPUT_BOX.w - 24, INPUT_BOX.h),
                shown.as_str(),
                fonts::body_font(1),
                Alignment::CenterLeft,
            );
        }

        let font = fonts::chrome_font();
        self.for_each_key(|rect, _, label| {
            if !rect.intersects(strip.logical_window()) {
                return;
            }
            let pressed = self.pressed == Some(rect);
            let fg = touch_ui::press_highlight(strip, rect, pressed);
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
    fn typing_shift_symbols_and_backspace_work() {
        let mut kb = Keyboard::new();
        kb.open("Wi-Fi Name", "Next", "My", 32);
        assert_eq!(kb.text(), "My");
        // Tap 'a' (row 1, col 0 -> x ~ 35, y = KB_TOP + KEY_STRIDE + 30)
        let ev = kb.on_tap(35, KB_TOP + KEY_STRIDE + 30);
        assert!(matches!(ev, KeyboardEvent::Changed(_)));
        assert_eq!(kb.text(), "Mya");
        // Tap Del (row 2, right side -> x ~ 440)
        kb.on_tap(440, KB_TOP + 2 * KEY_STRIDE + 30);
        assert_eq!(kb.text(), "My");
        // Tap Done (row 3, right side -> x = 410)
        assert_eq!(
            kb.on_tap(410, KB_TOP + 3 * KEY_STRIDE + 30),
            KeyboardEvent::Done
        );
    }
}
