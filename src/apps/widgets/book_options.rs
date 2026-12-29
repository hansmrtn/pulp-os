use super::touch_layout::contains;
use crate::drivers::touch::TouchEvent;

pub const PANEL: [u16; 4] = [0, 248, 480, 312];
const OPEN: [u16; 4] = [32, 332, 416, 52];
const CACHE: [u16; 4] = [32, 384, 416, 52];
const DELETE_CACHED: [u16; 4] = [32, 436, 416, 52];
const CANCEL_CACHED: [u16; 4] = [32, 488, 416, 52];
const CONFIRM_KEEP: [u16; 4] = [32, 384, 416, 104];
const CONFIRM_DELETE: [u16; 4] = [32, 492, 416, 56];

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Closed,
    Options,
    ConfirmDelete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Result {
    None,
    Changed,
    Close,
    Open,
    ClearCache,
    Delete,
}

#[derive(Default)]
pub struct BookOptions {
    state: State,
    has_cache: bool,
    pressed: Option<[u16; 4]>,
}

impl BookOptions {
    pub fn open(&self) -> bool {
        self.state != State::Closed
    }

    pub fn show(&mut self, has_cache: bool) {
        self.state = State::Options;
        self.has_cache = has_cache;
        self.pressed = None;
    }

    pub fn close(&mut self) {
        self.state = State::Closed;
        self.pressed = None;
    }

    fn delete_row(&self) -> [u16; 4] {
        if self.has_cache { DELETE_CACHED } else { CACHE }
    }

    fn cancel_row(&self) -> [u16; 4] {
        if self.has_cache {
            CANCEL_CACHED
        } else {
            DELETE_CACHED
        }
    }

    fn hit_row(&self, x: u16, y: u16) -> Option<[u16; 4]> {
        if self.state == State::ConfirmDelete {
            if contains(CONFIRM_KEEP, x, y) {
                return Some([32, 412, 416, 48]);
            }
            if contains(CONFIRM_DELETE, x, y) {
                return Some(CONFIRM_DELETE);
            }
        } else {
            if contains(OPEN, x, y) {
                return Some(OPEN);
            }
            if self.has_cache && contains(CACHE, x, y) {
                return Some(CACHE);
            }
            if contains(self.delete_row(), x, y) {
                return Some(self.delete_row());
            }
            if contains(self.cancel_row(), x, y) {
                return Some(self.cancel_row());
            }
        }
        None
    }

    pub fn on_touch(&mut self, event: TouchEvent) -> Result {
        match event {
            TouchEvent::Press { x, y } => {
                let next = self.hit_row(x, y);
                if next != self.pressed {
                    self.pressed = next;
                    return Result::Changed;
                }
            }
            TouchEvent::Tap { x, y } => {
                let had_pressed = self.pressed.take().is_some();
                if !contains(PANEL, x, y) {
                    return Result::Close;
                }
                if self.state == State::ConfirmDelete {
                    if contains(CONFIRM_KEEP, x, y) {
                        return Result::Close;
                    }
                    if contains(CONFIRM_DELETE, x, y) {
                        return Result::Delete;
                    }
                } else {
                    if contains(OPEN, x, y) {
                        return Result::Open;
                    }
                    if self.has_cache && contains(CACHE, x, y) {
                        return Result::ClearCache;
                    }
                    if contains(self.delete_row(), x, y) {
                        self.state = State::ConfirmDelete;
                        return Result::Changed;
                    }
                    if contains(self.cancel_row(), x, y) {
                        return Result::Close;
                    }
                }
                if had_pressed {
                    return Result::Changed;
                }
            }
            TouchEvent::Swipe { start_y, y, .. } if start_y.abs_diff(y) >= 48 => {
                self.pressed = None;
                return Result::Close;
            }
            TouchEvent::Drag { .. } | TouchEvent::Swipe { .. } | TouchEvent::Cancel => {
                if self.pressed.take().is_some() {
                    return Result::Changed;
                }
            }
            TouchEvent::Hold { .. } => {}
        }
        Result::None
    }

    pub fn draw(&self, strip: &mut crate::drivers::strip::StripBuffer, title: &str) {
        use super::touch_ui;
        use crate::fonts;
        use crate::ui::{Alignment, Region};
        if !self.open() {
            return;
        }
        let panel = touch_ui::region(PANEL);
        if !panel.intersects(strip.logical_window()) {
            return;
        }
        touch_ui::clear(strip, panel);
        touch_ui::rule(strip, 0, panel.y, panel.w);
        touch_ui::rule(strip, 0, panel.y + panel.h - 1, panel.w);

        let body = fonts::body_font(1);
        let draw_row =
            |strip: &mut crate::drivers::strip::StripBuffer, rect: [u16; 4], label: &str| {
                let r = touch_ui::region(rect);
                let highlight = Region::new(r.x - 8, r.y + 2, r.w + 16, r.h - 4);
                let fg = touch_ui::press_highlight(strip, highlight, self.pressed == Some(rect));
                touch_ui::text_fg(strip, r, label, body, Alignment::CenterLeft, fg);
            };
        let confirming = self.state == State::ConfirmDelete;
        if confirming {
            touch_ui::text(
                strip,
                Region::new(32, 268, 416, 40),
                "Delete book?",
                fonts::heading_font(0),
                Alignment::CenterLeft,
            );
            touch_ui::paragraph(
                strip,
                Region::new(32, 316, 416, 56),
                title,
                fonts::chrome_font(),
                2,
            );
            draw_row(strip, [32, 412, 416, 48], "Keep");
            draw_row(strip, CONFIRM_DELETE, "Confirm delete");
        } else {
            touch_ui::paragraph(
                strip,
                Region::new(32, 266, 416, 56),
                title,
                fonts::chrome_font(),
                2,
            );
            draw_row(strip, OPEN, "Read");
            if self.has_cache {
                draw_row(strip, CACHE, "Clear cache");
            }
            draw_row(strip, self.delete_row(), "Delete");
            draw_row(strip, self.cancel_row(), "Cancel");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeating_a_delete_tap_always_keeps_the_book() {
        for has_cache in [false, true] {
            let mut options = BookOptions::default();
            options.show(has_cache);
            let [x, y, _, _] = options.delete_row();
            assert_eq!(
                options.on_touch(TouchEvent::Tap {
                    x: x + 20,
                    y: y + 20
                }),
                Result::Changed
            );
            assert_eq!(
                options.on_touch(TouchEvent::Tap {
                    x: x + 20,
                    y: y + 20
                }),
                Result::Close
            );
        }
    }

    #[test]
    fn deleting_requires_a_separate_confirming_tap() {
        let mut options = BookOptions::default();
        options.show(true);
        assert_eq!(
            options.on_touch(TouchEvent::Tap { x: 100, y: 460 }),
            Result::Changed
        );
        assert_eq!(
            options.on_touch(TouchEvent::Swipe {
                start_x: 100,
                start_y: 460,
                x: 100,
                y: 460,
            }),
            Result::None
        );
        assert_eq!(
            options.on_touch(TouchEvent::Tap { x: 100, y: 430 }),
            Result::Close
        );
        options.show(true);
        options.on_touch(TouchEvent::Tap { x: 100, y: 460 });
        assert_eq!(
            options.on_touch(TouchEvent::Tap { x: 100, y: 520 }),
            Result::Delete
        );
    }
}
