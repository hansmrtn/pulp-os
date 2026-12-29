// paginated file browser for SD card root directory
// background title scanner resolves EPUB titles from OPF metadata

use alloc::vec::Vec;
use core::fmt::Write as _;

#[cfg(feature = "x4")]
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

use crate::apps::{App, AppContext, AppId, Transition};
use crate::board::action::{Action, ActionEvent};
use crate::board::{SCREEN_H, SCREEN_W};
use crate::drivers::storage::DirEntry;
use crate::drivers::strip::StripBuffer;
use crate::error::{Error, ErrorKind};
use crate::fonts;
use crate::kernel::KernelHandle;
use crate::kernel::QuickAction;
use crate::state::AppServices;
#[cfg(feature = "x4")]
use crate::ui::{Alignment, BitmapDynLabel, BitmapLabel, HEADER_W};
use crate::ui::{CONTENT_TOP, FULL_CONTENT_W, LARGE_MARGIN, Region, SECTION_GAP, TITLE_Y_OFFSET};
use smol_epub::cache;
use smol_epub::epub::{self, EpubMeta, EpubSpine};
use smol_epub::zip::ZipIndex;

#[cfg(feature = "x4")]
const MAX_PAGE_SIZE: usize = 14;
#[cfg(feature = "picco")]
const MAX_PAGE_SIZE: usize = 12;

const QA_DELETE_FILE: u8 = 1;
const QA_DELETE_CACHE: u8 = 2;
const QA_MAX: usize = 2;

const LIST_X: u16 = LARGE_MARGIN;
const LIST_W: u16 = FULL_CONTENT_W;

const TITLE_Y: u16 = CONTENT_TOP + TITLE_Y_OFFSET;

#[cfg(feature = "x4")]
const STATUS_W: u16 = 144;
#[cfg(feature = "x4")]
const STATUS_X: u16 = SCREEN_W - LARGE_MARGIN - STATUS_W;
#[cfg(feature = "x4")]
const FILES_STATUS_Y: u16 = TITLE_Y;
#[cfg(feature = "x4")]
const FILES_STATUS_H: u16 = 28;
#[cfg(feature = "x4")]
const STATUS_REGION: Region = Region::new(STATUS_X, FILES_STATUS_Y, STATUS_W, FILES_STATUS_H);
#[cfg(feature = "picco")]
const STATUS_REGION: Region = Region::new(
    328,
    crate::apps::widgets::touch_layout::HEADER_Y,
    128,
    crate::apps::widgets::touch_layout::HEADER_H,
);

#[cfg(feature = "x4")]
const ROW_H: u16 = 52;
#[cfg(feature = "x4")]
const ROW_GAP: u16 = 4;
#[cfg(feature = "x4")]
const ROW_STRIDE: u16 = ROW_H + ROW_GAP;

const HEADER_LIST_GAP: u16 = SECTION_GAP;

fn compute_page_size(list_y: u16, _font_height: u16) -> usize {
    #[cfg(feature = "x4")]
    let available = SCREEN_H.saturating_sub(list_y);
    #[cfg(feature = "picco")]
    {
        let _ = list_y;
        return crate::apps::widgets::touch_layout::list_capacity(
            crate::apps::widgets::touch_layout::row_height(_font_height),
        )
        .min(MAX_PAGE_SIZE);
    }
    #[cfg(feature = "x4")]
    {
        let rows = (available / ROW_STRIDE) as usize;
        rows.min(MAX_PAGE_SIZE)
    }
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

    qa_buf: [QuickAction; QA_MAX],
    qa_count: usize,
    pending_delete_file: bool,
    pending_delete_cache: bool,
    #[cfg(feature = "picco")]
    covers: [Option<crate::kernel::work_queue::DecodedImage>; MAX_PAGE_SIZE],
    #[cfg(feature = "picco")]
    cover_scan_idx: usize,
    #[cfg(feature = "picco")]
    spinner: u8,
    #[cfg(feature = "picco")]
    ui_font_idx: u8,
    #[cfg(feature = "picco")]
    focused: bool,
    #[cfg(feature = "picco")]
    pressed: Option<usize>,
}

impl FilesApp {
    pub fn new() -> Self {
        let uf = fonts::UiFonts::for_size(0);
        let list_y = TITLE_Y + uf.heading.line_height + HEADER_LIST_GAP;
        Self {
            entries: [DirEntry::EMPTY; MAX_PAGE_SIZE],
            page_size: compute_page_size(list_y, uf.body.line_height),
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
            qa_buf: [QuickAction::trigger(0, "", ""); QA_MAX],
            qa_count: 0,
            pending_delete_file: false,
            pending_delete_cache: false,
            #[cfg(feature = "picco")]
            covers: [const { None }; MAX_PAGE_SIZE],
            #[cfg(feature = "picco")]
            cover_scan_idx: 0,
            #[cfg(feature = "picco")]
            spinner: 0,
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
        self.list_y = TITLE_Y + self.ui_fonts.heading.line_height + HEADER_LIST_GAP;
        let page_size = compute_page_size(self.list_y, self.ui_fonts.body.line_height);
        #[cfg(feature = "picco")]
        {
            self.ui_font_idx = idx;
            self.list_y = crate::apps::widgets::touch_layout::LIST_TOP;
            if page_size != self.page_size && self.count > 0 {
                self.selected = self.selected.min(page_size.saturating_sub(1));
                self.needs_load = true;
            }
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

    fn load_page(&mut self, entries: &[DirEntry], total: usize) {
        let n = entries.len().min(self.page_size);
        #[cfg(feature = "picco")]
        {
            for i in 0..n {
                if i >= self.count
                    || self.entries[i].name_len != entries[i].name_len
                    || self.entries[i].name[..self.entries[i].name_len as usize]
                        != entries[i].name[..entries[i].name_len as usize]
                {
                    self.covers[i] = None;
                    if i < self.cover_scan_idx {
                        self.cover_scan_idx = i;
                    }
                }
            }
            for i in n..MAX_PAGE_SIZE {
                self.covers[i] = None;
            }
            if self.cover_scan_idx > n {
                self.cover_scan_idx = n;
            }
        }
        self.entries[..n].clone_from_slice(&entries[..n]);
        self.count = n;
        self.total = total;
        self.needs_load = false;
        self.error = None;
        if self.selected >= self.count && self.count > 0 {
            self.selected = self.count - 1;
        }
        self.rebuild_quick_actions();
    }

    fn load_failed(&mut self, e: Error) {
        self.needs_load = false;
        self.error = Some(e);
        self.count = 0;
        self.total = 0;
        self.qa_count = 0;
    }

    fn row_region(&self, index: usize) -> Region {
        #[cfg(feature = "picco")]
        {
            return crate::apps::widgets::touch_ui::region(
                crate::apps::widgets::touch_layout::list_row(index, self.row_height()),
            );
        }
        #[cfg(feature = "x4")]
        Region::new(
            LIST_X,
            self.list_y + index as u16 * (ROW_H + ROW_GAP),
            LIST_W,
            ROW_H,
        )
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
        #[cfg(feature = "picco")]
        {
            crate::apps::widgets::touch_layout::row_height(self.ui_fonts.body.line_height)
        }
        #[cfg(feature = "x4")]
        {
            ROW_STRIDE
        }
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
        if self.entries[index].is_dir {
            return false;
        }
        self.selected = index;
        self.focused = false;
        self.pressed = None;
        self.rebuild_quick_actions();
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
        self.qa_buf[..self.qa_count]
            .iter()
            .any(|action| action.id == QA_DELETE_CACHE)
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
            self.rebuild_quick_actions();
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
            self.rebuild_quick_actions();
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

    fn rebuild_quick_actions(&mut self) {
        let mut n = 0usize;
        let (is_file, is_epub) = if self.selected < self.count {
            let e = &self.entries[self.selected];
            let nm = &e.name[..e.name_len as usize];
            let epub = !e.is_dir && crate::state::library::is_epub_name(nm);
            (!e.is_dir, epub)
        } else {
            (false, false)
        };

        if is_file {
            self.qa_buf[n] = QuickAction::trigger(QA_DELETE_FILE, "Delete File", "Delete");
            n += 1;
            if is_epub {
                self.qa_buf[n] = QuickAction::trigger(QA_DELETE_CACHE, "Delete Cache", "Delete");
                n += 1;
            }
        }
        self.qa_count = n;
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
        _k: &mut KernelHandle<'_>,
    ) {
        self.scroll = 0;
        self.selected = 0;
        self.needs_load = true;
        self.stale_cache = true;
        shared.library.invalidate();
        self.error = None;
        self.title_scan_idx = 0;
        self.title_scanning = true;
        #[cfg(feature = "picco")]
        {
            self.pressed = None;
            self.covers = [const { None }; MAX_PAGE_SIZE];
            self.cover_scan_idx = 0;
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
        #[cfg(feature = "picco")]
        {
            self.pressed = None;
            self.covers = [const { None }; MAX_PAGE_SIZE];
            self.cover_scan_idx = 0;
        }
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
        if self.pending_delete_file {
            self.pending_delete_file = false;
            if let Some(entry) = self.selected_entry() {
                if !entry.is_dir {
                    let mut nb = [0u8; 13];
                    let nl = entry.name_len as usize;
                    nb[..nl].copy_from_slice(&entry.name[..nl]);
                    let name = core::str::from_utf8(&nb[..nl]).unwrap_or("");
                    log::info!("files: deleting {}", name);

                    match k.delete_file(name) {
                        Ok(()) => {
                            log::info!("files: deleted {}", name);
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
            }
            ctx.mark_dirty(self.list_region());
            ctx.mark_dirty(STATUS_REGION);
            return;
        }

        if self.pending_delete_cache {
            self.pending_delete_cache = false;
            if let Some(entry) = self.selected_entry() {
                if !entry.is_dir {
                    let nl = entry.name_len as usize;
                    let name = core::str::from_utf8(&entry.name[..nl]).unwrap_or("");
                    let hash = cache::fnv1a(name.as_bytes());
                    let cf = cache::cache_filename(hash);
                    let cf_str = cache::cache_filename_str(&cf);
                    log::info!("files: deleting cache for {} ({})", name, cf_str);

                    // delete v3 flat cache file (best effort)
                    match k.delete_cache(cf_str) {
                        Ok(()) => log::info!("files: cache deleted for {}", name),
                        Err(e) => log::warn!("files: cache delete failed: {}", e),
                    }
                    #[cfg(feature = "picco")]
                    {
                        crate::apps::covers::delete_cached(k, name);
                        self.covers[self.selected] = None;
                        self.cover_scan_idx = self.cover_scan_idx.min(self.selected);
                        ctx.mark_dirty(self.row_region(self.selected));
                    }
                }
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
                    self.load_page(&buf[..page.count], page.total);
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

        #[cfg(feature = "picco")]
        if self.cover_scan_idx < self.count {
            let idx = self.cover_scan_idx;
            self.cover_scan_idx += 1;
            self.spinner = self.spinner.wrapping_add(1);
            if self.covers[idx].is_none() && !self.entries[idx].is_dir {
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
                    if let Some(img) = crate::apps::covers::extract_and_cache(k, name, size)
                        && let Some(thumb) = crate::apps::covers::scale_1bpp(
                            &img,
                            crate::apps::covers::ROW_W,
                            crate::apps::covers::ROW_H,
                        )
                    {
                        self.covers[idx] = Some(thumb);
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
                #[cfg(feature = "picco")]
                {
                    self.spinner = self.spinner.wrapping_add(1);
                    ctx.mark_dirty_coalesced(STATUS_REGION);
                }
                if dirty.resolved {
                    self.needs_load = true;
                    self.title_reload = true;
                }
            } else {
                self.title_scanning = false;
                log::info!("titles: scan complete");
                #[cfg(feature = "picco")]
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
                    if entry.is_dir {
                        Transition::None
                    } else {
                        ctx.set_message(entry.name_str().as_bytes());
                        Transition::Push(AppId::Reader)
                    }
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
            self.rebuild_quick_actions();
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
        #[cfg(feature = "picco")]
        self.draw_touch(strip);
        #[cfg(feature = "x4")]
        {
            let header_region =
                Region::new(LIST_X, TITLE_Y, HEADER_W, self.ui_fonts.heading.line_height);
            BitmapLabel::new(header_region, "Files", self.ui_fonts.heading)
                .alignment(Alignment::CenterLeft)
                .draw(strip)
                .unwrap();

            if self.total > 0 {
                let mut status = BitmapDynLabel::<24>::new(STATUS_REGION, self.ui_fonts.body)
                    .alignment(Alignment::CenterRight);
                let _ = write!(status, "{}/{}", self.scroll + self.selected + 1, self.total);
                if self.title_scanning {
                    let _ = write!(status, " ...");
                }
                status.draw(strip).unwrap();
            }

            if let Some(e) = self.error {
                let mut label = BitmapDynLabel::<32>::new(self.row_region(0), self.ui_fonts.body)
                    .alignment(Alignment::CenterLeft);
                let _ = core::fmt::Write::write_fmt(&mut label, format_args!("{}", e));
                label.draw(strip).unwrap();
                return;
            }

            if self.count == 0 && self.needs_load {
                BitmapLabel::new(self.row_region(0), "Loading...", self.ui_fonts.body)
                    .alignment(Alignment::CenterLeft)
                    .draw(strip)
                    .unwrap();
                return;
            }

            if self.count == 0 && !self.needs_load {
                BitmapLabel::new(self.row_region(0), "No files found", self.ui_fonts.body)
                    .alignment(Alignment::CenterLeft)
                    .draw(strip)
                    .unwrap();
                return;
            }

            for i in 0..self.page_size {
                let region = self.row_region(i);

                if i < self.count {
                    let entry = &self.entries[i];
                    let name = entry.display_name();

                    BitmapLabel::new(region, name, self.ui_fonts.body)
                        .alignment(Alignment::CenterLeft)
                        .inverted(i == self.selected)
                        .draw(strip)
                        .unwrap();
                } else {
                    region
                        .to_rect()
                        .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
                        .draw(strip)
                        .unwrap();
                }
            }
        }
    }

    fn quick_actions(&self) -> &[QuickAction] {
        &self.qa_buf[..self.qa_count]
    }

    fn on_quick_trigger(&mut self, id: u8, _ctx: &mut AppContext, _shared: &mut AppServices) {
        match id {
            QA_DELETE_FILE => {
                self.pending_delete_file = true;
            }
            QA_DELETE_CACHE => {
                self.pending_delete_cache = true;
            }
            _ => {}
        }
    }
}

#[cfg(feature = "picco")]
impl FilesApp {
    fn draw_touch(&self, strip: &mut StripBuffer) {
        use crate::apps::widgets::touch_ui;
        use crate::ui::Alignment;
        use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

        let visible = self.count.min(self.page_size);
        let scanning_covers = self.cover_scan_idx < visible
            && (self.cover_scan_idx..visible).any(|i| {
                !self.entries[i].is_dir && crate::apps::covers::is_epub(self.entries[i].name_str())
            });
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
            "Files",
            if busy { "" } else { status.as_str() },
            true,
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
                    && !entry.is_dir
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
                if entry.has_real_title() && !entry.is_dir {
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

    let result = (|| -> crate::error::Result<()> {
        let file_size = k.file_size(name)?;
        if file_size < 22 {
            return Err(Error::new(ErrorKind::InvalidData, "title_scan: too small"));
        }

        let tail_size = (file_size as usize).min(512);
        let tail_offset = file_size - tail_size as u32;
        let mut buf = [0u8; 512];
        let n = k.read_chunk(name, tail_offset, &mut buf[..tail_size])?;

        // ZipIndex::parse_eocd returns Result<_, &'static str>;
        // the From<&'static str> impl on Error converts automatically via ?
        let (cd_offset, cd_size) = ZipIndex::parse_eocd(&buf[..n], file_size)?;

        let mut cd_buf = Vec::new();
        cd_buf
            .try_reserve_exact(cd_size as usize)
            .map_err(|_| Error::new(ErrorKind::OutOfMemory, "title_scan: CD alloc"))?;
        cd_buf.resize(cd_size as usize, 0);

        let mut total = 0usize;
        while total < cd_buf.len() {
            let rd = k.read_chunk(name, cd_offset + total as u32, &mut cd_buf[total..])?;
            if rd == 0 {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "title_scan: CD truncated",
                ));
            }
            total += rd;
        }

        let mut zip = ZipIndex::new();
        zip.parse_central_directory(&cd_buf)?;
        drop(cd_buf);

        let mut opf_path_buf = [0u8; epub::OPF_PATH_CAP];
        let opf_path_len = if let Some(ci) = zip.find("META-INF/container.xml") {
            let container = smol_epub::zip::extract_entry(
                zip.entry(ci),
                zip.entry(ci).local_offset,
                |off, b| {
                    k.read_chunk(name, off, b)
                        .map_err(|e: Error| -> &'static str { e.into() })
                },
            )?;
            let len = epub::parse_container(&container, &mut opf_path_buf)?;
            drop(container);
            len
        } else {
            epub::find_opf_in_zip(&zip, &mut opf_path_buf)?
        };

        let opf_path = core::str::from_utf8(&opf_path_buf[..opf_path_len])
            .map_err(|_| Error::new(ErrorKind::BadEncoding, "title_scan: OPF path"))?;

        let opf_idx = zip
            .find(opf_path)
            .or_else(|| zip.find_icase(opf_path))
            .ok_or(Error::new(ErrorKind::NotFound, "title_scan: OPF entry"))?;

        let opf_data = smol_epub::zip::extract_entry(
            zip.entry(opf_idx),
            zip.entry(opf_idx).local_offset,
            |off, b| {
                k.read_chunk(name, off, b)
                    .map_err(|e: Error| -> &'static str { e.into() })
            },
        )?;

        let opf_dir = opf_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let mut meta = EpubMeta::new();
        let mut spine = EpubSpine::new();
        epub::parse_opf(&opf_data, opf_dir, &zip, &mut meta, &mut spine)?;
        drop(opf_data);

        let title = meta.title_str();
        if title.is_empty() {
            return Err(Error::new(
                ErrorKind::ParseFailed,
                "title_scan: no title in OPF",
            ));
        }

        log::info!("titles: {} -> \"{}\"", name, title);
        let _ = shared.library.record_title(k, idx, title.as_bytes());

        Ok(())
    })();

    if let Err(e) = &result {
        log::warn!("titles: {} failed: {}", name, e);
    }

    result.is_ok()
}
