use core::fmt::Write as _;

#[cfg(feature = "x4")]
use embedded_graphics::pixelcolor::BinaryColor;
#[cfg(feature = "x4")]
use embedded_graphics::prelude::*;
#[cfg(feature = "x4")]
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
    Alignment, CONTENT_TOP, FULL_CONTENT_W, LARGE_MARGIN, Region, SECTION_GAP, StackFmt, TITLE_Y,
    wrap_next, wrap_prev,
};
#[cfg(feature = "x4")]
use crate::ui::{BUTTON_BAR_H, BitmapLabel};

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

#[cfg(feature = "x4")]
const ROW_H: u16 = 40;
#[cfg(feature = "picco")]
const ROW_H: u16 = 68;
#[cfg(feature = "x4")]
const ROW_GAP: u16 = 6;
#[cfg(feature = "picco")]
const ROW_GAP: u16 = 0;
const ROW_STRIDE: u16 = ROW_H + ROW_GAP;

const LABEL_X: u16 = LARGE_MARGIN;
const LABEL_W: u16 = 160;
const COL_GAP: u16 = 8;
#[cfg(feature = "x4")]
const VALUE_X: u16 = LABEL_X + LABEL_W + COL_GAP;
const VALUE_W: u16 = FULL_CONTENT_W - LABEL_W - COL_GAP;

#[cfg(feature = "x4")]
const REFRESH_ITEM: usize = 6;
#[cfg(feature = "picco")]
const REFRESH_ITEM: usize = 7;

#[cfg(feature = "x4")]
const NUM_ITEMS: usize = 7;
#[cfg(feature = "picco")]
const NUM_ITEMS: usize = 8;
const HEADING_ITEMS_GAP: u16 = SECTION_GAP;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RescanState {
    Idle,
    Start,
    Scanning {
        next_idx: usize,
        done: usize,
        total: usize,
    },
    Done(usize),
}

pub struct SettingsApp {
    selected: usize,
    scroll: usize,
    settings_view: SystemSettings,
    ui_fonts: fonts::UiFonts,
    items_top: u16,
    rescan: RescanState,
    #[cfg(feature = "picco")]
    ui_font_idx: u8,
    #[cfg(feature = "picco")]
    focused: bool,
    #[cfg(feature = "picco")]
    pressed: Option<(usize, i8)>,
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
            rescan: RescanState::Idle,
            #[cfg(feature = "picco")]
            ui_font_idx: 0,
            #[cfg(feature = "picco")]
            focused: false,
            #[cfg(feature = "picco")]
            pressed: None,
        }
    }

    pub fn set_ui_font_size(&mut self, idx: u8) {
        self.ui_fonts = fonts::UiFonts::for_size(idx);
        self.items_top = TITLE_Y + self.ui_fonts.heading.line_height + HEADING_ITEMS_GAP;
        #[cfg(feature = "picco")]
        {
            self.items_top = crate::apps::widgets::touch_layout::LIST_TOP;
            self.ui_font_idx = idx;
        }
    }

    fn visible_items(&self) -> usize {
        #[cfg(feature = "x4")]
        let avail = SCREEN_H.saturating_sub(self.items_top + BUTTON_BAR_H);
        #[cfg(feature = "picco")]
        let avail = crate::apps::widgets::touch_layout::LIST_BOTTOM.saturating_sub(self.items_top);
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
            #[cfg(feature = "picco")]
            6 => "Anti-Alias",
            i if i == REFRESH_ITEM => "Refresh Books",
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
            #[cfg(feature = "picco")]
            6 => {
                let _ = write!(buf, "{}", if settings.anti_alias { "On" } else { "Off" });
            }
            i if i == REFRESH_ITEM => match self.rescan {
                RescanState::Idle => {
                    let _ = write!(buf, "Run");
                }
                RescanState::Start => {
                    let _ = write!(buf, "...");
                }
                RescanState::Scanning { done, total, .. } => {
                    let _ = write!(buf, "{}/{}", done, total);
                }
                RescanState::Done(n) => {
                    let _ = write!(buf, "Done ({})", n);
                }
            },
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
            #[cfg(feature = "picco")]
            6 => {
                settings.anti_alias = !settings.anti_alias;
            }
            i if i == REFRESH_ITEM => {
                if !matches!(
                    self.rescan,
                    RescanState::Start | RescanState::Scanning { .. }
                ) {
                    self.rescan = RescanState::Start;
                }
                return;
            }
            _ => return,
        }
        self.settings_view = *settings;
        #[cfg(feature = "picco")]
        if self.selected == 3 {
            self.set_ui_font_size(self.settings_view.ui_font_size_idx);
        }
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
    #[cfg(feature = "x4")]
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
        #[cfg(feature = "picco")]
        {
            return Region::new(
                248,
                self.items_top + visible_idx as u16 * ROW_STRIDE,
                208,
                ROW_H,
            );
        }
        #[cfg(feature = "x4")]
        Region::new(
            VALUE_X,
            self.items_top + visible_idx as u16 * ROW_STRIDE,
            VALUE_W,
            ROW_H,
        )
    }

    #[inline]
    fn row_region(&self, visible_idx: usize) -> Region {
        #[cfg(feature = "picco")]
        {
            return Region::new(
                16,
                self.items_top + visible_idx as u16 * ROW_STRIDE,
                448,
                ROW_H,
            );
        }
        #[cfg(feature = "x4")]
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

#[cfg(feature = "picco")]
impl SettingsApp {
    fn draw_touch(&self, strip: &mut StripBuffer) {
        use crate::apps::widgets::touch_ui;
        touch_ui::header(strip, "Settings", "", true, self.ui_font_idx);
        let font = fonts::body_font(self.ui_font_idx.min(2));
        let mut value = StackFmt::<20>::new();
        for vi in 0..self.visible_items().min(NUM_ITEMS - self.scroll) {
            let i = self.scroll + vi;
            let rect = self.row_region(vi);
            if !rect.intersects(strip.logical_window()) {
                continue;
            }
            if self.focused && i == self.selected {
                touch_ui::text(
                    strip,
                    Region::new(16, rect.y, 16, rect.h),
                    ">",
                    font,
                    Alignment::Center,
                );
            }
            touch_ui::text(
                strip,
                Region::new(36, rect.y, 208, rect.h),
                Self::item_label(i),
                font,
                Alignment::CenterLeft,
            );
            let stepper = self.value_region(vi);
            self.format_value(i, &mut value);
            if i >= 5 {
                let val_rect = Region::new(stepper.x + 40, stepper.y + 10, 128, stepper.h - 20);
                if i == REFRESH_ITEM
                    && let RescanState::Start | RescanState::Scanning { .. } = self.rescan
                {
                    let frame = match self.rescan {
                        RescanState::Scanning { done, .. } => done as u8,
                        _ => 0,
                    };
                    touch_ui::loading_box(strip, val_rect, value.as_str(), frame);
                } else {
                    touch_ui::button(
                        strip,
                        val_rect,
                        value.as_str(),
                        font,
                        self.pressed == Some((vi, 0)),
                    );
                }
            } else {
                let dec_rect = Region::new(stepper.x, stepper.y + 10, 40, stepper.h - 20);
                touch_ui::button(strip, dec_rect, "<", font, self.pressed == Some((vi, -1)));
                touch_ui::text(
                    strip,
                    Region::new(stepper.x + 40, stepper.y, 128, stepper.h),
                    value.as_str(),
                    font,
                    Alignment::Center,
                );
                let inc_rect = Region::new(stepper.x + 168, stepper.y + 10, 40, stepper.h - 20);
                touch_ui::button(strip, inc_rect, ">", font, self.pressed == Some((vi, 1)));
            }
        }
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
        self.rescan = RescanState::Idle;
        #[cfg(feature = "picco")]
        {
            self.focused = false;
            self.pressed = None;
        }
        self.settings_view = *shared.settings.system_settings();
        ctx.mark_dirty(Region::new(
            0,
            CONTENT_TOP,
            SCREEN_W,
            SCREEN_H - CONTENT_TOP,
        ));
    }

    fn on_exit(&mut self, _shared: &mut AppServices) {
        self.rescan = RescanState::Idle;
        #[cfg(feature = "picco")]
        {
            self.pressed = None;
        }
    }

    async fn background(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        match self.rescan {
            RescanState::Idle | RescanState::Done(_) => {}
            RescanState::Start => {
                log::info!("settings: refreshing library titles and covers");
                shared.library.clear_titles(k);
                let _ = shared.library.ensure_loaded(k);
                let total = shared.library.count_epubs();
                self.rescan = if total == 0 {
                    RescanState::Done(0)
                } else {
                    RescanState::Scanning {
                        next_idx: 0,
                        done: 0,
                        total,
                    }
                };
                if (self.scroll..self.scroll + self.visible_items()).contains(&REFRESH_ITEM) {
                    ctx.mark_dirty(self.value_region(REFRESH_ITEM - self.scroll));
                }
            }
            RescanState::Scanning {
                next_idx,
                done,
                total,
            } => {
                if let Some((idx, name_buf, name_len, entry_size)) =
                    shared.library.next_epub(next_idx)
                {
                    let name = core::str::from_utf8(&name_buf[..name_len as usize]).unwrap_or("");
                    crate::apps::files::scan_epub_title_entry(shared, k, idx, name);
                    #[cfg(feature = "picco")]
                    {
                        let size = if entry_size > 0 {
                            entry_size
                        } else {
                            k.file_size(name).unwrap_or(0)
                        };
                        crate::apps::covers::delete_cached(k, name);
                        let _ = crate::apps::covers::extract_and_cache(k, name, size);
                    }
                    let _ = entry_size;
                    let done = done + 1;
                    self.rescan = RescanState::Scanning {
                        next_idx: idx + 1,
                        done,
                        total,
                    };
                } else {
                    log::info!("settings: library refresh complete ({} books)", done);
                    self.rescan = RescanState::Done(done);
                }
                if (self.scroll..self.scroll + self.visible_items()).contains(&REFRESH_ITEM) {
                    ctx.mark_dirty(self.value_region(REFRESH_ITEM - self.scroll));
                }
            }
        }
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
        #[cfg(feature = "picco")]
        if matches!(event, ActionEvent::Press(Action::Next | Action::Prev)) {
            self.focused = true;
        }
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
        #[cfg(feature = "picco")]
        self.draw_touch(strip);
        #[cfg(feature = "x4")]
        {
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

    #[cfg(feature = "picco")]
    fn on_touch(
        &mut self,
        x: u16,
        y: u16,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition {
        self.focused = false;
        self.clear_touch_press(ctx);
        let point = Region::new(x, y, 1, 1);
        for vi in 0..self.visible_items().min(NUM_ITEMS - self.scroll) {
            let value = self.value_region(vi);
            let item = self.scroll + vi;
            if value.contains(point) || (item >= 5 && self.row_region(vi).contains(point)) {
                let up = x >= value.x + value.w - 84;
                if item < 5 && x >= value.x + 84 && !up {
                    return Transition::None;
                }
                let old = self.selected;
                self.selected = self.scroll + vi;
                if old != self.selected
                    && (self.scroll..self.scroll + self.visible_items()).contains(&old)
                {
                    ctx.mark_dirty(self.row_region(old - self.scroll));
                }
                self.adjust(shared, up);
                if item == 3 || item == 6 {
                    ctx.mark_dirty(Region::new(0, 0, SCREEN_W, SCREEN_H));
                } else {
                    ctx.mark_dirty(self.row_region(vi));
                }
                return Transition::None;
            }
        }
        Transition::None
    }

    #[cfg(feature = "picco")]
    fn on_touch_press(&mut self, x: u16, y: u16, ctx: &mut AppContext) {
        let point = Region::new(x, y, 1, 1);
        let mut next = None;
        for vi in 0..self.visible_items().min(NUM_ITEMS - self.scroll) {
            let value = self.value_region(vi);
            let item = self.scroll + vi;
            if item >= 5 && (value.contains(point) || self.row_region(vi).contains(point)) {
                next = Some((vi, 0));
                break;
            }
            if item < 5 && value.contains(point) {
                if x < value.x + 84 {
                    next = Some((vi, -1));
                } else if x >= value.x + value.w - 84 {
                    next = Some((vi, 1));
                }
                break;
            }
        }
        if next != self.pressed {
            self.clear_touch_press(ctx);
            if let Some((vi, dir)) = next {
                self.pressed = Some((vi, dir));
                ctx.mark_dirty(self.value_region(vi));
            }
        }
    }

    #[cfg(feature = "picco")]
    fn clear_touch_press(&mut self, ctx: &mut AppContext) {
        if let Some((vi, _)) = self.pressed.take() {
            ctx.mark_dirty(self.value_region(vi));
        }
    }
}
