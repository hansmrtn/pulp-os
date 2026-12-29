// System settings: data-driven SettingId table shared by Picco and X4.
use core::fmt::Write as _;

use crate::apps::widgets::{touch_layout, touch_ui};
use crate::apps::{App, AppContext, AppId, Transition};
use crate::board::action::{Action, ActionEvent};
use crate::board::{SCREEN_H, SCREEN_W, caps};
use crate::drivers::strip::StripBuffer;
use crate::fonts::{self, max_size_idx};
use crate::kernel::KernelHandle;
use crate::state::AppServices;
use crate::state::settings::{
    GHOST_CLEAR_STEP, MAX_GHOST_CLEAR, MAX_SLEEP_TIMEOUT, MIN_GHOST_CLEAR, NUM_READING_THEMES,
    SLEEP_TIMEOUT_STEP, SystemSettings, reading_theme,
};
use crate::ui::{Alignment, CONTENT_TOP, Region, StackFmt, wrap_next, wrap_prev};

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

const ROW_H: u16 = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingId {
    SleepTimeout,
    GhostClear,
    BookFont,
    UiFont,
    Theme,
    SwapButtons,
    #[cfg(feature = "picco")]
    AntiAlias,
    Invert,
    #[cfg(feature = "picco")]
    SwitchMode,
    Timezone,
    Wifi,
    Upload,
    UsbMode,
    RefreshBooks,
}

#[cfg(feature = "picco")]
const ITEMS: &[SettingId] = &[
    SettingId::SleepTimeout,
    SettingId::GhostClear,
    SettingId::BookFont,
    SettingId::UiFont,
    SettingId::Theme,
    SettingId::SwapButtons,
    SettingId::AntiAlias,
    SettingId::Invert,
    SettingId::SwitchMode,
    SettingId::Timezone,
    SettingId::Wifi,
    SettingId::Upload,
    SettingId::UsbMode,
    SettingId::RefreshBooks,
];

#[cfg(feature = "x4")]
const ITEMS: &[SettingId] = &[
    SettingId::SleepTimeout,
    SettingId::GhostClear,
    SettingId::BookFont,
    SettingId::UiFont,
    SettingId::Theme,
    SettingId::SwapButtons,
    SettingId::Invert,
    SettingId::Timezone,
    SettingId::Wifi,
    SettingId::Upload,
    SettingId::UsbMode,
    SettingId::RefreshBooks,
];

impl SettingId {
    fn label(self) -> &'static str {
        match self {
            Self::SleepTimeout => "Sleep After",
            Self::GhostClear => "Ghost Clear",
            Self::BookFont => "Book Font",
            Self::UiFont => "UI Font",
            Self::Theme => "Theme",
            Self::SwapButtons => "Swap Buttons",
            #[cfg(feature = "picco")]
            Self::AntiAlias => "Anti-Alias",
            Self::Invert => "Invert",
            #[cfg(feature = "picco")]
            Self::SwitchMode => "Switch",
            Self::Timezone => "Timezone",
            Self::Wifi => "Wi-Fi",
            Self::Upload => "Upload",
            Self::UsbMode => "USB Mode",
            Self::RefreshBooks => "Refresh Books",
        }
    }

    fn is_stepper(self) -> bool {
        matches!(
            self,
            Self::SleepTimeout
                | Self::GhostClear
                | Self::BookFont
                | Self::UiFont
                | Self::Theme
                | Self::Timezone
        )
    }

    fn needs_full_redraw(self) -> bool {
        matches!(self, Self::UiFont | Self::Invert | Self::Wifi) || {
            #[cfg(feature = "picco")]
            {
                self == Self::AntiAlias
            }
            #[cfg(feature = "x4")]
            {
                false
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WifiEdit {
    None,
    Ssid,
    Password,
}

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
    ui_font_idx: u8,
    rescan: RescanState,
    focused: bool,
    pressed: Option<(usize, i8)>,
    wifi_ssid_view: [u8; 32],
    wifi_ssid_len: u8,
    wifi_edit: WifiEdit,
    wifi_save_pending: bool,
    wifi_sync_pending: bool,
    keyboard: crate::apps::widgets::keyboard::Keyboard,
}

impl Default for SettingsApp {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsApp {
    pub fn new() -> Self {
        Self {
            selected: 0,
            scroll: 0,
            settings_view: SystemSettings::defaults(),
            ui_font_idx: 0,
            rescan: RescanState::Idle,
            focused: !caps::HAS_TOUCH,
            pressed: None,
            wifi_ssid_view: [0; 32],
            wifi_ssid_len: 0,
            wifi_edit: WifiEdit::None,
            wifi_save_pending: false,
            wifi_sync_pending: false,
            keyboard: crate::apps::widgets::keyboard::Keyboard::new(),
        }
    }

    pub fn set_ui_font_size(&mut self, idx: u8) {
        self.ui_font_idx = idx;
    }

    fn visible_items(&self) -> usize {
        let avail = caps::LIST_BOTTOM.saturating_sub(touch_layout::LIST_TOP);
        ((avail / ROW_H) as usize).clamp(1, ITEMS.len())
    }

    fn row_region(&self, vi: usize) -> Region {
        Region::new(16, touch_layout::LIST_TOP + vi as u16 * ROW_H, 448, ROW_H)
    }

    fn value_region(&self, vi: usize) -> Region {
        Region::new(248, touch_layout::LIST_TOP + vi as u16 * ROW_H, 208, ROW_H)
    }

    fn list_region(&self) -> Region {
        Region::new(
            16,
            touch_layout::LIST_TOP,
            448,
            self.visible_items() as u16 * ROW_H,
        )
    }

    fn scroll_into_view(&mut self) {
        let vis = self.visible_items();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
    }

    fn format_value(&self, id: SettingId, buf: &mut StackFmt<20>) {
        let s = &self.settings_view;
        buf.clear();
        match id {
            SettingId::SleepTimeout => {
                if s.sleep_timeout == 0 {
                    let _ = write!(buf, "Never");
                } else {
                    let _ = write!(buf, "{} min", s.sleep_timeout);
                }
            }
            SettingId::GhostClear => {
                let _ = write!(buf, "Every {}", s.ghost_clear_every);
            }
            SettingId::BookFont => {
                let _ = write!(buf, "{}", fonts::font_size_name(s.book_font_size_idx));
            }
            SettingId::UiFont => {
                let _ = write!(buf, "{}", fonts::font_size_name(s.ui_font_size_idx));
            }
            SettingId::Theme => {
                let _ = write!(buf, "{}", reading_theme(s.reading_theme).name);
            }
            SettingId::SwapButtons => {
                let _ = write!(buf, "{}", if s.swap_buttons { "Yes" } else { "No" });
            }
            #[cfg(feature = "picco")]
            SettingId::AntiAlias => {
                let _ = write!(buf, "{}", if s.anti_alias { "On" } else { "Off" });
            }
            SettingId::Invert => {
                let _ = write!(buf, "{}", if s.inverted { "On" } else { "Off" });
            }
            #[cfg(feature = "picco")]
            SettingId::SwitchMode => {
                let _ = write!(buf, "{}", if s.switch_invert { "Invert" } else { "Light" });
            }
            SettingId::Timezone => {
                let _ = write!(buf, "UTC{:+}", s.tz_offset);
            }
            SettingId::Wifi => {
                if self.wifi_ssid_len > 0 {
                    let ssid =
                        core::str::from_utf8(&self.wifi_ssid_view[..self.wifi_ssid_len as usize])
                            .unwrap_or("Set");
                    let _ = write!(buf, "{}", ssid);
                } else {
                    let _ = write!(buf, "Set");
                }
            }
            SettingId::Upload | SettingId::UsbMode => {
                let _ = write!(buf, "Start");
            }
            SettingId::RefreshBooks => match self.rescan {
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
        }
    }

    fn adjust(&mut self, shared: &mut AppServices, up: bool) {
        let id = ITEMS[self.selected];
        let s = shared.settings.system_settings_mut();
        match id {
            SettingId::SleepTimeout => {
                s.sleep_timeout = if up {
                    match s.sleep_timeout {
                        0 => SLEEP_TIMEOUT_STEP,
                        t if t >= MAX_SLEEP_TIMEOUT => MAX_SLEEP_TIMEOUT,
                        t => t + SLEEP_TIMEOUT_STEP,
                    }
                } else {
                    match s.sleep_timeout {
                        t if t <= SLEEP_TIMEOUT_STEP => 0,
                        t => t - SLEEP_TIMEOUT_STEP,
                    }
                };
            }
            SettingId::GhostClear => {
                s.ghost_clear_every = if up {
                    s.ghost_clear_every
                        .saturating_add(GHOST_CLEAR_STEP)
                        .min(MAX_GHOST_CLEAR)
                } else {
                    s.ghost_clear_every
                        .saturating_sub(GHOST_CLEAR_STEP)
                        .max(MIN_GHOST_CLEAR)
                };
            }
            SettingId::BookFont => adjust_idx(&mut s.book_font_size_idx, up, max_size_idx()),
            SettingId::UiFont => adjust_idx(&mut s.ui_font_size_idx, up, max_size_idx()),
            SettingId::Theme => adjust_idx(&mut s.reading_theme, up, NUM_READING_THEMES - 1),
            SettingId::SwapButtons => s.swap_buttons = !s.swap_buttons,
            #[cfg(feature = "picco")]
            SettingId::AntiAlias => s.anti_alias = !s.anti_alias,
            SettingId::Invert => s.inverted = !s.inverted,
            #[cfg(feature = "picco")]
            SettingId::SwitchMode => s.switch_invert = !s.switch_invert,
            SettingId::Timezone => {
                s.tz_offset = if up {
                    (s.tz_offset + 1).min(14)
                } else {
                    (s.tz_offset - 1).max(-12)
                };
            }
            SettingId::Wifi => {
                let cur = shared.settings.wifi_config().ssid();
                self.keyboard.open(
                    "Wi-Fi Name",
                    "Next",
                    cur,
                    crate::state::settings::WIFI_SSID_CAP,
                );
                self.wifi_edit = WifiEdit::Ssid;
                return;
            }
            SettingId::Upload | SettingId::UsbMode => return,
            SettingId::RefreshBooks => {
                if !matches!(
                    self.rescan,
                    RescanState::Start | RescanState::Scanning { .. }
                ) {
                    self.rescan = RescanState::Start;
                }
                return;
            }
        }
        self.settings_view = *s;
        if id == SettingId::UiFont {
            self.set_ui_font_size(self.settings_view.ui_font_size_idx);
        }
        shared.settings.mark_dirty();
    }

    fn refresh_item_index() -> Option<usize> {
        ITEMS.iter().position(|&id| id == SettingId::RefreshBooks)
    }

    fn sync_wifi_view(&mut self, shared: &AppServices) {
        let s = shared.settings.wifi_config().ssid().as_bytes();
        let n = s.len().min(self.wifi_ssid_view.len());
        self.wifi_ssid_view[..n].copy_from_slice(&s[..n]);
        self.wifi_ssid_len = n as u8;
    }

    pub fn has_wifi_sync_request(&self) -> bool {
        self.wifi_sync_pending
    }

    pub fn take_wifi_sync_request(&mut self) -> bool {
        core::mem::take(&mut self.wifi_sync_pending)
    }

    fn handle_keyboard_event(
        &mut self,
        ev: crate::apps::widgets::keyboard::KeyboardEvent,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) {
        use crate::apps::widgets::keyboard::KeyboardEvent;
        match ev {
            KeyboardEvent::None => {}
            KeyboardEvent::Changed(region) => ctx.mark_dirty(region),
            KeyboardEvent::Cancel => {
                self.wifi_edit = WifiEdit::None;
                ctx.mark_dirty(Region::new(0, 0, SCREEN_W, SCREEN_H));
            }
            KeyboardEvent::Done => match self.wifi_edit {
                WifiEdit::Ssid => {
                    shared
                        .settings
                        .wifi_config_mut()
                        .set_ssid(self.keyboard.bytes());
                    shared.settings.mark_dirty();
                    self.sync_wifi_view(shared);
                    let cur_pass = shared.settings.wifi_config().password();
                    self.keyboard.open(
                        "Wi-Fi Password",
                        "Save",
                        cur_pass,
                        crate::state::settings::WIFI_PASS_CAP,
                    );
                    self.wifi_edit = WifiEdit::Password;
                    ctx.mark_dirty(Region::new(0, 0, SCREEN_W, SCREEN_H));
                }
                WifiEdit::Password => {
                    shared
                        .settings
                        .wifi_config_mut()
                        .set_pass(self.keyboard.bytes());
                    shared.settings.mark_dirty();
                    self.wifi_save_pending = true;
                    self.keyboard.close();
                    self.wifi_edit = WifiEdit::None;
                    ctx.mark_dirty(Region::new(0, 0, SCREEN_W, SCREEN_H));
                }
                WifiEdit::None => {
                    self.keyboard.close();
                    ctx.mark_dirty(Region::new(0, 0, SCREEN_W, SCREEN_H));
                }
            },
        }
    }

    fn draw_list(&self, strip: &mut StripBuffer) {
        if self.keyboard.is_active() {
            self.keyboard.draw(strip, self.ui_font_idx);
            return;
        }
        touch_ui::header(strip, "Settings", "", caps::HAS_TOUCH, self.ui_font_idx);
        let font = fonts::body_font(self.ui_font_idx.min(2));
        let mut value = StackFmt::<20>::new();
        for vi in 0..self.visible_items().min(ITEMS.len() - self.scroll) {
            let i = self.scroll + vi;
            let id = ITEMS[i];
            let rect = self.row_region(vi);
            if !rect.intersects(strip.logical_window()) {
                continue;
            }
            let selected = self.focused && i == self.selected;
            let fg = touch_ui::press_highlight(strip, rect, selected);
            touch_ui::text_fg(
                strip,
                Region::new(28, rect.y, 216, rect.h),
                id.label(),
                font,
                Alignment::CenterLeft,
                fg,
            );
            let stepper = self.value_region(vi);
            self.format_value(id, &mut value);
            if id == SettingId::RefreshBooks
                && let RescanState::Start | RescanState::Scanning { .. } = self.rescan
            {
                let frame = match self.rescan {
                    RescanState::Scanning { done, .. } => done as u8,
                    _ => 0,
                };
                let box_rect = Region::new(stepper.x + 40, stepper.y + 6, 128, stepper.h - 12);
                touch_ui::loading_box(strip, box_rect, value.as_str(), frame);
            } else if id.is_stepper() {
                let dec_rect = Region::new(stepper.x, stepper.y + 8, 40, stepper.h - 16);
                let dec_pressed = self.pressed == Some((vi, -1));
                if selected && !dec_pressed {
                    touch_ui::text_fg(strip, dec_rect, "<", font, Alignment::Center, fg);
                } else {
                    touch_ui::button(strip, dec_rect, "<", font, dec_pressed);
                }
                touch_ui::text_fg(
                    strip,
                    Region::new(stepper.x + 40, stepper.y, 128, stepper.h),
                    value.as_str(),
                    font,
                    Alignment::Center,
                    fg,
                );
                let inc_rect = Region::new(stepper.x + 168, stepper.y + 8, 40, stepper.h - 16);
                let inc_pressed = self.pressed == Some((vi, 1));
                if selected && !inc_pressed {
                    touch_ui::text_fg(strip, inc_rect, ">", font, Alignment::Center, fg);
                } else {
                    touch_ui::button(strip, inc_rect, ">", font, inc_pressed);
                }
            } else {
                let val_rect = Region::new(stepper.x + 40, stepper.y + 8, 128, stepper.h - 16);
                let val_pressed = self.pressed == Some((vi, 0));
                if selected && !val_pressed {
                    touch_ui::text_fg(
                        strip,
                        val_rect,
                        value.as_str(),
                        font,
                        Alignment::Center,
                        fg,
                    );
                } else {
                    touch_ui::button(strip, val_rect, value.as_str(), font, val_pressed);
                }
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
        self.focused = !caps::HAS_TOUCH;
        self.pressed = None;
        self.wifi_edit = WifiEdit::None;
        self.wifi_save_pending = false;
        self.keyboard.close();
        self.sync_wifi_view(shared);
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
        self.pressed = None;
        self.wifi_edit = WifiEdit::None;
        self.keyboard.close();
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

    async fn background(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        if self.wifi_save_pending {
            self.wifi_save_pending = false;
            let _ = shared.settings.save_if_dirty(k);
            if shared.settings.wifi_config().has_credentials() {
                self.wifi_sync_pending = true;
            }
        }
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
                if let Some(ri) = Self::refresh_item_index()
                    && (self.scroll..self.scroll + self.visible_items()).contains(&ri)
                {
                    ctx.mark_dirty(self.value_region(ri - self.scroll));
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
                    let size = if entry_size > 0 {
                        entry_size
                    } else {
                        k.file_size(name).unwrap_or(0)
                    };
                    let hash = smol_epub::cache::fnv1a(name.as_bytes());
                    crate::apps::covers::delete_cached(k, name);
                    shared.covers.evict(hash);
                    if let Some(img) = crate::apps::covers::extract_and_cache(k, name, size) {
                        shared.covers.put_hero(hash, size, Some(img.to_cached()));
                        if let Some(thumb) = crate::apps::covers::scale_cover(
                            &img,
                            crate::apps::covers::ROW_W,
                            crate::apps::covers::ROW_H,
                        ) {
                            shared.covers.put_thumb(hash, size, Some(thumb.to_cached()));
                        }
                    }
                    self.rescan = RescanState::Scanning {
                        next_idx: idx + 1,
                        done: done + 1,
                        total,
                    };
                } else {
                    log::info!("settings: library refresh complete ({} books)", done);
                    self.rescan = RescanState::Done(done);
                }
                if let Some(ri) = Self::refresh_item_index()
                    && (self.scroll..self.scroll + self.visible_items()).contains(&ri)
                {
                    ctx.mark_dirty(self.value_region(ri - self.scroll));
                }
            }
        }
    }

    fn on_event(
        &mut self,
        event: ActionEvent,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition {
        if self.keyboard.is_active() {
            let ev = self.keyboard.on_action(event);
            self.handle_keyboard_event(ev, ctx, shared);
            return Transition::None;
        }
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
                    wrap_next(self.selected, ITEMS.len())
                } else {
                    wrap_prev(self.selected, ITEMS.len())
                };
                if forward && self.selected < old_selected {
                    self.scroll = 0;
                } else if !forward && self.selected > old_selected {
                    self.scroll = ITEMS.len().saturating_sub(vis);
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

            ActionEvent::Press(Action::Select)
            | ActionEvent::Press(Action::NextJump)
            | ActionEvent::Repeat(Action::NextJump) => {
                let id = ITEMS[self.selected];
                if id == SettingId::Upload {
                    return Transition::Push(AppId::Upload);
                }
                if id == SettingId::UsbMode {
                    return Transition::Push(AppId::UsbMode);
                }
                self.adjust(shared, true);
                if id.needs_full_redraw() {
                    ctx.request_full_redraw();
                } else {
                    ctx.mark_dirty(self.row_region(self.selected - self.scroll));
                }
                Transition::None
            }

            ActionEvent::Press(Action::PrevJump) | ActionEvent::Repeat(Action::PrevJump) => {
                let id = ITEMS[self.selected];
                self.adjust(shared, false);
                if id.needs_full_redraw() {
                    ctx.request_full_redraw();
                } else {
                    ctx.mark_dirty(self.row_region(self.selected - self.scroll));
                }
                Transition::None
            }

            _ => Transition::None,
        }
    }

    fn draw(&self, strip: &mut StripBuffer) {
        self.draw_list(strip);
    }

    fn has_background_work(&self) -> bool {
        self.wifi_save_pending
            || matches!(
                self.rescan,
                RescanState::Start | RescanState::Scanning { .. }
            )
    }

    #[cfg(feature = "picco")]
    fn on_touch(
        &mut self,
        x: u16,
        y: u16,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition {
        if self.keyboard.is_active() {
            let ev = self.keyboard.on_tap(x, y);
            self.handle_keyboard_event(ev, ctx, shared);
            return Transition::None;
        }
        self.focused = false;
        self.clear_touch_press(ctx);
        let point = Region::new(x, y, 1, 1);
        for vi in 0..self.visible_items().min(ITEMS.len() - self.scroll) {
            let value = self.value_region(vi);
            let item = self.scroll + vi;
            let id = ITEMS[item];
            let is_stepper = id.is_stepper();
            if value.contains(point) || (!is_stepper && self.row_region(vi).contains(point)) {
                let up = x >= value.x + value.w - 84;
                if is_stepper && x >= value.x + 84 && !up {
                    return Transition::None;
                }
                let old = self.selected;
                self.selected = item;
                if old != self.selected
                    && (self.scroll..self.scroll + self.visible_items()).contains(&old)
                {
                    ctx.mark_dirty(self.row_region(old - self.scroll));
                }
                if id == SettingId::Upload {
                    return Transition::Push(AppId::Upload);
                }
                if id == SettingId::UsbMode {
                    return Transition::Push(AppId::UsbMode);
                }
                self.adjust(shared, up);
                if id.needs_full_redraw() {
                    ctx.request_full_redraw();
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
        if self.keyboard.is_active() {
            if let Some(region) = self.keyboard.on_press(x, y) {
                ctx.mark_dirty(region);
            }
            return;
        }
        let point = Region::new(x, y, 1, 1);
        let mut next = None;
        for vi in 0..self.visible_items().min(ITEMS.len() - self.scroll) {
            let value = self.value_region(vi);
            let id = ITEMS[self.scroll + vi];
            if !id.is_stepper() && (value.contains(point) || self.row_region(vi).contains(point)) {
                next = Some((vi, 0));
                break;
            }
            if id.is_stepper() && value.contains(point) {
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
        if let Some(region) = self.keyboard.clear_press() {
            ctx.mark_dirty(region);
        }
        if let Some((vi, _)) = self.pressed.take() {
            ctx.mark_dirty(self.value_region(vi));
        }
    }
}
