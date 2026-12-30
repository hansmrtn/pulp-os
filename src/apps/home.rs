// launcher screen: menu, bookmarks browser

use core::fmt::Write as _;

use crate::apps::{App, AppContext, AppId, RECENT_FILE, Transition};
use crate::board::action::{Action, ActionEvent};
use crate::board::{SCREEN_H, SCREEN_W};
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::kernel::KernelHandle;
use crate::state::AppServices;
use crate::ui::{Alignment, CONTENT_TOP, Region};

const MAX_ITEMS: usize = 4;

const CONTENT_REGION: Region = Region::new(0, CONTENT_TOP, SCREEN_W, SCREEN_H - CONTENT_TOP);

fn compute_item_regions(body_line_h: u16, recent: bool) -> [Region; MAX_ITEMS] {
    let row_h = (body_line_h.saturating_add(16).max(52) + 7) & !7;
    let gap = 8;
    let stride = row_h + gap;
    let top_y = (CONTENT_TOP + 40) & !7;
    let bottom = crate::board::caps::SAFE_BOTTOM & !7;
    let avail = bottom.saturating_sub(top_y);
    let menu_h = row_h * 3 + gap * 2;
    if recent {
        let section_gap = 16;
        let max_cont = avail.saturating_sub(menu_h + section_gap);
        let cont_h = ((crate::board::caps::HOME_COVER_H + 36 + 7) & !7).min(max_cont) & !7;
        let total_h = cont_h + section_gap + menu_h;
        let start_y = (top_y + avail.saturating_sub(total_h) / 2) & !7;
        let next_y = (start_y + cont_h + section_gap) & !7;
        [
            Region::new(32, start_y, 416, cont_h),
            Region::new(56, next_y, 368, row_h),
            Region::new(56, next_y + stride, 368, row_h),
            Region::new(56, next_y + stride * 2, 368, row_h),
        ]
    } else {
        let y0 = (top_y + avail.saturating_sub(menu_h) / 2) & !7;
        [
            Region::new(56, y0, 368, row_h),
            Region::new(56, y0 + stride, 368, row_h),
            Region::new(56, y0 + stride * 2, 368, row_h),
            Region::new(0, 0, 0, 0),
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum HomeState {
    Menu,
    ShowBookmarks,
}

enum MenuAction {
    Continue,
    Push(AppId),
    OpenBookmarks,
}

const MAX_SAVED_MARKS: usize = 32;

#[derive(Clone, Copy)]
struct SavedMark {
    filename: [u8; 32],
    name_len: u8,
    title: [u8; 64],
    title_len: u8,
    chapter: u16,
    byte_offset: u32,
    snippet: [u8; 40],
    snippet_len: u8,
    is_epub: bool,
}

impl SavedMark {
    const EMPTY: Self = Self {
        filename: [0; 32],
        name_len: 0,
        title: [0; 64],
        title_len: 0,
        chapter: 0,
        byte_offset: 0,
        snippet: [0; 40],
        snippet_len: 0,
        is_epub: false,
    };

    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len as usize]).unwrap_or("")
    }

    fn snippet_str(&self) -> &str {
        core::str::from_utf8(&self.snippet[..self.snippet_len as usize]).unwrap_or("")
    }
}

pub struct HomeApp {
    state: HomeState,
    selected: usize,
    ui_fonts: fonts::UiFonts,
    item_regions: [Region; MAX_ITEMS],
    item_count: usize,

    recent_book: [u8; 32],
    recent_book_len: usize,
    needs_load_recent: bool,

    saved_marks: [SavedMark; MAX_SAVED_MARKS],
    bm_count: usize,
    bm_selected: usize,
    bm_scroll: usize,
    needs_load_bookmarks: bool,
    recent_title: [u8; 96],
    recent_title_len: usize,
    recent_cover: Option<crate::apps::covers::CoverImage>,
    needs_load_cover: bool,
    #[cfg(feature = "picco")]
    cover_opening: bool,
    ui_font_idx: u8,
    focused: bool,
    pressed: Option<usize>,
}

impl Default for HomeApp {
    fn default() -> Self {
        Self::new()
    }
}

impl HomeApp {
    fn menu_region(&self) -> Region {
        let title_top = CONTENT_TOP + 8;
        let last = self.item_regions[self.item_count.saturating_sub(1)];
        let bottom = last.y + last.h;
        Region::new(0, title_top, SCREEN_W, bottom - title_top)
    }

    pub fn new() -> Self {
        let uf = fonts::UiFonts::for_size(0);
        Self {
            state: HomeState::Menu,
            selected: 0,
            ui_fonts: uf,
            item_regions: compute_item_regions(uf.body.line_height, false),
            item_count: 3, // updated after load; may include Continue
            recent_book: [0u8; 32],
            recent_book_len: 0,
            needs_load_recent: false,
            saved_marks: [SavedMark::EMPTY; MAX_SAVED_MARKS],
            bm_count: 0,
            bm_selected: 0,
            bm_scroll: 0,
            needs_load_bookmarks: false,
            recent_title: [0; 96],
            recent_title_len: 0,
            recent_cover: None,
            needs_load_cover: false,
            #[cfg(feature = "picco")]
            cover_opening: false,
            ui_font_idx: 0,
            focused: cfg!(feature = "x4"),
            pressed: None,
        }
    }

    pub fn set_ui_font_size(&mut self, idx: u8) {
        self.ui_fonts = fonts::UiFonts::for_size(idx);
        self.item_regions = compute_item_regions(self.ui_fonts.body.line_height, self.has_recent());
        self.ui_font_idx = idx;
    }

    // Session state accessors for RTC persistence
    #[inline]
    pub fn state_id(&self) -> u8 {
        match self.state {
            HomeState::Menu => 0,
            HomeState::ShowBookmarks => 1,
        }
    }

    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[inline]
    pub fn bm_selected(&self) -> usize {
        self.bm_selected
    }

    #[inline]
    pub fn bm_scroll(&self) -> usize {
        self.bm_scroll
    }

    // restore home state from RTC session data
    pub fn restore_state(
        &mut self,
        state_id: u8,
        selected: usize,
        bm_selected: usize,
        bm_scroll: usize,
    ) {
        self.state = match state_id {
            1 => HomeState::ShowBookmarks,
            _ => HomeState::Menu,
        };
        self.selected = selected;
        self.bm_selected = bm_selected;
        self.bm_scroll = bm_scroll;
        if self.state == HomeState::ShowBookmarks {
            self.needs_load_bookmarks = true;
        }
        log::info!(
            "home: restore_state state={:?} selected={}",
            self.state,
            selected
        );
    }

    pub fn load_recent(&mut self, k: &mut KernelHandle<'_>) {
        let mut buf = [0u8; 32];
        match k.read_app_data_start(RECENT_FILE, &mut buf) {
            Ok((_, n)) if n > 0 => {
                let n = n.min(32);
                if self.recent_book[..self.recent_book_len] != buf[..n] {
                    self.recent_title_len = 0;
                    self.recent_cover = None;
                    self.needs_load_cover = true;
                }
                self.recent_book[..n].copy_from_slice(&buf[..n]);
                self.recent_book_len = n;
            }
            _ => {
                self.recent_book_len = 0;
                self.recent_title_len = 0;
                self.recent_cover = None;
                self.needs_load_cover = false;
            }
        }
        self.rebuild_item_count();
        self.needs_load_recent = false;
    }

    fn load_recent_cached(&mut self, shared: &mut AppServices, k: &mut KernelHandle<'_>) {
        self.load_recent(k);
        self.recent_title_len = 0;
        if !self.has_recent() {
            return;
        }
        let _ = shared.library.ensure_loaded(k);
        if let Some((title, len)) = shared
            .library
            .find_title(&self.recent_book[..self.recent_book_len])
        {
            let n = (len as usize).min(self.recent_title.len());
            self.recent_title[..n].copy_from_slice(&title[..n]);
            self.recent_title_len = n;
        }
        if self.recent_cover.is_none()
            && let Ok(name) = core::str::from_utf8(&self.recent_book[..self.recent_book_len])
            && let Ok(size) = k.file_size(name)
        {
            let hash = smol_epub::cache::fnv1a(name.as_bytes());
            match shared.covers.get_hero(hash, size) {
                crate::state::cover_cache::CoverLookup::Hit(bmp) => {
                    self.recent_cover = Some(crate::apps::covers::CoverImage::from_cached(bmp));
                    self.needs_load_cover = false;
                }
                crate::state::cover_cache::CoverLookup::NoCover => {
                    self.recent_cover = None;
                    self.needs_load_cover = false;
                }
                crate::state::cover_cache::CoverLookup::Miss => {
                    match crate::apps::covers::load_cached(k, name, size) {
                        crate::apps::covers::CoverCache::Hit(img) => {
                            shared.covers.put_hero(hash, size, Some(img.to_cached()));
                            self.recent_cover = Some(img);
                            self.needs_load_cover = false;
                        }
                        crate::apps::covers::CoverCache::NoCover => {
                            shared.covers.put_hero(hash, size, None);
                            self.recent_cover = None;
                            self.needs_load_cover = false;
                        }
                        crate::apps::covers::CoverCache::Missing => {
                            self.recent_cover = None;
                            self.needs_load_cover = true;
                        }
                    }
                }
            }
        }
    }

    fn rebuild_item_count(&mut self) {
        self.item_count = if self.recent_book_len > 0 { 4 } else { 3 };
        if self.selected >= self.item_count {
            self.selected = 0;
        }
        self.item_regions = compute_item_regions(self.ui_fonts.body.line_height, self.has_recent());
    }

    fn has_recent(&self) -> bool {
        self.recent_book_len > 0
    }

    fn item_label(&self, idx: usize) -> &str {
        if self.has_recent() {
            match idx {
                0 => "Continue",
                1 => "Books",
                2 => "Bookmarks",
                _ => "Settings",
            }
        } else {
            match idx {
                0 => "Books",
                1 => "Bookmarks",
                _ => "Settings",
            }
        }
    }

    fn item_action(&self, idx: usize) -> MenuAction {
        if self.has_recent() {
            match idx {
                0 => MenuAction::Continue,
                1 => MenuAction::Push(AppId::Files),
                2 => MenuAction::OpenBookmarks,
                _ => MenuAction::Push(AppId::Settings),
            }
        } else {
            match idx {
                0 => MenuAction::Push(AppId::Files),
                1 => MenuAction::OpenBookmarks,
                _ => MenuAction::Push(AppId::Settings),
            }
        }
    }

    fn focus_region(&self, idx: usize) -> Region {
        if idx == 0
            && self.has_recent()
            && let Some(cover) = &self.recent_cover
        {
            let cr = self.hero_cover_rect(cover);
            let ty = (cr.y + cr.h + 8) & !7;
            return Region::new(32, ty, 416, 40);
        }
        self.item_regions[idx]
    }

    fn move_selection(&mut self, delta: isize, ctx: &mut AppContext) {
        let count = self.item_count;
        if count == 0 {
            return;
        }
        let new = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
        if new != self.selected {
            ctx.mark_dirty(self.focus_region(self.selected));
            self.selected = new;
            ctx.mark_dirty(self.focus_region(self.selected));
        }
    }

    fn bm_list_y(&self) -> u16 {
        crate::apps::widgets::touch_layout::LIST_TOP
    }

    fn bm_visible_lines(&self) -> usize {
        let avail = crate::board::caps::LIST_BOTTOM.saturating_sub(self.bm_list_y());
        ((avail / self.bm_row_height().max(1)) as usize).clamp(1, MAX_SAVED_MARKS)
    }

    fn bm_row_region(&self, i: usize) -> Region {
        crate::apps::widgets::touch_ui::region(crate::apps::widgets::touch_layout::list_row(
            i,
            self.bm_row_height(),
        ))
    }

    fn bm_list_region(&self) -> Region {
        let vis = self.bm_visible_lines();
        Region::new(16, self.bm_list_y(), 448, self.bm_row_height() * vis as u16)
    }

    fn bm_status_region(&self) -> Region {
        Region::new(
            328,
            crate::apps::widgets::touch_layout::HEADER_Y,
            128,
            crate::apps::widgets::touch_layout::HEADER_H,
        )
    }

    fn bm_row_height(&self) -> u16 {
        crate::apps::widgets::touch_layout::row_height(self.ui_fonts.body.line_height)
    }

    pub fn is_history(&self) -> bool {
        self.state == HomeState::ShowBookmarks
    }

    #[cfg(feature = "picco")]
    pub fn take_cover_opening(&mut self) -> bool {
        core::mem::take(&mut self.cover_opening)
    }

    #[cfg(feature = "picco")]
    pub fn cover_opening_region(&self) -> Region {
        self.item_regions[0]
    }

    fn hero_cover_rect(&self, cover: &crate::apps::covers::CoverImage) -> Region {
        let rect = self.item_regions[0];
        let total_h = cover.height.saturating_add(36);
        let top = rect.y + rect.h.saturating_sub(total_h) / 2;
        let x = rect.x + rect.w.saturating_sub(cover.width) / 2;
        Region::new(x, top, cover.width, cover.height)
    }

    #[cfg(feature = "picco")]
    pub fn draw_opening(&self, strip: &mut StripBuffer, spinner: u8) {
        use crate::apps::widgets::touch_ui;
        use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

        self.draw_menu(strip);
        let cover_rect = if let Some(cover) = &self.recent_cover {
            self.hero_cover_rect(cover)
        } else {
            self.item_regions[0]
        };
        if !cover_rect.intersects(strip.logical_window()) {
            return;
        }
        let _ = cover_rect
            .to_rect()
            .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
            .draw(strip);

        let pill_w = cover_rect.w.saturating_sub(16).clamp(144, 168);
        let pill_h = 38u16;
        let pill = Region::new(
            cover_rect.x + cover_rect.w.saturating_sub(pill_w) / 2,
            cover_rect.y + cover_rect.h.saturating_sub(pill_h) / 2,
            pill_w,
            pill_h,
        );
        touch_ui::loading_box(strip, pill, "opening...", spinner);
    }

    #[cfg(feature = "picco")]
    pub fn browse_history(&mut self, forward: bool, ctx: &mut AppContext) {
        if !self.is_history() {
            return;
        }
        let visible = self.bm_visible_lines();
        let next = if forward {
            if self.bm_scroll + visible >= self.bm_count {
                return;
            }
            self.bm_scroll + visible
        } else {
            self.bm_scroll.saturating_sub(visible)
        };
        if next != self.bm_scroll {
            self.bm_scroll = next;
            self.bm_selected = next;
            self.focused = false;
            ctx.mark_dirty(CONTENT_REGION);
        }
    }

    fn mark_bm_selection_change(
        &self,
        ctx: &mut AppContext,
        old_selected: usize,
        old_scroll: usize,
    ) {
        if self.bm_scroll != old_scroll {
            ctx.mark_dirty(self.bm_list_region());
        } else {
            ctx.mark_dirty(self.bm_row_region(old_selected - old_scroll));
            ctx.mark_dirty(self.bm_row_region(self.bm_selected - self.bm_scroll));
        }
        ctx.mark_dirty(self.bm_status_region());
    }
}

impl App<AppId> for HomeApp {
    fn on_enter(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        self.load_recent_cached(shared, k);
        ctx.clear_message();
        self.state = HomeState::Menu;
        self.selected = 0;
        self.focused = cfg!(feature = "x4");
        self.pressed = None;
        self.needs_load_recent = false;
        ctx.mark_dirty(CONTENT_REGION);
    }

    fn on_resume(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        self.load_recent_cached(shared, k);
        self.state = HomeState::Menu;
        self.selected = 0;
        self.needs_load_recent = false;
        self.focused = cfg!(feature = "x4");
        self.pressed = None;
        ctx.mark_dirty(CONTENT_REGION);
    }

    fn on_exit(&mut self, _shared: &mut AppServices) {
        self.pressed = None;
        #[cfg(feature = "x4")]
        {
            self.recent_cover = None;
        }
    }

    async fn background(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        if self.needs_load_recent {
            let old_count = self.item_count;
            let old_title_len = self.recent_title_len;
            let mut old_title = [0u8; 96];
            old_title[..old_title_len].copy_from_slice(&self.recent_title[..old_title_len]);
            let had_cover = self.recent_cover.is_some();

            self.load_recent_cached(shared, k);
            let changed = self.item_count != old_count
                || self.recent_title_len != old_title_len
                || self.recent_title[..self.recent_title_len] != old_title[..old_title_len]
                || self.recent_cover.is_some() != had_cover;
            if changed && self.state == HomeState::Menu {
                ctx.mark_dirty(self.menu_region());
            }
        }

        if self.needs_load_cover && self.has_recent() && !k.display_busy() {
            self.needs_load_cover = false;
            if let Ok(name) = core::str::from_utf8(&self.recent_book[..self.recent_book_len])
                && let Ok(size) = k.file_size(name)
            {
                let hash = smol_epub::cache::fnv1a(name.as_bytes());
                let extracted = crate::apps::covers::extract_and_cache(k, name, size);
                if let Some(ref img) = extracted {
                    shared.covers.put_hero(hash, size, Some(img.to_cached()));
                } else if matches!(
                    crate::apps::covers::load_cached(k, name, size),
                    crate::apps::covers::CoverCache::NoCover
                ) {
                    shared.covers.put_hero(hash, size, None);
                }
                self.recent_cover = extracted;
                if self.recent_cover.is_some() && self.state == HomeState::Menu {
                    ctx.mark_dirty(self.item_regions[0]);
                }
            }
        }

        if self.needs_load_bookmarks {
            let _ = shared.library.ensure_loaded(k);
            let mut total = 0usize;
            let mut book_marks = crate::apps::reader::marks::BookMarks::new();
            for i in 0..shared.library.len() {
                if total >= MAX_SAVED_MARKS {
                    break;
                }
                let Some(entry) = shared.library.entry(i) else {
                    continue;
                };
                let fname = &entry.name[..entry.name_len as usize];
                let dir = smol_epub::cache::dir_name_for_hash(smol_epub::cache::fnv1a(fname));
                book_marks.load(k, smol_epub::cache::dir_name_str(&dir));
                if book_marks.is_empty() {
                    continue;
                }
                let title_bytes = entry.display_name().as_bytes();
                let is_epub = crate::state::library::is_epub_name(fname);
                for j in 0..book_marks.len() {
                    if total >= MAX_SAVED_MARKS {
                        break;
                    }
                    if let Some(m) = book_marks.get(j) {
                        let mut sm = SavedMark::EMPTY;
                        let nl = fname.len().min(sm.filename.len());
                        sm.filename[..nl].copy_from_slice(&fname[..nl]);
                        sm.name_len = nl as u8;
                        let tl = title_bytes.len().min(sm.title.len());
                        sm.title[..tl].copy_from_slice(&title_bytes[..tl]);
                        sm.title_len = tl as u8;
                        sm.chapter = m.chapter;
                        sm.byte_offset = m.byte_offset;
                        sm.snippet = m.snippet;
                        sm.snippet_len = m.snippet_len;
                        sm.is_epub = is_epub;
                        self.saved_marks[total] = sm;
                        total += 1;
                    }
                }
            }
            self.bm_count = total;
            if self.bm_selected >= self.bm_count {
                self.bm_selected = 0;
                self.bm_scroll = 0;
            }
            self.needs_load_bookmarks = false;
            if self.state == HomeState::ShowBookmarks {
                ctx.mark_dirty(self.bm_list_region());
                ctx.mark_dirty(self.bm_status_region());
            }
        }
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
        match self.state {
            HomeState::Menu => self.on_event_menu(event, ctx),
            HomeState::ShowBookmarks => self.on_event_bookmarks(event, ctx, shared),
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
        match self.state {
            HomeState::Menu => {
                for i in 0..self.item_count {
                    if self.item_regions[i].contains(point) {
                        self.selected = i;
                        return self.on_event(ActionEvent::Press(Action::Select), ctx, shared);
                    }
                }
            }
            HomeState::ShowBookmarks => {
                for i in 0..self
                    .bm_visible_lines()
                    .min(self.bm_count.saturating_sub(self.bm_scroll))
                {
                    if self.bm_row_region(i).contains(point) {
                        self.bm_selected = self.bm_scroll + i;
                        return self.on_event(ActionEvent::Press(Action::Select), ctx, shared);
                    }
                }
            }
        }
        Transition::None
    }

    #[cfg(feature = "picco")]
    fn on_touch_press(&mut self, x: u16, y: u16, ctx: &mut AppContext) {
        let point = Region::new(x, y, 1, 1);
        let next = match self.state {
            HomeState::Menu => (0..self.item_count).find(|&i| self.item_regions[i].contains(point)),
            HomeState::ShowBookmarks => (0..self
                .bm_visible_lines()
                .min(self.bm_count.saturating_sub(self.bm_scroll)))
                .find(|&i| self.bm_row_region(i).contains(point)),
        };
        if next != self.pressed {
            self.clear_touch_press(ctx);
            if let Some(idx) = next {
                self.pressed = Some(idx);
                let rect = match self.state {
                    HomeState::Menu => self.item_regions[idx],
                    HomeState::ShowBookmarks => self.bm_row_region(idx),
                };
                ctx.mark_dirty(rect);
            }
        }
    }

    #[cfg(feature = "picco")]
    fn clear_touch_press(&mut self, ctx: &mut AppContext) {
        if let Some(old) = self.pressed.take() {
            let rect = match self.state {
                HomeState::Menu if old < self.item_count => self.item_regions[old],
                HomeState::ShowBookmarks => self.bm_row_region(old),
                _ => return,
            };
            ctx.mark_dirty(rect);
        }
    }

    fn draw(&self, strip: &mut StripBuffer) {
        match self.state {
            HomeState::Menu => self.draw_menu(strip),
            HomeState::ShowBookmarks => self.draw_bookmarks(strip),
        }
    }

    fn has_background_work(&self) -> bool {
        self.needs_load_recent
            || (self.needs_load_cover && self.has_recent())
            || self.needs_load_bookmarks
    }
}

impl HomeApp {
    fn on_event_menu(&mut self, event: ActionEvent, ctx: &mut AppContext) -> Transition {
        match event {
            ActionEvent::Press(Action::Next) => {
                self.move_selection(1, ctx);
                Transition::None
            }
            ActionEvent::Press(Action::Prev) => {
                self.move_selection(-1, ctx);
                Transition::None
            }
            ActionEvent::Press(Action::Select) => match self.item_action(self.selected) {
                MenuAction::Continue => {
                    if self.has_recent() {
                        ctx.set_message(&self.recent_book[..self.recent_book_len]);
                        #[cfg(feature = "picco")]
                        {
                            self.cover_opening = self.recent_cover.is_some();
                        }
                    }
                    Transition::Push(AppId::Reader)
                }
                MenuAction::Push(app) => Transition::Push(app),
                MenuAction::OpenBookmarks => {
                    self.bm_selected = 0;
                    self.bm_scroll = 0;
                    self.needs_load_bookmarks = true;
                    self.state = HomeState::ShowBookmarks;
                    ctx.mark_dirty(CONTENT_REGION);
                    Transition::None
                }
            },
            _ => Transition::None,
        }
    }

    fn on_event_bookmarks(
        &mut self,
        event: ActionEvent,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition {
        match event {
            ActionEvent::Press(Action::Back) | ActionEvent::LongPress(Action::Back) => {
                self.state = HomeState::Menu;
                ctx.mark_dirty(CONTENT_REGION);
                Transition::None
            }

            ActionEvent::Press(Action::Next) | ActionEvent::Repeat(Action::Next) => {
                if self.bm_count > 0 {
                    let old_selected = self.bm_selected;
                    let old_scroll = self.bm_scroll;
                    let vis = self.bm_visible_lines();
                    if self.bm_selected + 1 < self.bm_count {
                        self.bm_selected += 1;
                        if self.bm_selected >= self.bm_scroll + vis {
                            self.bm_scroll = self.bm_selected + 1 - vis;
                        }
                        self.mark_bm_selection_change(ctx, old_selected, old_scroll);
                    } else {
                        self.bm_selected = 0;
                        self.bm_scroll = 0;
                        ctx.mark_dirty(self.bm_list_region());
                        ctx.mark_dirty(self.bm_status_region());
                    }
                }
                Transition::None
            }

            ActionEvent::Press(Action::Prev) | ActionEvent::Repeat(Action::Prev) => {
                if self.bm_count > 0 {
                    let old_selected = self.bm_selected;
                    let old_scroll = self.bm_scroll;
                    let vis = self.bm_visible_lines();
                    if self.bm_selected > 0 {
                        self.bm_selected -= 1;
                        if self.bm_selected < self.bm_scroll {
                            self.bm_scroll = self.bm_selected;
                        }
                        self.mark_bm_selection_change(ctx, old_selected, old_scroll);
                    } else {
                        self.bm_selected = self.bm_count - 1;
                        if self.bm_selected >= vis {
                            self.bm_scroll = self.bm_selected + 1 - vis;
                        }
                        ctx.mark_dirty(self.bm_list_region());
                        ctx.mark_dirty(self.bm_status_region());
                    }
                }
                Transition::None
            }

            ActionEvent::Press(Action::NextJump) => {
                if self.bm_count > 0 {
                    let vis = self.bm_visible_lines();
                    let old_selected = self.bm_selected;
                    let old_scroll = self.bm_scroll;
                    self.bm_selected = (self.bm_selected + vis).min(self.bm_count - 1);
                    if self.bm_selected >= self.bm_scroll + vis {
                        self.bm_scroll = self.bm_selected + 1 - vis;
                    }
                    self.mark_bm_selection_change(ctx, old_selected, old_scroll);
                }
                Transition::None
            }

            ActionEvent::Press(Action::PrevJump) => {
                let vis = self.bm_visible_lines();
                let old_selected = self.bm_selected;
                let old_scroll = self.bm_scroll;
                self.bm_selected = self.bm_selected.saturating_sub(vis);
                if self.bm_selected < self.bm_scroll {
                    self.bm_scroll = self.bm_selected;
                }
                self.mark_bm_selection_change(ctx, old_selected, old_scroll);
                Transition::None
            }

            ActionEvent::Press(Action::Select) => {
                if self.bm_count > 0 && self.bm_selected < self.bm_count {
                    let mark = &self.saved_marks[self.bm_selected];
                    shared.pending_jump = Some((mark.chapter, mark.byte_offset));
                    ctx.set_message(&mark.filename[..mark.name_len as usize]);
                    self.state = HomeState::Menu;
                    Transition::Push(AppId::Reader)
                } else {
                    Transition::None
                }
            }

            _ => Transition::None,
        }
    }
}

impl HomeApp {
    fn draw_menu(&self, strip: &mut StripBuffer) {
        use crate::apps::widgets::touch_ui;
        for i in 0..self.item_count {
            let rect = self.item_regions[i];
            if !rect.intersects(strip.logical_window()) {
                continue;
            }
            let is_cover_hero = self.has_recent() && i == 0 && self.recent_cover.is_some();
            let pressed = self.pressed == Some(i);
            let focused = self.focused && i == self.selected;
            let fg = if is_cover_hero {
                embedded_graphics::pixelcolor::BinaryColor::On
            } else {
                touch_ui::press_highlight(strip, rect, pressed)
            };
            let mut label_buf = crate::ui::StackFmt::<32>::new();
            let _ = write!(label_buf, "{}", self.item_label(i));
            if self.has_recent() && i == 0 {
                let body_h = self.ui_fonts.body.line_height;
                let title = if self.recent_title_len > 0 {
                    core::str::from_utf8(&self.recent_title[..self.recent_title_len])
                        .unwrap_or_else(|_| {
                            core::str::from_utf8(&self.recent_book[..self.recent_book_len])
                                .unwrap_or("")
                        })
                } else {
                    core::str::from_utf8(&self.recent_book[..self.recent_book_len]).unwrap_or("")
                };
                if let Some(cover) = &self.recent_cover {
                    let cover_rect = self.hero_cover_rect(cover);
                    crate::apps::covers::draw_thumb(strip, cover_rect, cover, false);
                    if pressed {
                        use embedded_graphics::{
                            pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle,
                        };
                        let _ = cover_rect
                            .to_rect()
                            .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                            .draw(strip);
                    }
                    let title_y = cover_rect.y + cover_rect.h + 12;
                    let title_rect = Region::new(rect.x + 28, title_y, rect.w - 56, 24);
                    touch_ui::text_fg(
                        strip,
                        title_rect,
                        title,
                        fonts::chrome_font(),
                        Alignment::Center,
                        fg,
                    );
                    if focused {
                        touch_ui::focus_flank(strip, title_rect, title, fonts::chrome_font(), fg);
                    }
                } else if self.needs_load_cover {
                    let pill_w = 200u16;
                    let pill_h = 44u16;
                    let pill = Region::new(
                        rect.x + rect.w.saturating_sub(pill_w) / 2,
                        rect.y + rect.h.saturating_sub(pill_h + 32) / 2,
                        pill_w,
                        pill_h,
                    );
                    touch_ui::loading_box(strip, pill, "loading cover...", 0);
                    let title_rect = Region::new(rect.x + 28, pill.y + pill.h + 12, rect.w - 56, 24);
                    touch_ui::text_fg(
                        strip,
                        title_rect,
                        title,
                        fonts::chrome_font(),
                        Alignment::Center,
                        fg,
                    );
                    if focused {
                        touch_ui::focus_flank(strip, title_rect, title, fonts::chrome_font(), fg);
                    }
                } else {
                    let block_h = body_h + 28;
                    let top = rect.y + rect.h.saturating_sub(block_h) / 2;
                    let label_rect = Region::new(rect.x + 28, top, rect.w - 56, body_h);
                    touch_ui::text_fg(
                        strip,
                        label_rect,
                        label_buf.as_str(),
                        self.ui_fonts.body,
                        Alignment::Center,
                        fg,
                    );
                    if focused {
                        touch_ui::focus_flank(
                            strip,
                            label_rect,
                            label_buf.as_str(),
                            self.ui_fonts.body,
                            fg,
                        );
                    }
                    touch_ui::text_fg(
                        strip,
                        Region::new(rect.x + 8, top + body_h + 4, rect.w - 16, 24),
                        title,
                        fonts::chrome_font(),
                        Alignment::Center,
                        fg,
                    );
                }
            } else {
                let label_rect = Region::new(rect.x + 28, rect.y, rect.w - 56, rect.h);
                touch_ui::text_fg(
                    strip,
                    label_rect,
                    label_buf.as_str(),
                    self.ui_fonts.body,
                    Alignment::Center,
                    fg,
                );
                if focused {
                    touch_ui::focus_flank(
                        strip,
                        label_rect,
                        label_buf.as_str(),
                        self.ui_fonts.body,
                        fg,
                    );
                }
            }
        }
    }

    fn draw_bookmarks(&self, strip: &mut StripBuffer) {
        use crate::apps::widgets::touch_ui;
        let visible = self.bm_visible_lines();
        let mut status = crate::ui::StackFmt::<24>::new();
        if self.bm_count > 0 {
            let pages = self.bm_count.div_ceil(visible);
            if pages > 1 {
                let _ = write!(status, "p{}/{}", self.bm_scroll / visible + 1, pages);
            } else {
                let _ = write!(status, "{}", self.bm_count);
            }
        }
        touch_ui::header(
            strip,
            "Bookmarks",
            status.as_str(),
            cfg!(feature = "picco"),
            self.ui_font_idx,
        );
        if self.bm_count == 0 {
            touch_ui::text(
                strip,
                self.bm_row_region(0),
                "No bookmarks",
                self.ui_fonts.body,
                Alignment::CenterLeft,
            );
            return;
        }
        let body_h = self.ui_fonts.body.line_height;
        for i in 0..visible.min(self.bm_count.saturating_sub(self.bm_scroll)) {
            let idx = self.bm_scroll + i;
            let mark = &self.saved_marks[idx];
            let rect = self.bm_row_region(i);
            if !rect.intersects(strip.logical_window()) {
                continue;
            }
            let fg = touch_ui::press_highlight(strip, rect, self.pressed == Some(i));
            if self.focused && idx == self.bm_selected {
                touch_ui::focus_marker(strip, rect, fg);
            }
            let top = rect.y + rect.h.saturating_sub(body_h + 22) / 2;
            let title_w = if mark.is_epub { 340 } else { 420 };
            touch_ui::text_fg(
                strip,
                Region::new(36, top, title_w, body_h),
                mark.title_str(),
                self.ui_fonts.body,
                Alignment::CenterLeft,
                fg,
            );
            if mark.is_epub {
                let mut detail = crate::ui::StackFmt::<16>::new();
                let _ = write!(detail, "Ch {}", mark.chapter + 1);
                touch_ui::text_fg(
                    strip,
                    Region::new(380, top, 76, body_h),
                    detail.as_str(),
                    fonts::chrome_font(),
                    Alignment::CenterRight,
                    fg,
                );
            }
            touch_ui::text_fg(
                strip,
                Region::new(36, top + body_h + 2, 420, 20),
                mark.snippet_str(),
                fonts::chrome_font(),
                Alignment::CenterLeft,
                fg,
            );
        }
    }
}
