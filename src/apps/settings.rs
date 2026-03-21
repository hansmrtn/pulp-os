use core::fmt::Write as _;

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::PrimitiveStyle;

use crate::apps::{App, AppContext, AppId, Transition};
use crate::board::action::{Action, ActionEvent};
use crate::board::{SCREEN_H, SCREEN_W};
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::fonts::max_size_idx;
use crate::kernel::KernelHandle;
use crate::state::AppServices;
use crate::state::settings::{
    GHOST_CLEAR_STEP, MAX_GHOST_CLEAR, MAX_SLEEP_TIMEOUT, MIN_GHOST_CLEAR, NUM_READING_THEMES,
    SLEEP_TIMEOUT_STEP, SystemSettings, reading_theme,
};
use crate::ui::{
    Alignment, BUTTON_BAR_H, BitmapLabel, CONTENT_TOP, FULL_CONTENT_W, LARGE_MARGIN, Region,
    SECTION_GAP, StackFmt, TITLE_Y, wrap_next, wrap_prev,
};

#[inline]
fn adjust_idx(v: &mut u8, up: bool, max: u8) {
    if up {
        if *v < max {
            *v += 1;
        }
    } else if *v > 0 {
        *v -= 1;
    }
}

const ROW_H: u16 = 40;
const ROW_GAP: u16 = 6;
const ROW_STRIDE: u16 = ROW_H + ROW_GAP;

const LABEL_X: u16 = LARGE_MARGIN;
const LABEL_W: u16 = 160;
const COL_GAP: u16 = 8;
const VALUE_X: u16 = LABEL_X + LABEL_W + COL_GAP;
const VALUE_W: u16 = FULL_CONTENT_W - LABEL_W - COL_GAP;

const NUM_ITEMS: usize = 6;
const HEADING_ITEMS_GAP: u16 = SECTION_GAP;

pub struct SettingsApp {
    selected: usize,
    scroll: usize,
    settings_view: SystemSettings,
    ui_fonts: fonts::UiFonts,
    items_top: u16,
}

impl Default for SettingsApp {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsApp {
    pub fn new() -> Self {
        let uf = fonts::UiFonts::for_size(0);
        Self {
            selected: 0,
            scroll: 0,
            settings_view: SystemSettings::defaults(),
            ui_fonts: uf,
            items_top: TITLE_Y + uf.heading.line_height + HEADING_ITEMS_GAP,
        }
    }

    pub fn set_ui_font_size(&mut self, idx: u8) {
        self.ui_fonts = fonts::UiFonts::for_size(idx);
        self.items_top = TITLE_Y + self.ui_fonts.heading.line_height + HEADING_ITEMS_GAP;
    }

    fn visible_items(&self) -> usize {
        let avail = SCREEN_H.saturating_sub(self.items_top + BUTTON_BAR_H);
        let count = (avail / ROW_STRIDE) as usize;
        count.clamp(1, NUM_ITEMS)
    }

    fn item_label(i: usize) -> &'static str {
        match i {
            0 => "Sleep After",
            1 => "Ghost Clear",
            2 => "Book Font",
            3 => "UI Font",
            4 => "Theme",
            5 => "Swap Buttons",
            _ => "",
        }
    }

    fn format_value(&self, i: usize, buf: &mut StackFmt<20>) {
        let settings = &self.settings_view;
        buf.clear();
        match i {
            0 => {
                if settings.sleep_timeout == 0 {
                    let _ = write!(buf, "Never");
                } else {
                    let _ = write!(buf, "{} min", settings.sleep_timeout);
                }
            }
            1 => {
                let _ = write!(buf, "Every {}", settings.ghost_clear_every);
            }
            2 => {
                let _ = write!(
                    buf,
                    "{}",
                    fonts::font_size_name(settings.book_font_size_idx)
                );
            }
            3 => {
                let _ = write!(buf, "{}", fonts::font_size_name(settings.ui_font_size_idx));
            }
            4 => {
                let theme = reading_theme(settings.reading_theme);
                let _ = write!(buf, "{}", theme.name);
            }
            5 => {
                let _ = write!(buf, "{}", if settings.swap_buttons { "Yes" } else { "No" });
            }
            _ => {}
        }
    }

    fn adjust(&mut self, shared: &mut AppServices, up: bool) {
        let settings = shared.settings.system_settings_mut();
        match self.selected {
            0 => {
                settings.sleep_timeout = if up {
                    match settings.sleep_timeout {
                        0 => SLEEP_TIMEOUT_STEP,
                        t if t >= MAX_SLEEP_TIMEOUT => MAX_SLEEP_TIMEOUT,
                        t => t + SLEEP_TIMEOUT_STEP,
                    }
                } else {
                    match settings.sleep_timeout {
                        t if t <= SLEEP_TIMEOUT_STEP => 0,
                        t => t - SLEEP_TIMEOUT_STEP,
                    }
                };
            }
            1 => {
                settings.ghost_clear_every = if up {
                    settings
                        .ghost_clear_every
                        .saturating_add(GHOST_CLEAR_STEP)
                        .min(MAX_GHOST_CLEAR)
                } else {
                    settings
                        .ghost_clear_every
                        .saturating_sub(GHOST_CLEAR_STEP)
                        .max(MIN_GHOST_CLEAR)
                };
            }
            2 => adjust_idx(&mut settings.book_font_size_idx, up, max_size_idx()),
            3 => adjust_idx(&mut settings.ui_font_size_idx, up, max_size_idx()),
            4 => adjust_idx(&mut settings.reading_theme, up, NUM_READING_THEMES - 1),
            5 => {
                settings.swap_buttons = !settings.swap_buttons;
            }
            _ => return,
        }
        self.settings_view = *settings;
        shared.settings.mark_dirty();
    }

    fn scroll_into_view(&mut self) {
        let vis = self.visible_items();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
    }

    #[inline]
    fn label_region(&self, visible_idx: usize) -> Region {
        Region::new(
            LABEL_X,
            self.items_top + visible_idx as u16 * ROW_STRIDE,
            LABEL_W,
            ROW_H,
        )
    }

    #[inline]
    fn value_region(&self, visible_idx: usize) -> Region {
        Region::new(
            VALUE_X,
            self.items_top + visible_idx as u16 * ROW_STRIDE,
            VALUE_W,
            ROW_H,
        )
    }

    #[inline]
    fn row_region(&self, visible_idx: usize) -> Region {
        Region::new(
            LABEL_X,
            self.items_top + visible_idx as u16 * ROW_STRIDE,
            LABEL_W + COL_GAP + VALUE_W,
            ROW_H,
        )
    }

    fn list_region(&self) -> Region {
        let vis = self.visible_items();
        Region::new(
            LABEL_X,
            self.items_top,
            LABEL_W + COL_GAP + VALUE_W,
            vis as u16 * ROW_STRIDE,
        )
    }
}

impl App<AppId> for SettingsApp {
    fn on_enter(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        _k: &mut KernelHandle<'_>,
    ) {
        self.selected = 0;
        self.scroll = 0;
        self.settings_view = *shared.settings.system_settings();
        ctx.mark_dirty(Region::new(
            0,
            CONTENT_TOP,
            SCREEN_W,
            SCREEN_H - CONTENT_TOP,
        ));
    }

    fn on_resume(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        _k: &mut KernelHandle<'_>,
    ) {
        self.settings_view = *shared.settings.system_settings();
        ctx.mark_dirty(Region::new(
            0,
            CONTENT_TOP,
            SCREEN_W,
            SCREEN_H - CONTENT_TOP,
        ));
    }

    fn on_event(
        &mut self,
        event: ActionEvent,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition {
        let vis = self.visible_items();

        match event {
            ActionEvent::Press(Action::Back) => Transition::Pop,
            ActionEvent::LongPress(Action::Back) => Transition::Home,

            ActionEvent::Press(Action::Next) | ActionEvent::Press(Action::Prev) => {
                let forward = matches!(event, ActionEvent::Press(Action::Next));
                let old_selected = self.selected;
                let old_scroll = self.scroll;
                self.selected = if forward {
                    wrap_next(self.selected, NUM_ITEMS)
                } else {
                    wrap_prev(self.selected, NUM_ITEMS)
                };
                if forward && self.selected < old_selected {
                    self.scroll = 0;
                } else if !forward && self.selected > old_selected {
                    self.scroll = NUM_ITEMS.saturating_sub(vis);
                } else {
                    self.scroll_into_view();
                }
                if self.scroll != old_scroll {
                    ctx.mark_dirty(self.list_region());
                } else if self.selected != old_selected {
                    ctx.mark_dirty(self.row_region(old_selected - old_scroll));
                    ctx.mark_dirty(self.row_region(self.selected - self.scroll));
                }
                Transition::None
            }

            ActionEvent::Press(Action::NextJump) | ActionEvent::Repeat(Action::NextJump) => {
                self.adjust(shared, true);
                ctx.mark_dirty(self.value_region(self.selected - self.scroll));
                Transition::None
            }

            ActionEvent::Press(Action::PrevJump) | ActionEvent::Repeat(Action::PrevJump) => {
                self.adjust(shared, false);
                ctx.mark_dirty(self.value_region(self.selected - self.scroll));
                Transition::None
            }

            _ => Transition::None,
        }
    }

    fn draw(&self, strip: &mut StripBuffer) {
        let title_region = Region::new(
            LARGE_MARGIN,
            TITLE_Y,
            FULL_CONTENT_W,
            self.ui_fonts.heading.line_height,
        );
        BitmapLabel::new(title_region, "Settings", self.ui_fonts.heading)
            .alignment(Alignment::CenterLeft)
            .draw(strip)
            .unwrap();

        let vis = self.visible_items();
        let visible_count = vis.min(NUM_ITEMS - self.scroll);
        let mut val_buf = StackFmt::<20>::new();

        for vi in 0..visible_count {
            let item_idx = self.scroll + vi;
            let selected = item_idx == self.selected;

            BitmapLabel::new(
                self.label_region(vi),
                Self::item_label(item_idx),
                self.ui_fonts.body,
            )
            .alignment(Alignment::CenterLeft)
            .inverted(selected)
            .draw(strip)
            .unwrap();

            self.format_value(item_idx, &mut val_buf);
            BitmapLabel::new(self.value_region(vi), val_buf.as_str(), self.ui_fonts.body)
                .alignment(Alignment::Center)
                .inverted(selected)
                .draw(strip)
                .unwrap();
        }

        for vi in visible_count..vis {
            self.row_region(vi)
                .to_rect()
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
                .draw(strip)
                .unwrap();
        }
    }
}
