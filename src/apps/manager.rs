// app lifecycle manager: nav stack, dispatch, font propagation, draw
//
// all dispatch is static (monomorphized via with_app!); no dyn, no vtable
// loading indicator is drawn between app content and overlays so it
// sits on top of page content but under quick menu and button bumps

use crate::apps::files::FilesApp;
use crate::apps::home::HomeApp;
use crate::apps::reader::ReaderApp;
use crate::apps::settings::SettingsApp;
use crate::apps::{App, AppContext, AppId, Launcher, PendingSetting, Redraw, Transition};
use esp_hal::delay::Delay;

#[cfg(feature = "x4")]
use crate::apps::widgets::ButtonFeedback;
use crate::apps::widgets::QuickMenu;
use crate::apps::widgets::quick_menu::{MAX_APP_ACTIONS, QuickMenuResult};
use crate::board::action::{Action, ActionEvent, ButtonMapper};
use crate::board::{Epd, SCREEN_H, SCREEN_W};
use crate::drivers::input::Event;
use crate::drivers::sdcard::SdStorage;
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::kernel::KernelHandle;
use crate::kernel::app::AppLayer;
use crate::state::AppServices;
use crate::state::session;
use crate::ui::Region;

// monomorphized dispatch from AppId to concrete app type;
// two arms: `mut` for &mut *, `ref` for &*
macro_rules! dispatch_app {
    ($id:expr, $mgr:expr, mut, |$app:ident| $body:expr) => {
        match $id {
            AppId::Home => {
                let $app = &mut *$mgr.home;
                $body
            }
            AppId::Files => {
                let $app = &mut *$mgr.files;
                $body
            }
            AppId::Reader => {
                let $app = &mut *$mgr.reader;
                $body
            }
            AppId::Settings => {
                let $app = &mut *$mgr.settings;
                $body
            }
            AppId::Upload => {
                unreachable!("Upload handled outside dispatch");
            }
        }
    };
    ($id:expr, $mgr:expr, ref, |$app:ident| $body:expr) => {
        match $id {
            AppId::Home => {
                let $app = &*$mgr.home;
                $body
            }
            AppId::Files => {
                let $app = &*$mgr.files;
                $body
            }
            AppId::Reader => {
                let $app = &*$mgr.reader;
                $body
            }
            AppId::Settings => {
                let $app = &*$mgr.settings;
                $body
            }
            AppId::Upload => {
                unreachable!("Upload handled outside dispatch");
            }
        }
    };
}

macro_rules! with_app {
    ($id:expr, $mgr:expr, |$app:ident| $body:expr) => {
        dispatch_app!($id, $mgr, mut, |$app| $body)
    };
}

macro_rules! with_app_ref {
    ($id:expr, $mgr:expr, |$app:ident| $body:expr) => {
        dispatch_app!($id, $mgr, ref, |$app| $body)
    };
}

#[allow(unused_imports)]
pub(crate) use with_app;
#[allow(unused_imports)]
pub(crate) use with_app_ref;

pub struct AppManager {
    pub launcher: &'static mut Launcher,
    pub shared: &'static mut AppServices,

    pub home: &'static mut HomeApp,
    pub files: &'static mut FilesApp,
    pub reader: &'static mut ReaderApp,
    pub settings: &'static mut SettingsApp,

    pub quick_menu: &'static mut QuickMenu,
    #[cfg(feature = "x4")]
    pub bumps: &'static mut ButtonFeedback,

    pub mapper: ButtonMapper,
    #[cfg(feature = "picco")]
    controls: crate::apps::widgets::control_input::ControlPanel,
    sleep_requested: bool,
    #[cfg(feature = "picco")]
    controls_save_pending: bool,
    #[cfg(feature = "picco")]
    book_options: crate::apps::widgets::book_options::BookOptions,
    #[cfg(feature = "picco")]
    battery: crate::apps::widgets::battery_status::BatteryStatus,
    #[cfg(feature = "picco")]
    back_pressed: bool,
    #[cfg(feature = "picco")]
    opening_from_home: bool,
    #[cfg(feature = "picco")]
    home_spinner: u8,
    #[cfg(feature = "picco")]
    last_switch_invert: Option<bool>,
}

impl AppManager {
    const SCREEN_REGION: Region = Region::new(0, 0, SCREEN_W, SCREEN_H);

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        launcher: &'static mut Launcher,
        shared: &'static mut AppServices,
        home: &'static mut HomeApp,
        files: &'static mut FilesApp,
        reader: &'static mut ReaderApp,
        settings: &'static mut SettingsApp,
        quick_menu: &'static mut QuickMenu,
        #[cfg(feature = "x4")] bumps: &'static mut ButtonFeedback,
        mapper: ButtonMapper,
    ) -> Self {
        Self {
            launcher,
            shared,
            home,
            files,
            reader,
            settings,
            quick_menu,
            #[cfg(feature = "x4")]
            bumps,
            mapper,
            #[cfg(feature = "picco")]
            controls: Default::default(),
            sleep_requested: false,
            #[cfg(feature = "picco")]
            controls_save_pending: false,
            #[cfg(feature = "picco")]
            book_options: Default::default(),
            #[cfg(feature = "picco")]
            battery: Default::default(),
            #[cfg(feature = "picco")]
            back_pressed: false,
            #[cfg(feature = "picco")]
            opening_from_home: false,
            #[cfg(feature = "picco")]
            home_spinner: 0,
            #[cfg(feature = "picco")]
            last_switch_invert: None,
        }
    }

    #[inline]
    pub fn active(&self) -> AppId {
        self.launcher.active()
    }

    #[inline]
    pub fn ctx(&self) -> &AppContext {
        &self.launcher.ctx
    }

    #[inline]
    pub fn ctx_mut(&mut self) -> &mut AppContext {
        &mut self.launcher.ctx
    }

    #[inline]
    pub fn has_redraw(&self) -> bool {
        self.launcher.ctx.has_redraw()
    }

    #[inline]
    pub fn take_redraw(&mut self) -> Redraw {
        self.launcher.ctx.take_redraw()
    }

    #[inline]
    pub fn request_full_redraw(&mut self) {
        self.launcher.ctx.request_full_redraw();
    }

    #[inline]
    pub fn apply_nav(&mut self, transition: Transition) -> Option<crate::apps::NavEvent> {
        self.launcher.apply(transition)
    }

    pub fn load_eager_settings(&mut self, k: &mut KernelHandle<'_>) {
        self.shared.load_eager(k);
        self.propagate_fonts();
        self.sync_button_config();
        #[cfg(feature = "picco")]
        self.sync_frontlight();
    }

    // sync button mapper and label widget from settings
    pub fn sync_button_config(&mut self) {
        let swap = self.shared.settings.system_settings().swap_buttons;
        self.mapper.set_swap(swap);
        #[cfg(feature = "picco")]
        {
            let switch_invert = self.shared.settings.system_settings().switch_invert;
            if self.last_switch_invert != Some(switch_invert) {
                self.last_switch_invert = Some(switch_invert);
                crate::kernel::tasks::SWITCH_INVERTS.signal(switch_invert);
            }
        }
        #[cfg(feature = "x4")]
        if self.bumps.set_swap(swap) {
            // labels changed, need to redraw the button bar
            self.launcher.ctx.mark_dirty(crate::ui::Region::new(
                0,
                crate::board::SCREEN_H - crate::ui::BUTTON_BAR_H,
                crate::board::SCREEN_W,
                crate::ui::BUTTON_BAR_H,
            ));
        }
    }

    pub fn load_home_recent(&mut self, k: &mut KernelHandle<'_>) {
        self.home.load_recent(k);
    }

    pub fn enter_initial(&mut self, k: &mut KernelHandle<'_>) {
        self.home.on_enter(&mut self.launcher.ctx, self.shared, k);
    }

    pub fn save_resume_data(&self, out: &mut [u8]) -> Option<usize> {
        let mut session = session::SessionData::new();
        session.nav_depth = self.launcher.depth() as u8;
        for i in 0..session::MAX_NAV_STACK {
            session.nav_stack[i] = if i < self.launcher.depth() {
                self.launcher.stack_at(i).as_raw()
            } else {
                AppId::Home.as_raw()
            };
        }

        session.reader_filename_len = self.reader.filename_len() as u8;
        let len = session.reader_filename_len as usize;
        session.reader_filename[..len].copy_from_slice(self.reader.filename_bytes());
        session.reader_is_epub = self.reader.is_epub();
        session.reader_chapter = self.reader.chapter();
        session.reader_byte_offset = self.reader.byte_offset();
        session.reader_font_size = self.reader.font_size_idx();

        session.files_scroll = self.files.scroll() as u16;
        session.files_selected = self.files.selected() as u8;
        session.files_total = self.files.total() as u16;

        session.home_state = self.home.state_id();
        session.home_selected = self.home.selected() as u8;
        session.home_bm_selected = self.home.bm_selected() as u8;
        session.home_bm_scroll = self.home.bm_scroll() as u8;

        let len = session.encode(out)?;
        log::info!(
            "session: collected nav_depth={} active={:?}",
            session.nav_depth,
            self.launcher.active()
        );
        Some(len)
    }

    pub fn restore_resume_data(&mut self, data: &[u8], k: &mut KernelHandle<'_>) -> bool {
        let session = match session::SessionData::decode(data) {
            Some(session) => session,
            None => {
                log::warn!("session: invalid payload");
                return false;
            }
        };

        if AppId::from_raw(session.nav_stack[0]) != Some(AppId::Home) {
            log::warn!("session: invalid root app id {}", session.nav_stack[0]);
            return false;
        }

        for raw in &session.nav_stack[..session.nav_depth as usize] {
            if AppId::from_raw(*raw).is_none() {
                log::warn!("session: invalid app id {}", raw);
                return false;
            }
        }

        self.launcher
            .restore_stack(session.nav_depth as usize, &session.nav_stack, |id| {
                AppId::from_raw(id).unwrap_or(AppId::Home)
            });

        self.propagate_fonts();

        self.home.on_enter(&mut self.launcher.ctx, self.shared, k);
        self.home.restore_state(
            session.home_state,
            session.home_selected as usize,
            session.home_bm_selected as usize,
            session.home_bm_scroll as usize,
        );

        let depth = self.launcher.depth();
        if depth > 1 {
            self.home.on_suspend(self.shared);
        }

        for i in 1..depth {
            let app_id = self.launcher.stack_at(i);
            let is_active = i + 1 == depth;

            match app_id {
                AppId::Files => {
                    self.files.on_enter(&mut self.launcher.ctx, self.shared, k);
                    self.files.restore_state(
                        session.files_scroll as usize,
                        session.files_selected as usize,
                        session.files_total as usize,
                    );
                    if !is_active {
                        self.files.on_suspend(self.shared);
                    }
                }
                AppId::Reader => {
                    let filename = &session.reader_filename[..session.reader_filename_len as usize];
                    self.launcher.ctx.set_message(filename);
                    self.reader.on_enter(&mut self.launcher.ctx, self.shared, k);
                    self.reader.restore_state(
                        filename,
                        session.reader_is_epub,
                        session.reader_chapter,
                        0,
                        session.reader_byte_offset,
                        session.reader_font_size,
                    );
                    if !is_active {
                        self.reader.on_suspend(self.shared);
                    }
                }
                AppId::Settings => {
                    self.settings
                        .on_enter(&mut self.launcher.ctx, self.shared, k);
                    if !is_active {
                        self.settings.on_suspend(self.shared);
                    }
                }
                AppId::Home | AppId::Upload => {}
            }
        }

        self.launcher.ctx.request_full_redraw();

        log::info!(
            "session: restored nav stack depth={} active={:?}",
            session.nav_depth,
            self.launcher.active()
        );
        true
    }

    // power-button long-press must be intercepted by the scheduler
    // before calling this method
    pub fn dispatch_event(&mut self, hw_event: Event) -> Transition {
        #[cfg(feature = "picco")]
        match hw_event {
            Event::Touch(touch) => return self.dispatch_touch(touch),
            Event::FrontlightChanged(on) => {
                self.controls.light_on = on;
                if self.controls.open {
                    self.launcher
                        .ctx
                        .mark_dirty(crate::apps::widgets::controls::region(
                            crate::apps::widgets::control_input::BRIGHTNESS_REGION,
                        ));
                }
                return Transition::None;
            }
            Event::SwitchChanged(on) => {
                let settings = self.shared.settings.system_settings_mut();
                if settings.switch_invert && settings.inverted != on {
                    settings.inverted = on;
                    self.shared.settings.mark_dirty();
                    self.controls_save_pending = true;
                    self.request_full_redraw();
                }
                return Transition::None;
            }
            _ => {}
        }
        let Some(event) = self.mapper.map_event(hw_event) else {
            return Transition::None;
        };
        self.dispatch_action(event)
    }

    fn dispatch_action(&mut self, event: ActionEvent) -> Transition {
        #[cfg(feature = "picco")]
        if self.book_options.open() {
            if matches!(event, ActionEvent::Press(Action::Back | Action::Menu)) {
                self.close_book_options();
            }
            return Transition::None;
        }
        #[cfg(feature = "picco")]
        if self.controls.open {
            if matches!(event, ActionEvent::Press(Action::Back | Action::Menu)) {
                self.close_controls();
            }
            return Transition::None;
        }
        if self.quick_menu.open {
            return self.handle_quick_menu(event);
        }

        if matches!(event, ActionEvent::Press(Action::Menu)) {
            #[cfg(feature = "picco")]
            self.open_controls();
            #[cfg(feature = "x4")]
            self.show_app_menu();
            return Transition::None;
        }

        let active = self.launcher.active();
        with_app!(active, self, |app| {
            app.on_event(event, &mut self.launcher.ctx, self.shared)
        })
    }

    #[cfg(feature = "picco")]
    fn clear_touch_feedback(&mut self) {
        if self.back_pressed {
            self.back_pressed = false;
            self.launcher
                .ctx
                .mark_dirty(crate::apps::widgets::touch_ui::region(
                    crate::apps::widgets::touch_layout::BACK,
                ));
        }
        let active = self.active();
        with_app!(active, self, |app| {
            app.clear_touch_press(&mut self.launcher.ctx)
        });
    }

    #[cfg(feature = "picco")]
    fn dispatch_touch(&mut self, touch: crate::drivers::touch::TouchEvent) -> Transition {
        use crate::apps::widgets::touch_layout::{self, ReaderTap};
        use crate::drivers::touch::TouchEvent;
        if crate::drivers::touch::goes_home(touch) {
            self.clear_touch_feedback();
            if self.controls.open {
                self.close_controls();
            }
            if self.book_options.open() {
                self.close_book_options();
            }
            if self.quick_menu.open {
                self.sync_quick_menu();
                self.quick_menu.hide();
                self.launcher.ctx.mark_dirty(self.quick_menu.region());
            }
            if self.active() == AppId::Home {
                self.home.on_event(
                    ActionEvent::Press(Action::Back),
                    &mut self.launcher.ctx,
                    self.shared,
                );
            }
            return Transition::Home;
        }
        // Check open controls BEFORE pulls_down so dragging the Brightness
        // slider near the top of the screen is never hijacked as a pull-down.
        if self.controls.open {
            let result = self.controls.on_touch(touch);
            return self.apply_control_result(result);
        }
        if crate::drivers::touch::pulls_down(touch) {
            self.clear_touch_feedback();
            if self.book_options.open() {
                self.close_book_options();
            }
            if self.quick_menu.open {
                self.sync_quick_menu();
                self.quick_menu.hide();
                self.launcher.ctx.mark_dirty(self.quick_menu.region());
            }
            self.open_controls();
            return Transition::None;
        }
        if self.book_options.open() {
            let result = self.book_options.on_touch(touch);
            return self.apply_book_result(result);
        }
        match touch {
            TouchEvent::Press { x, y } => {
                if self.quick_menu.open {
                    return Transition::None;
                }
                let immersive_reader = self.active() == AppId::Reader && self.reader.is_reading();
                if immersive_reader {
                    return Transition::None;
                }
                let has_back = self.active() != AppId::Home || self.home.is_history();
                if has_back && touch_layout::contains(touch_layout::BACK, x, y) {
                    if !self.back_pressed {
                        self.back_pressed = true;
                        self.launcher
                            .ctx
                            .mark_dirty(crate::apps::widgets::touch_ui::region(touch_layout::BACK));
                    }
                    return Transition::None;
                }
                if (40..760).contains(&y) {
                    let active = self.active();
                    with_app!(active, self, |app| {
                        app.on_touch_press(x, y, &mut self.launcher.ctx)
                    });
                }
                Transition::None
            }
            TouchEvent::Hold { x, y } => {
                self.clear_touch_feedback();
                if self.active() == AppId::Files && self.files.hold_book(x, y) {
                    self.book_options.show(self.files.selected_has_cache());
                    self.launcher
                        .ctx
                        .mark_dirty(crate::apps::widgets::touch_ui::region(
                            crate::apps::widgets::book_options::PANEL,
                        ));
                }
                Transition::None
            }
            TouchEvent::Tap { x, y } => {
                self.clear_touch_feedback();
                if self.quick_menu.open {
                    let result = self.quick_menu.on_touch(x, y);
                    return self.apply_quick_menu_result(result);
                }
                let immersive_reader = self.active() == AppId::Reader && self.reader.is_reading();
                let has_back = self.active() != AppId::Home || self.home.is_history();
                if has_back && !immersive_reader && touch_layout::contains(touch_layout::BACK, x, y)
                {
                    return self.dispatch_action(ActionEvent::Press(Action::Back));
                }
                if y < 16 || (immersive_reader && y < 40) {
                    self.open_controls();
                    return Transition::None;
                }
                if immersive_reader && touch_layout::reader_tap(x, y) == ReaderTap::ReadingControls
                {
                    self.open_controls();
                    return Transition::None;
                }
                let active = self.active();
                with_app!(active, self, |app| {
                    app.on_touch(x, y, &mut self.launcher.ctx, self.shared)
                })
            }
            TouchEvent::Drag { .. } | TouchEvent::Cancel => {
                self.clear_touch_feedback();
                Transition::None
            }
            TouchEvent::Swipe {
                start_x,
                start_y,
                x,
                y,
            } => {
                self.clear_touch_feedback();
                if self.quick_menu.open {
                    return Transition::None;
                }
                let dx = x as i16 - start_x as i16;
                let dy = y as i16 - start_y as i16;
                if !(40..760).contains(&start_y) || dx.unsigned_abs().max(dy.unsigned_abs()) < 48 {
                    return Transition::None;
                }
                let forward = if dx.unsigned_abs() >= dy.unsigned_abs() {
                    dx < 0
                } else {
                    dy < 0
                };
                if self.active() == AppId::Files {
                    self.files.browse_page(forward, &mut self.launcher.ctx);
                    return Transition::None;
                }
                if self.active() == AppId::Home {
                    self.home.browse_history(forward, &mut self.launcher.ctx);
                    return Transition::None;
                }
                if self.active() == AppId::Reader && self.reader.is_contents() {
                    self.reader.browse_contents(forward, &mut self.launcher.ctx);
                    return Transition::None;
                }
                if self.active() == AppId::Reader {
                    self.dispatch_action(ActionEvent::Press(if forward {
                        Action::Next
                    } else {
                        Action::Prev
                    }))
                } else {
                    Transition::None
                }
            }
        }
    }

    #[cfg(feature = "x4")]
    fn show_app_menu(&mut self) {
        let active = self.active();
        let actions: &[_] = with_app!(active, self, |app| app.quick_actions());
        self.quick_menu.show(actions);
        self.launcher.ctx.mark_dirty(self.quick_menu.region());
    }

    #[cfg(feature = "picco")]
    fn sync_frontlight(&self) {
        let settings = self.shared.settings.system_settings();
        crate::kernel::tasks::FRONTLIGHT_LEVELS.signal(crate::drivers::light_levels::LightLevels {
            brightness: settings.brightness,
            warmth: settings.warmth,
        });
    }

    #[cfg(feature = "picco")]
    fn open_controls(&mut self) {
        let settings = self.shared.settings.system_settings();
        self.controls
            .show(crate::drivers::light_levels::LightLevels {
                brightness: settings.brightness,
                warmth: settings.warmth,
            });
        let reading = self.active() == AppId::Reader && self.reader.is_reading();
        self.controls.reading = reading;
        self.controls.has_contents = reading && self.reader.has_contents();
        self.controls.page_bookmarked = reading && self.reader.is_current_page_bookmarked();
        let (previous, next) = self.reader.chapter_controls();
        self.controls.has_previous_chapter = reading && previous;
        self.controls.has_next_chapter = reading && next;
        self.launcher
            .ctx
            .mark_dirty(crate::apps::widgets::controls::region(
                self.controls.panel_rect(),
            ));
    }

    #[cfg(feature = "picco")]
    fn close_controls(&mut self) {
        let rect = self.controls.panel_rect();
        self.controls.open = false;
        self.controls.clear_feedback();
        self.controls_save_pending = true;
        self.launcher
            .ctx
            .mark_dirty(crate::apps::widgets::controls::region(rect));
    }

    #[cfg(feature = "picco")]
    fn apply_control_result(
        &mut self,
        result: crate::apps::widgets::control_input::ControlResult,
    ) -> Transition {
        use crate::apps::widgets::control_input::{
            BRIGHTNESS_REGION, ControlAction, ControlResult, WARMTH_REGION,
        };
        match result {
            ControlResult::None => {}
            ControlResult::Close => self.close_controls(),
            ControlResult::Pressed(rect) => {
                self.launcher
                    .ctx
                    .mark_dirty(crate::apps::widgets::controls::region(rect));
            }
            ControlResult::Light {
                brightness,
                finished,
            } => {
                let levels = self.controls.levels;
                let settings = self.shared.settings.system_settings_mut();
                if settings.brightness != levels.brightness || settings.warmth != levels.warmth {
                    settings.brightness = levels.brightness;
                    settings.warmth = levels.warmth;
                    self.shared.settings.mark_dirty();
                    self.sync_frontlight();
                }
                let region = crate::apps::widgets::controls::region(if brightness {
                    BRIGHTNESS_REGION
                } else {
                    WARMTH_REGION
                });
                if finished {
                    self.controls_save_pending = true;
                    self.launcher.ctx.mark_dirty(region);
                } else {
                    self.launcher.ctx.mark_dirty_coalesced_for(region, 80);
                }
            }
            ControlResult::Action(action) => match action {
                ControlAction::FontSmaller
                | ControlAction::FontLarger
                | ControlAction::ThemePrev
                | ControlAction::ThemeNext => {
                    let settings = self.shared.settings.system_settings_mut();
                    let previous = (settings.book_font_size_idx, settings.reading_theme);
                    let max_theme = crate::state::settings::NUM_READING_THEMES.saturating_sub(1);
                    match action {
                        ControlAction::FontSmaller => {
                            settings.book_font_size_idx =
                                settings.book_font_size_idx.saturating_sub(1);
                        }
                        ControlAction::FontLarger => {
                            settings.book_font_size_idx =
                                (settings.book_font_size_idx + 1).min(fonts::max_size_idx());
                        }
                        ControlAction::ThemePrev => {
                            settings.reading_theme = settings.reading_theme.saturating_sub(1);
                        }
                        ControlAction::ThemeNext => {
                            settings.reading_theme = (settings.reading_theme + 1).min(max_theme);
                        }
                        _ => unreachable!(),
                    }
                    if previous == (settings.book_font_size_idx, settings.reading_theme) {
                        return Transition::None;
                    }
                    self.reader.change_reading_style(
                        settings.book_font_size_idx,
                        settings.reading_theme,
                        &mut self.launcher.ctx,
                    );
                    self.shared.settings.mark_dirty();
                    self.controls_save_pending = true;
                    self.launcher
                        .ctx
                        .mark_dirty(crate::apps::widgets::controls::region(
                            self.controls.panel_rect(),
                        ));
                }
                ControlAction::Contents
                | ControlAction::PreviousChapter
                | ControlAction::NextChapter => {
                    self.close_controls();
                    let id = match action {
                        ControlAction::Contents => crate::apps::reader::QA_TOC,
                        ControlAction::PreviousChapter => crate::apps::reader::QA_PREV_CHAPTER,
                        _ => crate::apps::reader::QA_NEXT_CHAPTER,
                    };
                    self.reader
                        .on_quick_trigger(id, &mut self.launcher.ctx, self.shared);
                }
                ControlAction::Bookmark => {
                    self.reader.toggle_page_bookmark();
                    self.close_controls();
                    self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
                }
                ControlAction::Invert => {
                    let settings = self.shared.settings.system_settings_mut();
                    settings.inverted = !settings.inverted;
                    self.shared.settings.mark_dirty();
                    self.controls_save_pending = true;
                    self.close_controls();
                    self.request_full_redraw();
                }
                ControlAction::Refresh => {
                    self.close_controls();
                    self.request_full_redraw();
                }
                ControlAction::Books | ControlAction::Settings => {
                    self.close_controls();
                    let target = match action {
                        ControlAction::Books => AppId::Files,
                        _ => AppId::Settings,
                    };
                    if self.active() != target {
                        return Transition::Push(target);
                    }
                }
                ControlAction::Sleep => {
                    self.controls.open = false;
                    self.sleep_requested = true;
                }
            },
        }
        Transition::None
    }

    #[cfg(feature = "picco")]
    fn close_book_options(&mut self) {
        self.book_options.close();
        self.launcher
            .ctx
            .mark_dirty(crate::apps::widgets::touch_ui::region(
                crate::apps::widgets::book_options::PANEL,
            ));
    }

    #[cfg(feature = "picco")]
    fn apply_book_result(
        &mut self,
        result: crate::apps::widgets::book_options::Result,
    ) -> Transition {
        use crate::apps::widgets::book_options::Result;
        match result {
            Result::None => return Transition::None,
            Result::Changed => {
                self.launcher
                    .ctx
                    .mark_dirty(crate::apps::widgets::touch_ui::region(
                        crate::apps::widgets::book_options::PANEL,
                    ));
                return Transition::None;
            }
            _ => {}
        }
        self.close_book_options();
        match result {
            Result::Open => self.files.on_event(
                ActionEvent::Press(Action::Select),
                &mut self.launcher.ctx,
                self.shared,
            ),
            Result::ClearCache => {
                self.reader.clear_opening_cover();
                self.files.clear_selected_cache();
                Transition::None
            }
            Result::Delete => {
                self.reader.clear_opening_cover();
                self.files.delete_selected();
                Transition::None
            }
            _ => Transition::None,
        }
    }

    fn handle_quick_menu(&mut self, event: ActionEvent) -> Transition {
        let action = match event {
            ActionEvent::Press(a) | ActionEvent::Repeat(a) => a,
            _ => return Transition::None,
        };

        let result = self.quick_menu.on_action(action);
        self.apply_quick_menu_result(result)
    }

    fn apply_quick_menu_result(&mut self, result: QuickMenuResult) -> Transition {
        match result {
            QuickMenuResult::Consumed => {
                if self.quick_menu.dirty {
                    self.launcher.ctx.mark_dirty(self.quick_menu.region());
                    self.quick_menu.dirty = false;
                }
                Transition::None
            }

            QuickMenuResult::Close => {
                let region = self.quick_menu.region();
                self.sync_quick_menu();
                self.launcher.ctx.mark_dirty(region);
                Transition::None
            }

            QuickMenuResult::RefreshScreen => {
                self.sync_quick_menu();
                self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
                Transition::None
            }

            QuickMenuResult::GoHome => {
                self.sync_quick_menu();
                Transition::Home
            }

            QuickMenuResult::AppTrigger(id) => {
                let active = self.launcher.active();
                let region = self.quick_menu.region();
                self.sync_quick_menu();

                with_app!(active, self, |app| {
                    app.on_quick_trigger(id, &mut self.launcher.ctx, self.shared);
                    app.save_state(self.shared);
                });

                self.launcher.ctx.mark_dirty(region);
                Transition::None
            }
        }
    }

    pub fn apply_transition(&mut self, transition: Transition, k: &mut KernelHandle<'_>) {
        #[cfg(feature = "picco")]
        if transition == Transition::Push(AppId::Files)
            && !self.launcher.contains(AppId::Files)
            && self.active() != AppId::Home
        {
            self.apply_transition(Transition::Home, k);
        }
        #[cfg(feature = "picco")]
        {
            if transition != Transition::None {
                self.back_pressed = false;
                if self.controls.open {
                    self.close_controls();
                }
                if self.book_options.open() {
                    self.close_book_options();
                }
            }
            self.save_controls(k);
        }
        if let Some(nav) = self.launcher.apply(transition) {
            log::info!("app: {:?} -> {:?}", nav.from, nav.to);

            if nav.from != AppId::Upload {
                with_app!(nav.from, self, |app| {
                    app.save_state(self.shared);
                    if nav.suspend {
                        app.on_suspend(self.shared);
                    } else {
                        app.on_exit(self.shared);
                    }
                });
            }

            if nav.from == AppId::Settings {
                let _ = self.shared.settings.save_if_dirty(k);
            }

            self.propagate_fonts();
            self.launcher.ctx.clear_loading();
            #[cfg(feature = "picco")]
            let stay_on_home = nav.from == AppId::Home
                && nav.to == AppId::Reader
                && self.home.take_cover_opening();
            #[cfg(feature = "picco")]
            {
                self.opening_from_home = false;
            }

            if nav.to != AppId::Upload {
                if nav.resume {
                    with_app!(nav.to, self, |app| {
                        app.on_resume(&mut self.launcher.ctx, self.shared, k)
                    });
                } else {
                    with_app!(nav.to, self, |app| {
                        app.on_enter(&mut self.launcher.ctx, self.shared, k)
                    });
                }
            }

            #[cfg(feature = "picco")]
            if stay_on_home && self.reader.opening_feedback_active() {
                self.opening_from_home = true;
                self.home_spinner = 0;
                let _ = self.launcher.ctx.take_redraw();
                self.launcher
                    .ctx
                    .mark_dirty(self.home.cover_opening_region());
                return;
            }

            self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
        }
    }

    pub async fn run_background(&mut self, k: &mut KernelHandle<'_>) {
        #[cfg(feature = "picco")]
        self.save_controls(k);
        let active = self.launcher.active();
        #[cfg(feature = "picco")]
        {
            if self.battery.update(k.battery()) && active == AppId::Home && !self.home.is_history()
            {
                self.launcher
                    .ctx
                    .mark_dirty(crate::apps::widgets::battery_status::REGION);
            }
            let tz = self.shared.settings.system_settings().tz_offset;
            if self.battery.update_clock(k.clock_utc(), tz)
                && active == AppId::Home
                && !self.home.is_history()
            {
                self.launcher
                    .ctx
                    .mark_dirty(crate::apps::widgets::battery_status::CLOCK_REGION);
            }
        }
        with_app!(active, self, |app| {
            app.background(&mut self.launcher.ctx, self.shared, k).await
        });

        #[cfg(feature = "picco")]
        if self.opening_from_home {
            if active != AppId::Reader || !self.reader.opening_feedback_active() {
                self.opening_from_home = false;
                self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
            } else if !matches!(self.launcher.ctx.take_redraw(), crate::apps::Redraw::None) {
                self.home_spinner = self.home_spinner.wrapping_add(1);
                self.launcher
                    .ctx
                    .mark_dirty(self.home.cover_opening_region());
            }
        }

        for &id in &[AppId::Home, AppId::Files, AppId::Reader, AppId::Settings] {
            if id != active {
                with_app!(id, self, |app| {
                    if app.has_background_when_suspended() {
                        app.background_suspended(self.shared, k);
                    }
                });
            }
        }

        // sync button configuration from settings (may have changed)
        self.sync_button_config();
    }

    #[cfg(feature = "picco")]
    fn save_controls(&mut self, k: &mut KernelHandle<'_>) {
        if self.controls_save_pending {
            self.controls_save_pending = !self.shared.settings.save_if_dirty(k);
        }
    }

    pub fn draw(&self, strip: &mut StripBuffer) {
        let inverted = self.shared.settings.system_settings().inverted;
        strip.set_inverted(inverted);
        #[cfg(feature = "picco")]
        strip.set_antialias(self.shared.settings.system_settings().anti_alias && !inverted);
        let active = self.launcher.active();
        #[cfg(feature = "picco")]
        let cover_opening = active == AppId::Reader
            && self.opening_from_home
            && self.reader.opening_feedback_active();
        #[cfg(feature = "picco")]
        if cover_opening {
            self.home.draw_opening(strip, self.home_spinner);
        } else {
            with_app_ref!(active, self, |app| app.draw(strip));
        }
        #[cfg(feature = "x4")]
        with_app_ref!(active, self, |app| app.draw(strip));

        // loading indicator: after app content, before overlays
        #[cfg(feature = "picco")]
        let opening_book = active == AppId::Reader && self.reader.opening_feedback_active();
        #[cfg(feature = "x4")]
        let opening_book = false;
        if self.launcher.ctx.loading_active() && !opening_book {
            let region = self.launcher.ctx.loading_region();
            if region.intersects(strip.logical_window()) {
                #[cfg(feature = "picco")]
                {
                    let box_w = region.w.min(300).max(168);
                    let box_h = 44u16.min(region.h);
                    let pill = Region::new(
                        region.x + region.w.saturating_sub(box_w) / 2,
                        region.y + region.h.saturating_sub(box_h) / 2,
                        box_w,
                        box_h,
                    );
                    let frame = self.launcher.ctx.loading_pct() / 12;
                    crate::apps::widgets::touch_ui::loading_box(
                        strip,
                        pill,
                        self.launcher.ctx.loading_msg(),
                        frame,
                    );
                }
                #[cfg(feature = "x4")]
                crate::ui::draw_loading_indicator(
                    strip,
                    region,
                    self.launcher.ctx.loading_msg(),
                    self.launcher.ctx.loading_pct(),
                );
            }
        }

        if self.quick_menu.open {
            self.quick_menu.draw(strip);
        }

        #[cfg(feature = "x4")]
        self.bumps.draw(strip);
        #[cfg(feature = "picco")]
        {
            if (active == AppId::Home && !self.home.is_history()) || cover_opening {
                self.battery.draw(strip);
            }
            if self.back_pressed {
                crate::apps::widgets::touch_ui::button(
                    strip,
                    Region::new(8, 16, 44, 44),
                    "<",
                    fonts::body_font(2),
                    true,
                );
            }
            self.book_options.draw(strip, self.files.selected_title());
            self.controls
                .draw(strip, self.shared.settings.system_settings());
        }
        if inverted {
            strip.invert();
        }
    }

    pub fn propagate_fonts(&mut self) {
        let ss = self.shared.settings.system_settings();
        let ui_idx = ss.ui_font_size_idx;
        let book_idx = ss.book_font_size_idx;
        let theme_idx = ss.reading_theme;

        self.home.set_ui_font_size(ui_idx);
        self.files.set_ui_font_size(ui_idx);
        self.settings.set_ui_font_size(ui_idx);
        self.reader.set_preferred_style(book_idx, theme_idx);

        let chrome = fonts::chrome_font();
        self.reader.set_chrome_font(chrome);
        self.quick_menu.set_chrome_font(chrome);
        #[cfg(feature = "x4")]
        self.bumps.set_chrome_font(chrome);
        #[cfg(feature = "picco")]
        self.reader.set_ui_font_size(ui_idx);
    }

    fn sync_quick_menu(&mut self) {
        let active = self.launcher.active();

        for id in 0..MAX_APP_ACTIONS as u8 {
            if let Some(value) = self.quick_menu.app_cycle_value(id) {
                with_app!(active, self, |app| {
                    app.on_quick_cycle_update(id, value, &mut self.launcher.ctx, self.shared);
                });
            }
        }

        let pending = with_app!(active, self, |app| app.pending_setting());
        if let Some(setting) = pending {
            match setting {
                PendingSetting::BookFontSize(idx) => {
                    let ss = self.shared.settings.system_settings_mut();
                    if ss.book_font_size_idx != idx {
                        ss.book_font_size_idx = idx;
                        self.shared.settings.mark_dirty();
                    }
                }
            }
        }
    }

    #[inline]
    pub fn sleep_timeout(&self) -> u16 {
        self.shared.settings.system_settings().sleep_timeout
    }

    #[inline]
    pub fn ghost_clear_every(&self) -> u32 {
        self.shared.settings.system_settings().ghost_clear_every as u32
    }
}

impl AppLayer for AppManager {
    type Id = AppId;

    #[inline]
    fn active(&self) -> AppId {
        self.launcher.active()
    }

    fn dispatch_event(&mut self, event: Event) -> Transition {
        AppManager::dispatch_event(self, event)
    }

    fn apply_transition(&mut self, t: Transition, k: &mut KernelHandle<'_>) {
        AppManager::apply_transition(self, t, k);
    }

    async fn run_background(&mut self, k: &mut KernelHandle<'_>) {
        AppManager::run_background(self, k).await;
    }

    fn draw(&self, strip: &mut StripBuffer) {
        AppManager::draw(self, strip);
    }

    #[inline]
    fn has_redraw(&self) -> bool {
        self.launcher.ctx.has_redraw()
    }

    #[inline]
    fn take_redraw(&mut self) -> Redraw {
        self.launcher.ctx.take_redraw()
    }

    #[inline]
    fn request_full_redraw(&mut self) {
        self.launcher.ctx.request_full_redraw();
    }

    #[inline]
    fn ctx_mut(&mut self) -> &mut AppContext {
        &mut self.launcher.ctx
    }

    fn sleep_timeout(&self) -> u16 {
        AppManager::sleep_timeout(self)
    }

    fn ghost_clear_every(&self) -> u32 {
        AppManager::ghost_clear_every(self)
    }

    fn load_eager_settings(&mut self, k: &mut KernelHandle<'_>) {
        AppManager::load_eager_settings(self, k);
    }

    fn load_initial_state(&mut self, k: &mut KernelHandle<'_>) {
        AppManager::load_home_recent(self, k);
    }

    fn enter_initial(&mut self, k: &mut KernelHandle<'_>) {
        AppManager::enter_initial(self, k);
    }

    fn housekeeping(&mut self, k: &mut KernelHandle<'_>) {
        self.shared.housekeeping(k);
    }

    fn prepare_sleep(&mut self, k: &mut KernelHandle<'_>) {
        self.shared.prepare_sleep(k);
    }

    fn save_resume_data(&self, out: &mut [u8]) -> Option<usize> {
        AppManager::save_resume_data(self, out)
    }

    fn restore_resume_data(&mut self, data: &[u8], k: &mut KernelHandle<'_>) -> bool {
        AppManager::restore_resume_data(self, data, k)
    }

    fn needs_special_mode(&self) -> bool {
        #[cfg(feature = "picco")]
        if self.settings.has_wifi_sync_request() {
            return true;
        }
        self.launcher.active() == AppId::Upload
    }

    async fn run_special_mode(
        &mut self,
        epd: &mut Epd,
        strip: &mut StripBuffer,
        delay: &mut Delay,
        sd: &SdStorage,
    ) -> Transition {
        // Safety: WIFI is not owned by any other driver.  Upload mode
        // runs in isolation (the scheduler exits the main dispatch loop
        // first) and tears down the radio stack before returning.  The
        // peripheral is not accessed again until the next upload session.
        let wifi = unsafe { esp_hal::peripherals::WIFI::steal() };

        #[cfg(feature = "picco")]
        if self.settings.take_wifi_sync_request() {
            let exit = crate::apps::upload::run_ntp_sync(
                epd,
                strip,
                delay,
                wifi,
                self.shared.settings.wifi_config(),
                self.shared.settings.system_settings().ui_font_size_idx,
            )
            .await;
            return match exit {
                crate::apps::upload::UploadExit::Sleep => {
                    self.sleep_requested = true;
                    Transition::None
                }
                crate::apps::upload::UploadExit::Home => Transition::Home,
                crate::apps::upload::UploadExit::Back => Transition::None,
            };
        }

        #[cfg(feature = "picco")]
        strip.set_antialias(self.shared.settings.system_settings().anti_alias);
        let transition = crate::apps::upload::run_upload_mode(
            wifi,
            epd,
            strip,
            delay,
            sd,
            self.shared.settings.system_settings().ui_font_size_idx,
            #[cfg(feature = "x4")]
            &*self.bumps,
            self.shared.settings.wifi_config(),
        )
        .await;

        self.shared.library.invalidate();
        #[cfg(feature = "picco")]
        self.reader.clear_opening_cover();
        match transition {
            crate::apps::upload::UploadExit::Back => Transition::Pop,
            #[cfg(feature = "picco")]
            crate::apps::upload::UploadExit::Home => Transition::Home,
            crate::apps::upload::UploadExit::Sleep => {
                self.sleep_requested = true;
                Transition::Pop
            }
        }
    }

    fn suppress_deferred_input(&self) -> bool {
        #[cfg(feature = "picco")]
        if self.controls.open || self.book_options.open() {
            return true;
        }
        self.quick_menu.open
    }

    fn take_sleep_request(&mut self) -> bool {
        core::mem::take(&mut self.sleep_requested)
    }
}
