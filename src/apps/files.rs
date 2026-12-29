// paginated file browser for SD card root directory
// background title scanner resolves EPUB titles from OPF metadata

use core::fmt::Write as _;

use crate::apps::{App, AppContext, AppId, Transition};
use crate::board::action::{Action, ActionEvent};
use crate::board::{SCREEN_H, SCREEN_W};
use crate::drivers::storage::DirEntry;
use crate::drivers::strip::StripBuffer;
use crate::error::Error;
use crate::fonts;
use crate::kernel::KernelHandle;
use crate::state::AppServices;
use crate::ui::{CONTENT_TOP, FULL_CONTENT_W, LARGE_MARGIN, Region};
use smol_epub::cache;
use smol_epub::epub::{self, EpubMeta, EpubSpine};

const MAX_PAGE_SIZE: usize = 12;

const LIST_X: u16 = LARGE_MARGIN;
const LIST_W: u16 = FULL_CONTENT_W;

const STATUS_REGION: Region = Region::new(
    328,
    crate::apps::widgets::touch_layout::HEADER_Y,
    128,
    crate::apps::widgets::touch_layout::HEADER_H,
);

fn compute_page_size(font_height: u16) -> usize {
    let row_h = crate::apps::widgets::touch_layout::row_height(font_height);
    let avail = crate::board::caps::LIST_BOTTOM
        .saturating_sub(crate::apps::widgets::touch_layout::LIST_TOP);
    ((avail / row_h.max(1)) as usize).clamp(1, MAX_PAGE_SIZE)
}

impl Default for FilesApp {
    fn default() -> Self {
        Self::new()
    }
}

pub struct FilesApp {
    entries: [DirEntry; MAX_PAGE_SIZE],
    page_size: usize,
    count: usize,
    total: usize,
    scroll: usize,
    selected: usize,
    needs_load: bool,
    stale_cache: bool,
    error: Option<Error>,
    ui_fonts: fonts::UiFonts,
    list_y: u16,

    title_scan_idx: usize,
    title_scanning: bool,
    title_reload: bool,

    #[cfg(feature = "picco")]
    pending_delete_file: bool,
    #[cfg(feature = "picco")]
    pending_delete_cache: bool,
    covers: [Option<crate::apps::covers::CoverImage>; MAX_PAGE_SIZE],
    cover_scan_idx: usize,
    spinner: u8,
    ui_font_idx: u8,
    focused: bool,
    pressed: Option<usize>,
}

impl FilesApp {
    pub fn new() -> Self {
        let uf = fonts::UiFonts::for_size(0);
        let list_y = crate::apps::widgets::touch_layout::LIST_TOP;
        Self {
            entries: [DirEntry::EMPTY; MAX_PAGE_SIZE],
            page_size: compute_page_size(uf.body.line_height),
            count: 0,
            total: 0,
            scroll: 0,
            selected: 0,
            needs_load: false,
            stale_cache: false,
            error: None,
            ui_fonts: uf,
            list_y,
            title_scan_idx: 0,
            title_scanning: false,
            title_reload: false,
            #[cfg(feature = "picco")]
            pending_delete_file: false,
            #[cfg(feature = "picco")]
            pending_delete_cache: false,
            covers: [const { None }; MAX_PAGE_SIZE],
            cover_scan_idx: 0,
            spinner: 0,
            ui_font_idx: 0,
            focused: cfg!(feature = "x4"),
            pressed: None,
        }
    }

    pub fn set_ui_font_size(&mut self, idx: u8) {
        self.ui_fonts = fonts::UiFonts::for_size(idx);
        self.ui_font_idx = idx;
        self.list_y = crate::apps::widgets::touch_layout::LIST_TOP;
        let page_size = compute_page_size(self.ui_fonts.body.line_height);
        if page_size != self.page_size && self.count > 0 {
            self.selected = self.selected.min(page_size.saturating_sub(1));
            self.needs_load = true;
        }
        self.page_size = page_size;
    }

    // Session state accessors for RTC persistence
    #[inline]
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[inline]
    pub fn total(&self) -> usize {
        self.total
    }

    pub fn restore_state(&mut self, scroll: usize, selected: usize, total: usize) {
        self.scroll = scroll;
        self.selected = selected;
        self.total = total;
        self.needs_load = true; // trigger page reload
        log::info!(
            "files: restore_state scroll={} selected={} total={}",
            scroll,
            selected,
            total
        );
    }

    fn selected_entry(&self) -> Option<&DirEntry> {
        if self.selected < self.count {
            Some(&self.entries[self.selected])
        } else {
            None
        }
    }

    fn load_page(
        &mut self,
        entries: &[DirEntry],
        total: usize,
        covers: &mut crate::state::cover_cache::CoverRingCache,
    ) {
        let n = entries.len().min(self.page_size);
        let mut first_missing = n;
        for (i, entry) in entries[..n].iter().enumerate() {
            let name = entry.name_str();
            if !crate::apps::covers::is_epub(name) {
                self.covers[i] = None;
                continue;
            }
            let hash = cache::fnv1a(name.as_bytes());
            match covers.get_thumb(hash, entry.size) {
                crate::state::cover_cache::CoverLookup::Hit(bmp) => {
                    self.covers[i] = Some(crate::apps::covers::CoverImage::from_cached(bmp));
                }
                crate::state::cover_cache::CoverLookup::NoCover => {
                    self.covers[i] = None;
                }
                crate::state::cover_cache::CoverLookup::Miss => {
                    self.covers[i] = None;
                    if i < first_missing {
                        first_missing = i;
                    }
                }
            }
        }
        for slot in &mut self.covers[n..MAX_PAGE_SIZE] {
            *slot = None;
        }
        self.cover_scan_idx = first_missing;
        self.entries[..n].clone_from_slice(&entries[..n]);
        self.count = n;
        self.total = total;
        self.needs_load = false;
        self.error = None;
        if self.selected >= self.count && self.count > 0 {
            self.selected = self.count - 1;
        }
    }

    fn load_failed(&mut self, e: Error) {
        self.needs_load = false;
        self.error = Some(e);
        self.count = 0;
        self.total = 0;
    }

    fn row_region(&self, index: usize) -> Region {
        crate::apps::widgets::touch_ui::region(crate::apps::widgets::touch_layout::list_row(
            index,
            self.row_height(),
        ))
    }

    fn list_region(&self) -> Region {
        Region::new(
            LIST_X,
            self.list_y,
            LIST_W,
            self.row_height() * self.page_size as u16,
        )
    }

    fn row_height(&self) -> u16 {
        crate::apps::widgets::touch_layout::row_height(self.ui_fonts.body.line_height)
    }

    #[cfg(feature = "picco")]
    pub fn browse_page(&mut self, forward: bool, ctx: &mut AppContext) {
        if self.needs_load {
            return;
        }
        let scroll = if forward {
            if self.scroll + self.count >= self.total {
                return;
            }
            self.scroll + self.page_size
        } else {
            self.scroll.saturating_sub(self.page_size)
        };
        if scroll != self.scroll {
            self.scroll = scroll;
            self.selected = 0;
            self.focused = false;
            self.pressed = None;
            self.needs_load = true;
            ctx.mark_dirty(self.list_region());
        }
    }

    #[cfg(feature = "picco")]
    pub fn hold_book(&mut self, x: u16, y: u16) -> bool {
        let Some(index) =
            crate::apps::widgets::touch_layout::list_hit(x, y, self.row_height(), self.count)
        else {
            return false;
        };
        self.selected = index;
        self.focused = false;
        self.pressed = None;
        true
    }

    #[cfg(feature = "picco")]
    pub fn selected_title(&self) -> &str {
        self.selected_entry()
            .map(|entry| entry.display_name())
            .unwrap_or("")
    }

    #[cfg(feature = "picco")]
    pub fn selected_has_cache(&self) -> bool {
        self.selected_entry()
            .is_some_and(|e| crate::state::library::is_epub_name(&e.name[..e.name_len as usize]))
    }

    #[cfg(feature = "picco")]
    pub fn clear_selected_cache(&mut self) {
        self.pending_delete_cache = true;
    }

    #[cfg(feature = "picco")]
    pub fn delete_selected(&mut self) {
        self.pending_delete_file = true;
    }

    fn mark_selection_change(&self, ctx: &mut AppContext, old: usize) {
        ctx.mark_dirty(self.row_region(old));
        ctx.mark_dirty(self.row_region(self.selected));
        ctx.mark_dirty(STATUS_REGION);
    }

    fn move_up(&mut self, ctx: &mut AppContext) {
        if self.selected > 0 {
            let old = self.selected;
            self.selected -= 1;
            self.mark_selection_change(ctx, old);
        } else if self.scroll > 0 {
            self.scroll = self.scroll.saturating_sub(1);
            self.needs_load = true;
        } else if self.total > 0 {
            self.scroll = self.total.saturating_sub(self.page_size);
            self.selected = self.total.saturating_sub(self.scroll) - 1;
            self.needs_load = true;
        }
    }

    fn move_down(&mut self, ctx: &mut AppContext) {
        if self.selected + 1 < self.count {
            let old = self.selected;
            self.selected += 1;
            self.mark_selection_change(ctx, old);
        } else if self.scroll + self.count < self.total {
            self.scroll += 1;
            self.needs_load = true;
        } else if self.total > 0 {
            self.scroll = 0;
            self.selected = 0;
            #[cfg(feature = "picco")]
            {
                self.focused = false;
            }
            self.needs_load = true;
        }
    }

    fn jump_up(&mut self, ctx: &mut AppContext) {
        if self.scroll > 0 {
            self.scroll = self.scroll.saturating_sub(self.page_size);
            self.selected = 0;
            self.needs_load = true;
        } else if self.selected != 0 {
            let old = self.selected;
            self.selected = 0;
            self.mark_selection_change(ctx, old);
        }
    }

    fn jump_down(&mut self, ctx: &mut AppContext) {
        let remaining = self.total.saturating_sub(self.scroll + self.count);
        if remaining > 0 {
            self.scroll += self.page_size.min(remaining + self.count - 1);
            self.selected = 0;
            self.needs_load = true;
        } else if self.count > 0 && self.selected + 1 != self.count {
            let old = self.selected;
            self.selected = self.count - 1;
            self.mark_selection_change(ctx, old);
        }
    }
}

impl App<AppId> for FilesApp {
    fn on_enter(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        self.scroll = 0;
        self.selected = 0;
        self.stale_cache = false;
        self.error = None;
        self.title_scan_idx = 0;
        self.title_scanning = true;
        self.focused = cfg!(feature = "x4");
        self.pressed = None;
        self.covers = [const { None }; MAX_PAGE_SIZE];
        self.cover_scan_idx = 0;

        // Populate page + cached RAM cover thumbnails before frame 1 draws so
        // revisiting Files renders immediately with zero blank frame or spinners.
        let mut buf = [DirEntry::EMPTY; MAX_PAGE_SIZE];
        match shared
            .library
            .page(k, self.scroll, &mut buf[..self.page_size])
        {
            Ok(page) => self.load_page(&buf[..page.count], page.total, &mut shared.covers),
            Err(e) => self.load_failed(e),
        }

        ctx.mark_dirty(Region::new(
            0,
            CONTENT_TOP,
            SCREEN_W,
            SCREEN_H - CONTENT_TOP,
        ));
    }

    fn on_exit(&mut self, _shared: &mut AppServices) {
        self.count = 0;
        self.title_scanning = false;
        self.pressed = None;
        self.covers = [const { None }; MAX_PAGE_SIZE];
        self.cover_scan_idx = 0;
    }

    fn on_suspend(&mut self, _shared: &mut AppServices) {}

    fn on_resume(
        &mut self,
        ctx: &mut AppContext,
        _shared: &mut AppServices,
        _k: &mut KernelHandle<'_>,
    ) {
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
        #[cfg(feature = "picco")]
        if self.pending_delete_file {
            self.pending_delete_file = false;
            if let Some(entry) = self.selected_entry() {
                let mut nb = [0u8; 13];
                let nl = entry.name_len as usize;
                nb[..nl].copy_from_slice(&entry.name[..nl]);
                let name = core::str::from_utf8(&nb[..nl]).unwrap_or("");
                log::info!("files: deleting {}", name);

                match k.delete_file(name) {
                    Ok(()) => {
                        log::info!("files: deleted {}", name);
                        let hash = cache::fnv1a(name.as_bytes());
                        let cf = cache::cache_filename(hash);
                        let _ = k.delete_cache(cache::cache_filename_str(&cf));
                        crate::apps::covers::delete_cached(k, name);
                        shared.covers.evict(hash);
                        shared.bookmarks.remove(&nb[..nl]);
                        let mut recent = [0u8; 32];
                        if let Ok((_, n)) =
                            k.read_app_data_start(crate::apps::RECENT_FILE, &mut recent)
                            && recent[..n].eq_ignore_ascii_case(&nb[..nl])
                        {
                            let _ = k.write_app_data(crate::apps::RECENT_FILE, &[]);
                        }
                        shared.library.invalidate();
                        self.needs_load = true;
                        self.stale_cache = true;
                        self.title_scan_idx = 0;
                        self.title_scanning = true;
                    }
                    Err(e) => {
                        log::warn!("files: delete failed: {}", e);
                    }
                }
            }
            ctx.mark_dirty(self.list_region());
            ctx.mark_dirty(STATUS_REGION);
            return;
        }

        #[cfg(feature = "picco")]
        if self.pending_delete_cache {
            self.pending_delete_cache = false;
            if let Some(entry) = self.selected_entry() {
                let nl = entry.name_len as usize;
                let name = core::str::from_utf8(&entry.name[..nl]).unwrap_or("");
                let hash = cache::fnv1a(name.as_bytes());
                let cf = cache::cache_filename(hash);
                let cf_str = cache::cache_filename_str(&cf);
                log::info!("files: deleting cache for {} ({})", name, cf_str);

                match k.delete_cache(cf_str) {
                    Ok(()) => log::info!("files: cache deleted for {}", name),
                    Err(e) => log::warn!("files: cache delete failed: {}", e),
                }
                crate::apps::covers::delete_cached(k, name);
                shared.covers.evict(hash);
                self.covers[self.selected] = None;
                self.cover_scan_idx = self.cover_scan_idx.min(self.selected);
                ctx.mark_dirty(self.row_region(self.selected));
            }
            return;
        }

        if self.needs_load {
            if self.stale_cache {
                shared.library.invalidate();
                self.stale_cache = false;
            }

            let mut buf = [DirEntry::EMPTY; MAX_PAGE_SIZE];
            match shared
                .library
                .page(k, self.scroll, &mut buf[..self.page_size])
            {
                Ok(page) => {
                    self.load_page(&buf[..page.count], page.total, &mut shared.covers);
                }
                Err(e) => {
                    log::info!("SD load failed: {}", e);
                    self.load_failed(e);
                }
            }

            if self.title_reload {
                self.title_reload = false;
                ctx.mark_dirty_coalesced(self.list_region());
                ctx.mark_dirty_coalesced(STATUS_REGION);
            } else {
                ctx.mark_dirty(self.list_region());
                ctx.mark_dirty(STATUS_REGION);
            }
            return;
        }

        if self.cover_scan_idx < self.count {
            let idx = self.cover_scan_idx;
            self.cover_scan_idx += 1;
            if self.covers[idx].is_none() {
                let mut nb = [0u8; 13];
                let nl = self.entries[idx].name_len as usize;
                nb[..nl].copy_from_slice(&self.entries[idx].name[..nl]);
                let name = core::str::from_utf8(&nb[..nl]).unwrap_or("");
                if crate::apps::covers::is_epub(name) {
                    let size = if self.entries[idx].size > 0 {
                        self.entries[idx].size
                    } else {
                        k.file_size(name).unwrap_or(0)
                    };
                    let hash = cache::fnv1a(name.as_bytes());
                    match shared.covers.get_thumb(hash, size) {
                        crate::state::cover_cache::CoverLookup::Hit(bmp) => {
                            self.covers[idx] =
                                Some(crate::apps::covers::CoverImage::from_cached(bmp));
                            return;
                        }
                        crate::state::cover_cache::CoverLookup::NoCover => return,
                        crate::state::cover_cache::CoverLookup::Miss => {}
                    }
                    self.spinner = self.spinner.wrapping_add(1);
                    if let Some(img) = crate::apps::covers::extract_and_cache(k, name, size) {
                        shared.covers.put_hero(hash, size, Some(img.to_cached()));
                        if let Some(thumb) = crate::apps::covers::scale_cover(
                            &img,
                            crate::apps::covers::ROW_W,
                            crate::apps::covers::ROW_H,
                        ) {
                            shared.covers.put_thumb(hash, size, Some(thumb.to_cached()));
                            self.covers[idx] = Some(thumb);
                        }
                    } else if matches!(
                        crate::apps::covers::load_cached(k, name, size),
                        crate::apps::covers::CoverCache::NoCover
                    ) {
                        shared.covers.put_thumb(hash, size, None);
                        shared.covers.put_hero(hash, size, None);
                    }
                    // Refresh this row (replaces its spinner placeholder with cover or clears it)
                    // and the header spinner.
                    ctx.mark_dirty_coalesced(self.row_region(idx));
                    ctx.mark_dirty_coalesced(STATUS_REGION);
                    if self.cover_scan_idx >= self.count
                        && !self.covers[..self.count].iter().any(Option::is_some)
                    {
                        ctx.mark_dirty_coalesced(self.list_region());
                    }
                }
            }
            return;
        }

        if self.title_scanning {
            if let Some(dirty) = scan_one_epub_title(shared, k, self.title_scan_idx) {
                self.title_scan_idx = dirty.next_idx;
                self.spinner = self.spinner.wrapping_add(1);
                ctx.mark_dirty_coalesced(STATUS_REGION);
                if dirty.resolved {
                    self.needs_load = true;
                    self.title_reload = true;
                }
            } else {
                self.title_scanning = false;
                log::info!("titles: scan complete");
                ctx.mark_dirty_coalesced(STATUS_REGION);
            }
        }
    }

    fn on_event(
        &mut self,
        event: ActionEvent,
        ctx: &mut AppContext,
        _shared: &mut AppServices,
    ) -> Transition {
        #[cfg(feature = "picco")]
        if matches!(
            event,
            ActionEvent::Press(Action::Next | Action::Prev)
                | ActionEvent::Repeat(Action::Next | Action::Prev)
        ) {
            self.focused = true;
        }
        match event {
            ActionEvent::Press(Action::Back) => Transition::Pop,
            ActionEvent::LongPress(Action::Back) => Transition::Home,

            ActionEvent::Press(Action::Prev) | ActionEvent::Repeat(Action::Prev) => {
                self.move_up(ctx);
                Transition::None
            }

            ActionEvent::Press(Action::Next) | ActionEvent::Repeat(Action::Next) => {
                self.move_down(ctx);
                Transition::None
            }

            ActionEvent::Press(Action::PrevJump) => {
                self.jump_up(ctx);
                Transition::None
            }

            ActionEvent::Press(Action::NextJump) => {
                self.jump_down(ctx);
                Transition::None
            }

            ActionEvent::Press(Action::Select) => {
                if let Some(entry) = self.selected_entry() {
                    ctx.set_message(entry.name_str().as_bytes());
                    Transition::Push(AppId::Reader)
                } else {
                    Transition::None
                }
            }

            _ => Transition::None,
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
        if let Some(i) =
            crate::apps::widgets::touch_layout::list_hit(x, y, self.row_height(), self.count)
        {
            self.selected = i;
            return self.on_event(ActionEvent::Press(Action::Select), ctx, shared);
        }
        Transition::None
    }

    #[cfg(feature = "picco")]
    fn on_touch_press(&mut self, x: u16, y: u16, ctx: &mut AppContext) {
        let next =
            crate::apps::widgets::touch_layout::list_hit(x, y, self.row_height(), self.count);
        if next != self.pressed {
            self.clear_touch_press(ctx);
            if let Some(i) = next {
                self.pressed = Some(i);
                ctx.mark_dirty(self.row_region(i));
            }
        }
    }

    #[cfg(feature = "picco")]
    fn clear_touch_press(&mut self, ctx: &mut AppContext) {
        if let Some(old) = self.pressed.take() {
            ctx.mark_dirty(self.row_region(old));
        }
    }

    fn draw(&self, strip: &mut StripBuffer) {
        self.draw_list(strip);
    }

    fn has_background_work(&self) -> bool {
        let pending_delete = {
            #[cfg(feature = "picco")]
            {
                self.pending_delete_file || self.pending_delete_cache
            }
            #[cfg(feature = "x4")]
            {
                false
            }
        };
        pending_delete || self.needs_load || self.cover_scan_idx < self.count || self.title_scanning
    }
}

impl FilesApp {
    fn draw_list(&self, strip: &mut StripBuffer) {
        use crate::apps::widgets::touch_ui;
        use crate::ui::Alignment;
        use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

        let visible = self.count.min(self.page_size);
        let scanning_covers = self.cover_scan_idx < visible
            && (self.cover_scan_idx..visible)
                .any(|i| crate::apps::covers::is_epub(self.entries[i].name_str()));
        let busy = self.needs_load || scanning_covers || self.title_scanning;

        let mut status = crate::ui::StackFmt::<24>::new();
        if self.total > 0 {
            let pages = self.total.div_ceil(self.page_size.max(1));
            if pages > 1 {
                let _ = write!(status, "p{}/{}", self.scroll / self.page_size + 1, pages);
            } else {
                let _ = write!(status, "{}", self.total);
            }
        }
        touch_ui::header(
            strip,
            "Books",
            if busy { "" } else { status.as_str() },
            cfg!(feature = "picco"),
            self.ui_font_idx,
        );
        if busy {
            touch_ui::text(
                strip,
                Region::new(328, STATUS_REGION.y, 96, STATUS_REGION.h),
                status.as_str(),
                fonts::chrome_font(),
                Alignment::CenterRight,
            );
            touch_ui::spinner(
                strip,
                442,
                (STATUS_REGION.y + STATUS_REGION.h / 2) as i32,
                self.spinner,
            );
        }
        if let Some(error) = self.error {
            let mut detail = crate::ui::StackFmt::<64>::new();
            let _ = write!(detail, "{}", error);
            touch_ui::text(
                strip,
                self.row_region(0),
                detail.as_str(),
                self.ui_fonts.body,
                Alignment::CenterLeft,
            );
        } else if self.count == 0 {
            if self.needs_load {
                touch_ui::loading_box(
                    strip,
                    Region::new(140, 360, 200, 44),
                    "loading...",
                    self.spinner,
                );
            } else {
                touch_ui::text(
                    strip,
                    self.row_region(0),
                    "No files found",
                    self.ui_fonts.body,
                    Alignment::CenterLeft,
                );
            }
        } else {
            let body_h = self.ui_fonts.body.line_height;
            let has_cover_col =
                scanning_covers || self.covers[..visible].iter().any(Option::is_some);
            let text_x = if has_cover_col { 92 } else { 36 };
            let text_w = 456u16.saturating_sub(text_x);
            for i in 0..visible {
                let entry = &self.entries[i];
                let rect = self.row_region(i);
                if !rect.intersects(strip.logical_window()) {
                    continue;
                }
                let pressed = self.pressed == Some(i);
                let fg = touch_ui::press_highlight(strip, rect, pressed);
                if self.focused && i == self.selected {
                    touch_ui::text_fg(
                        strip,
                        Region::new(16, rect.y, 16, rect.h),
                        ">",
                        self.ui_fonts.body,
                        Alignment::Center,
                        fg,
                    );
                }
                let slot = Region::new(
                    34,
                    rect.y + 4,
                    crate::apps::covers::ROW_W,
                    rect.h.saturating_sub(8),
                );
                if let Some(cover) = &self.covers[i] {
                    crate::apps::covers::draw_thumb(strip, slot, cover, pressed);
                } else if i >= self.cover_scan_idx
                    && crate::apps::covers::is_epub(entry.name_str())
                {
                    let box_rect = Region::new(
                        slot.x + 2,
                        slot.y + slot.h.saturating_sub(48) / 2,
                        slot.w.saturating_sub(4),
                        48.min(slot.h),
                    );
                    if pressed {
                        touch_ui::clear(strip, box_rect);
                    }
                    let _ = box_rect
                        .to_rect()
                        .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                        .draw(strip);
                    touch_ui::spinner(
                        strip,
                        (box_rect.x + box_rect.w / 2) as i32,
                        (box_rect.y + box_rect.h / 2) as i32,
                        self.spinner.wrapping_add(i as u8),
                    );
                }
                if entry.has_real_title() {
                    let top = rect.y + rect.h.saturating_sub(body_h + 22) / 2;
                    touch_ui::text_fg(
                        strip,
                        Region::new(text_x, top, text_w, body_h),
                        entry.display_name(),
                        self.ui_fonts.body,
                        Alignment::CenterLeft,
                        fg,
                    );
                    touch_ui::text_fg(
                        strip,
                        Region::new(text_x, top + body_h + 2, text_w, 20),
                        entry.name_str(),
                        fonts::chrome_font(),
                        Alignment::CenterLeft,
                        fg,
                    );
                } else {
                    touch_ui::text_fg(
                        strip,
                        Region::new(text_x, rect.y, text_w, rect.h),
                        entry.display_name(),
                        self.ui_fonts.body,
                        Alignment::CenterLeft,
                        fg,
                    );
                }
            }
        }
    }
}

struct TitleScanResult {
    next_idx: usize,
    resolved: bool,
}

fn scan_one_epub_title(
    shared: &mut AppServices,
    k: &mut KernelHandle<'_>,
    from: usize,
) -> Option<TitleScanResult> {
    let (idx, name_buf, name_len) = shared.library.next_untitled_epub(from)?;
    let name = core::str::from_utf8(&name_buf[..name_len as usize]).unwrap_or("");
    let resolved = scan_epub_title_entry(shared, k, idx, name);
    Some(TitleScanResult {
        next_idx: idx + 1,
        resolved,
    })
}

pub(crate) fn scan_epub_title_entry(
    shared: &mut AppServices,
    k: &mut KernelHandle<'_>,
    idx: usize,
    name: &str,
) -> bool {
    log::info!("titles: scanning {} (idx {})", name, idx);

    let Ok(file_size) = k.file_size(name) else {
        log::warn!("titles: {} failed: size lookup", name);
        return false;
    };
    let Some(opened) = crate::apps::covers::open_epub_opf(k, name, file_size) else {
        log::warn!("titles: {} failed: OPF read", name);
        return false;
    };

    let mut meta = EpubMeta::new();
    let mut spine = EpubSpine::new();
    if let Err(e) = epub::parse_opf(
        &opened.opf_data,
        opened.opf_dir(),
        &opened.zip,
        &mut meta,
        &mut spine,
    ) {
        log::warn!("titles: {} failed: {}", name, e);
        return false;
    }

    let title = meta.title_str();
    if title.is_empty() {
        log::warn!("titles: {} failed: no title in OPF", name);
        return false;
    }

    log::info!("titles: {} -> \"{}\"", name, title);
    let _ = shared.library.record_title(k, idx, title.as_bytes());
    true
}
