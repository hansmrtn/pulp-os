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

use crate::apps::widgets::quick_menu::{MAX_APP_ACTIONS, QuickMenuResult};
use crate::apps::widgets::{ButtonFeedback, QuickMenu};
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
    pub bumps: &'static mut ButtonFeedback,

    pub mapper: ButtonMapper,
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
        bumps: &'static mut ButtonFeedback,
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
            bumps,
            mapper,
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
    }

    // sync button mapper and label widget from settings
    pub fn sync_button_config(&mut self) {
        let swap = self.shared.settings.system_settings().swap_buttons;
        self.mapper.set_swap(swap);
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
        let event = self.mapper.map_event(hw_event);

        if self.quick_menu.open {
            return self.handle_quick_menu(event);
        }

        if matches!(event, ActionEvent::Press(Action::Menu)) {
            let active = self.launcher.active();
            let actions: &[_] = with_app!(active, self, |app| app.quick_actions());
            self.quick_menu.show(actions);
            self.launcher.ctx.mark_dirty(self.quick_menu.region());
            return Transition::None;
        }

        let active = self.launcher.active();
        with_app!(active, self, |app| {
            app.on_event(event, &mut self.launcher.ctx, self.shared)
        })
    }

    fn handle_quick_menu(&mut self, event: ActionEvent) -> Transition {
        let action = match event {
            ActionEvent::Press(a) | ActionEvent::Repeat(a) => a,
            _ => return Transition::None,
        };

        let result = self.quick_menu.on_action(action);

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

            if nav.resume {
                self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
            } else {
                self.launcher.ctx.mark_dirty(Self::SCREEN_REGION);
            }
        }
    }

    pub async fn run_background(&mut self, k: &mut KernelHandle<'_>) {
        let active = self.launcher.active();
        with_app!(active, self, |app| {
            app.background(&mut self.launcher.ctx, self.shared, k).await
        });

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

    pub fn draw(&self, strip: &mut StripBuffer) {
        let active = self.launcher.active();
        with_app_ref!(active, self, |app| app.draw(strip));

        // loading indicator: after app content, before overlays
        if self.launcher.ctx.loading_active() {
            let region = self.launcher.ctx.loading_region();
            if region.intersects(strip.logical_window()) {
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

        self.bumps.draw(strip);
    }

    pub fn propagate_fonts(&mut self) {
        let ss = self.shared.settings.system_settings();
        let ui_idx = ss.ui_font_size_idx;
        let book_idx = ss.book_font_size_idx;
        let theme_idx = ss.reading_theme;

        self.home.set_ui_font_size(ui_idx);
        self.files.set_ui_font_size(ui_idx);
        self.settings.set_ui_font_size(ui_idx);
        self.reader.set_book_font_size(book_idx);
        self.reader.set_reading_theme(theme_idx);

        let chrome = fonts::chrome_font();
        self.reader.set_chrome_font(chrome);
        self.quick_menu.set_chrome_font(chrome);
        self.bumps.set_chrome_font(chrome);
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
        self.launcher.active() == AppId::Upload
    }

    async fn run_special_mode(
        &mut self,
        epd: &mut Epd,
        strip: &mut StripBuffer,
        delay: &mut Delay,
        sd: &SdStorage,
    ) {
        // Safety: WIFI is not owned by any other driver.  Upload mode
        // runs in isolation (the scheduler exits the main dispatch loop
        // first) and tears down the radio stack before returning.  The
        // peripheral is not accessed again until the next upload session.
        let wifi = unsafe { esp_hal::peripherals::WIFI::steal() };

        crate::apps::upload::run_upload_mode(
            wifi,
            epd,
            strip,
            delay,
            sd,
            self.shared.settings.system_settings().ui_font_size_idx,
            &*self.bumps,
            self.shared.settings.wifi_config(),
        )
        .await;

        self.shared.library.invalidate();
    }

    fn suppress_deferred_input(&self) -> bool {
        self.quick_menu.open
    }
}
