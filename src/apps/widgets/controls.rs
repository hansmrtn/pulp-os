#[cfg(feature = "picco")]
use core::fmt::Write;
#[cfg(feature = "picco")]
use embedded_graphics::primitives::Circle;
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

use super::control_input::{
    ACTION_H, CHAPTER_ROW_Y, ControlAction, ControlHit, ControlPanel, FONT_ROW_Y, STEP_H,
    THEME_ROW_Y,
};
#[cfg(feature = "picco")]
use super::control_input::{
    BRIGHTNESS_REGION, ICON_X, MINUS_W, MINUS_X, PLUS_W, PLUS_X, TRACK_W, TRACK_X, VALUE_W,
    VALUE_X, WARMTH_REGION,
};
use super::{icons, touch_ui};
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::state::settings::{SystemSettings, reading_theme};
#[cfg(feature = "picco")]
use crate::ui::stack_fmt::StackFmt;
use crate::ui::{Alignment, Region};

pub use super::touch_ui::region;

impl ControlPanel {
    pub fn draw(&self, strip: &mut StripBuffer, settings: &SystemSettings) {
        if !self.open {
            return;
        }
        let panel = region(self.panel_rect());
        if !panel.intersects(strip.logical_window()) {
            return;
        }
        touch_ui::clear(strip, panel);

        #[cfg(feature = "picco")]
        {
            self.draw_slider(
                strip,
                BRIGHTNESS_REGION,
                &icons::SUN,
                self.levels.brightness,
                !self.light_on,
                true,
            );
            self.draw_slider(
                strip,
                WARMTH_REGION,
                &icons::WARMTH,
                self.levels.warmth,
                false,
                false,
            );
        }

        if self.reading {
            self.draw_stepper(
                strip,
                FONT_ROW_Y,
                "Book Font",
                fonts::font_size_name(settings.book_font_size_idx),
                ControlAction::FontSmaller,
                ControlAction::FontLarger,
            );
            self.draw_stepper(
                strip,
                THEME_ROW_Y,
                "Theme",
                reading_theme(settings.reading_theme).name,
                ControlAction::ThemePrev,
                ControlAction::ThemeNext,
            );
            if self.has_chapter_row() {
                if self.has_previous_chapter {
                    self.draw_action(
                        strip,
                        Region::new(16, CHAPTER_ROW_Y, 112, ACTION_H),
                        "< Prev",
                        None,
                        Alignment::Center,
                        ControlAction::PreviousChapter,
                    );
                }
                if self.has_contents {
                    self.draw_tile(
                        strip,
                        Region::new(128, CHAPTER_ROW_Y, 112, ACTION_H),
                        "Contents",
                        &icons::LIST,
                        ControlAction::Contents,
                    );
                }
                let (bm_label, bm_icon) = if self.page_bookmarked {
                    ("Saved", &icons::BOOKMARK_FILLED)
                } else {
                    ("Bookmark", &icons::BOOKMARK_OUTLINE)
                };
                self.draw_tile(
                    strip,
                    Region::new(240, CHAPTER_ROW_Y, 112, ACTION_H),
                    bm_label,
                    bm_icon,
                    ControlAction::Bookmark,
                );
                if self.has_next_chapter {
                    self.draw_action(
                        strip,
                        Region::new(352, CHAPTER_ROW_Y, 112, ACTION_H),
                        "Next >",
                        None,
                        Alignment::Center,
                        ControlAction::NextChapter,
                    );
                }
            }
        }

        let utility_y = self.utility_y();
        let invert_label = if settings.inverted { "Light" } else { "Dark" };
        let utilities: [(&str, &[u8; 32], ControlAction); 5] = [
            ("Books", &icons::BOOK, ControlAction::Books),
            (invert_label, &icons::INVERT, ControlAction::Invert),
            ("Refresh", &icons::REFRESH, ControlAction::Refresh),
            ("Settings", &icons::GEAR, ControlAction::Settings),
            ("Sleep", &icons::MOON, ControlAction::Sleep),
        ];
        for (i, (label, icon, action)) in utilities.iter().enumerate() {
            let rect = Region::new(10 + i as u16 * 92, utility_y, 92, ACTION_H);
            self.draw_tile(strip, rect, label, icon, *action);
        }

        touch_ui::rule(strip, 0, panel.h - 1, panel.w);
    }

    fn draw_tile(
        &self,
        strip: &mut StripBuffer,
        rect: Region,
        label: &str,
        icon: &[u8; 32],
        action: ControlAction,
    ) {
        if !rect.intersects(strip.logical_window()) {
            return;
        }
        let pressed = self.pressed == Some(ControlHit::Action(action));
        let focused = self.focused == Some(action);
        let highlight = Region::new(rect.x + 2, rect.y + 2, rect.w - 4, rect.h - 4);
        let fg = touch_ui::press_highlight(strip, highlight, pressed);
        if focused && !pressed {
            let _ = highlight
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                .draw(strip);
        }
        let icon_x = rect.x as i32 + (rect.w as i32 - icons::ICON_SIZE as i32) / 2;
        let icon_y = rect.y as i32 + 6;
        icons::draw(strip, icon, icon_x, icon_y, !pressed);
        touch_ui::text_fg(
            strip,
            Region::new(rect.x + 2, rect.y + 24, rect.w - 4, rect.h - 24),
            label,
            fonts::chrome_font(),
            Alignment::Center,
            fg,
        );
    }

    fn draw_action(
        &self,
        strip: &mut StripBuffer,
        rect: Region,
        label: &str,
        icon: Option<&[u8; 32]>,
        align: Alignment,
        action: ControlAction,
    ) {
        if !rect.intersects(strip.logical_window()) {
            return;
        }
        let pressed = self.pressed == Some(ControlHit::Action(action));
        let focused = self.focused == Some(action);
        let highlight = Region::new(rect.x + 2, rect.y + 4, rect.w - 4, rect.h - 8);
        let fg = touch_ui::press_highlight(strip, highlight, pressed);
        if focused && !pressed {
            let _ = highlight
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                .draw(strip);
        }
        let font = fonts::chrome_font();
        if let Some(bmp) = icon {
            let text_w = font.measure_str(label) as i32;
            let total_w = icons::ICON_SIZE as i32 + 6 + text_w;
            let start_x = rect.x as i32 + ((rect.w as i32 - total_w) / 2).max(4);
            let icon_y = rect.y as i32 + (rect.h as i32 - icons::ICON_SIZE as i32) / 2;
            icons::draw(strip, bmp, start_x, icon_y, !pressed);
            touch_ui::text_fg(
                strip,
                Region::new(
                    (start_x + icons::ICON_SIZE as i32 + 6) as u16,
                    rect.y,
                    text_w.max(1) as u16,
                    rect.h,
                ),
                label,
                font,
                Alignment::CenterLeft,
                fg,
            );
        } else {
            touch_ui::text_fg(strip, rect, label, font, align, fg);
        }
    }

    #[cfg(feature = "picco")]
    #[inline(never)]
    fn draw_slider(
        &self,
        strip: &mut StripBuffer,
        rect: [u16; 4],
        icon: &[u8; 32],
        value: u8,
        switch_off: bool,
        is_brightness: bool,
    ) {
        let row = region(rect);
        if !row.intersects(strip.logical_window()) {
            return;
        }
        let font = fonts::chrome_font();
        let center_y = row.y + row.h / 2;
        icons::draw(
            strip,
            icon,
            ICON_X as i32,
            center_y as i32 - (icons::ICON_SIZE as i32 / 2),
            true,
        );

        for (up, x, w, label) in [(false, MINUS_X, MINUS_W, "-"), (true, PLUS_X, PLUS_W, "+")] {
            self.draw_button(
                strip,
                Region::new(x, row.y + 8, w, row.h - 16),
                label,
                fonts::body_font(1),
                ControlHit::Nudge {
                    brightness: is_brightness,
                    up,
                },
            );
        }

        // Minimalist draggable track + solid knob (enlarged double-ring while dragging)
        let knob_x = TRACK_X + (value.min(100) as u32 * TRACK_W as u32 / 100) as u16;
        let _ = Region::new(TRACK_X, center_y - 1, TRACK_W, 2)
            .to_rect()
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(strip);
        if knob_x > TRACK_X {
            let _ = Region::new(TRACK_X, center_y - 2, knob_x - TRACK_X, 5)
                .to_rect()
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                .draw(strip);
        }
        let dragging = self.active_slider == Some(is_brightness);
        if dragging {
            let _ = Circle::new(Point::new(knob_x as i32 - 11, center_y as i32 - 11), 22)
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                .draw(strip);
            let _ = Circle::new(Point::new(knob_x as i32 - 7, center_y as i32 - 7), 14)
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
                .draw(strip);
            let _ = Circle::new(Point::new(knob_x as i32 - 4, center_y as i32 - 4), 8)
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                .draw(strip);
        } else {
            let _ = Circle::new(Point::new(knob_x as i32 - 8, center_y as i32 - 8), 16)
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                .draw(strip);
        }

        let mut pct = StackFmt::<12>::new();
        if switch_off {
            let _ = write!(pct, "off {}%", value);
        } else {
            let _ = write!(pct, "{}%", value);
        }
        let val_rect = Region::new(VALUE_X, row.y + 12, VALUE_W, row.h - 24);
        if dragging {
            touch_ui::fill(strip, val_rect);
            touch_ui::text_fg(
                strip,
                Region::new(val_rect.x + 2, val_rect.y, val_rect.w - 4, val_rect.h),
                pct.as_str(),
                font,
                Alignment::Center,
                BinaryColor::Off,
            );
        } else {
            touch_ui::text(strip, val_rect, pct.as_str(), font, Alignment::CenterRight);
        }
    }

    fn draw_stepper(
        &self,
        strip: &mut StripBuffer,
        y: u16,
        label: &str,
        value: &str,
        dec: ControlAction,
        inc: ControlAction,
    ) {
        let font = fonts::chrome_font();
        if self.focused == Some(inc) {
            let _ = Region::new(16, y + 4, 448, STEP_H - 8)
                .to_rect()
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                .draw(strip);
        }
        touch_ui::text(
            strip,
            Region::new(24, y, 200, STEP_H),
            label,
            font,
            Alignment::CenterLeft,
        );
        touch_ui::text(
            strip,
            Region::new(292, y, 120, STEP_H),
            value,
            font,
            Alignment::Center,
        );
        for (x, label, action) in [(248, "<", dec), (412, ">", inc)] {
            self.draw_button(
                strip,
                Region::new(x, y + 6, 44, STEP_H - 12),
                label,
                font,
                ControlHit::Action(action),
            );
        }
    }

    fn draw_button(
        &self,
        strip: &mut StripBuffer,
        rect: Region,
        label: &str,
        font: &'static fonts::bitmap::BitmapFont,
        hit: ControlHit,
    ) {
        touch_ui::button(strip, rect, label, font, self.pressed == Some(hit));
    }
}
