// text wrapping, page navigation, and load/prefetch

use crate::kernel::KernelHandle;

use super::layout::{trim_trailing_cr, wrap_proportional};
use super::{LINES_PER_PAGE, LineSpan, NO_PREFETCH, PAGE_BUF, ReaderApp, State};

impl ReaderApp {
    fn clear_decoded_page(&mut self) {
        self.page_images = [const { None }; super::MAX_IMAGES_PER_PAGE];
        self.fullscreen_img = false;
    }

    fn process_loaded_page(
        &mut self,
        k: &mut KernelHandle<'_>,
        decode_images: bool,
    ) -> crate::error::Result<()> {
        self.prescan_image_heights(Some(&mut *k), self.pg.buf_len);
        let consumed = self.wrap_lines_counted(self.pg.buf_len);
        let next_offset = self.pg.current_offset() + consumed as u32;

        // The index was built before this page's image sizes were known. Follow
        // the page as it is actually shown, or text would be skipped or repeated.
        let next_page = self.pg.page + 1;
        if next_page < self.pg.total_pages() && self.pg.page_offset(next_page) != next_offset {
            self.pg.offsets.truncate(next_page);
            self.pg.fully_indexed = false;
        }

        if self.pg.page + 1 >= self.pg.total_pages() && !self.pg.fully_indexed {
            if self.pg.line_count >= self.max_lines as usize && next_offset < self.file_size {
                if self.pg.offsets.last().copied() != Some(next_offset) {
                    self.pg.push_offset(next_offset);
                } else {
                    self.pg.fully_indexed = true;
                }
            } else {
                self.pg.fully_indexed = true;
            }
        }

        if decode_images {
            self.decode_page_images(k);
        } else {
            self.clear_decoded_page();
        }

        Ok(())
    }

    fn prefetch_next_page(&mut self, k: &mut KernelHandle<'_>) {
        if self.pg.page + 1 >= self.pg.total_pages() {
            self.pg.clear_prefetch();
            return;
        }

        if self.pg.prefetch.len() < PAGE_BUF {
            if self
                .pg
                .prefetch
                .try_reserve_exact(PAGE_BUF - self.pg.prefetch.len())
                .is_err()
            {
                self.pg.clear_prefetch();
                return;
            }
            self.pg.prefetch.resize(PAGE_BUF, 0);
        }

        let pf_offset = self.pg.page_offset(self.pg.page + 1);
        let pf_result = if self.is_epub && self.epub.chapters_cached {
            let cf_str = self.epub.cache_file_str();
            let ch = self.epub.chapter as usize;
            let ch_base = self.epub.chapter_table[ch].0;
            k.read_cache_chunk(cf_str, ch_base + pf_offset, &mut self.pg.prefetch)
        } else {
            let name = self.name_copy();
            k.read_chunk(name.as_str(), pf_offset, &mut self.pg.prefetch)
        };

        match pf_result {
            Ok(n) => {
                self.pg.prefetch_len = n;
                self.pg.prefetch_page = self.pg.page + 1;
            }
            Err(_) => {
                self.pg.clear_prefetch();
            }
        }
    }

    fn load_page_with_options(
        &mut self,
        k: &mut KernelHandle<'_>,
        prefetch_next: bool,
        decode_images: bool,
    ) -> crate::error::Result<()> {
        if !self.epub.ch_cache.is_empty() {
            let start = (self.pg.current_offset() as usize).min(self.epub.ch_cache.len());
            let end = (start + PAGE_BUF).min(self.epub.ch_cache.len());
            let n = end - start;
            if n > 0 {
                self.pg.buf[..n].copy_from_slice(&self.epub.ch_cache[start..end]);
            }
            self.pg.buf_len = n;
            self.pg.clear_prefetch();
            let was_indexed = self.pg.fully_indexed;
            self.process_loaded_page(k, decode_images)?;
            if was_indexed && !self.pg.fully_indexed {
                self.index_from(self.pg.page + 1);
                self.pg.buf[..n].copy_from_slice(&self.epub.ch_cache[start..end]);
                self.pg.buf_len = n;
                self.process_loaded_page(k, decode_images)?;
            }
            return Ok(());
        }

        let had_prefetched_page = self.pg.prefetch_page == self.pg.page;
        let known_prefetch = (prefetch_next && self.pg.page + 1 < self.pg.total_pages())
            .then_some(self.pg.page_offset(self.pg.page + 1));

        if had_prefetched_page {
            let pf_len = self.pg.prefetch_len;
            self.pg.buf[..pf_len].copy_from_slice(&self.pg.prefetch[..pf_len]);
            self.pg.buf_len = pf_len;
            self.pg.clear_prefetch();
        }

        if self.is_epub && self.epub.chapters_cached {
            let cf = self.epub.cache_file;
            let cf_str = super::cache::cache_filename_str(&cf);
            let ch = self.epub.chapter as usize;
            let ch_base = self.epub.chapter_table[ch].0;
            let page_offset = ch_base + self.pg.current_offset();

            k.with_cache_cursor(cf_str, |cursor| {
                if !had_prefetched_page {
                    self.pg.buf_len = cursor.read_at(page_offset, &mut self.pg.buf)?;
                }

                if let Some(pf_offset) = known_prefetch {
                    if self.pg.prefetch.len() < PAGE_BUF
                        && self
                            .pg
                            .prefetch
                            .try_reserve_exact(PAGE_BUF - self.pg.prefetch.len())
                            .is_ok()
                    {
                        self.pg.prefetch.resize(PAGE_BUF, 0);
                    }
                    if self.pg.prefetch.len() >= PAGE_BUF {
                        self.pg.prefetch_len =
                            cursor.read_at(ch_base + pf_offset, &mut self.pg.prefetch)?;
                        self.pg.prefetch_page = self.pg.page + 1;
                    }
                }

                Ok(())
            })?;
        } else {
            let name = self.name_copy();
            k.with_file_cursor(name.as_str(), |cursor| {
                if self.file_size == 0 {
                    self.file_size = cursor.len()?;
                    log::info!(
                        "reader: opened {} ({} bytes)",
                        name.as_str(),
                        self.file_size
                    );
                    if self.file_size == 0 {
                        self.pg.buf_len = 0;
                        return Ok(());
                    }
                }

                if !had_prefetched_page {
                    self.pg.buf_len = cursor.read_at(self.pg.current_offset(), &mut self.pg.buf)?;
                }

                if let Some(pf_offset) = known_prefetch {
                    if self.pg.prefetch.len() < PAGE_BUF
                        && self
                            .pg
                            .prefetch
                            .try_reserve_exact(PAGE_BUF - self.pg.prefetch.len())
                            .is_ok()
                    {
                        self.pg.prefetch.resize(PAGE_BUF, 0);
                    }
                    if self.pg.prefetch.len() >= PAGE_BUF {
                        self.pg.prefetch_len = cursor.read_at(pf_offset, &mut self.pg.prefetch)?;
                        self.pg.prefetch_page = self.pg.page + 1;
                    }
                }

                Ok(())
            })?;

            if self.file_size == 0 {
                self.pg.fully_indexed = true;
                self.pg.line_count = 0;
                self.clear_decoded_page();
                self.pg.clear_prefetch();
                return Ok(());
            }
        }

        self.process_loaded_page(k, decode_images)?;

        if prefetch_next {
            if self.pg.prefetch_page != self.pg.page + 1 {
                self.prefetch_next_page(k);
            }
        } else {
            self.pg.clear_prefetch();
        }

        Ok(())
    }

    pub(super) fn wrap_lines_counted(&mut self, n: usize) -> usize {
        let fonts_copy = self.fonts;

        if let Some(fs) = fonts_copy {
            let heights = &self.img_heights[..self.img_height_count as usize];
            let (c, count) = wrap_proportional(
                &self.pg.buf,
                n,
                &fs,
                &mut self.pg.lines,
                self.max_lines as usize,
                self.text_w,
                heights,
            );
            self.pg.line_count = count;
            c
        } else {
            self.wrap_monospace(n)
        }
    }

    pub(super) fn wrap_monospace(&mut self, n: usize) -> usize {
        use super::CHARS_PER_LINE;

        let max = self.max_lines as usize;
        self.pg.line_count = 0;
        let mut col: usize = 0;
        let mut line_start: usize = 0;

        for i in 0..n {
            let b = self.pg.buf[i];
            match b {
                b'\r' => {}
                b'\n' => {
                    let end = trim_trailing_cr(&self.pg.buf, line_start, i);
                    self.push_line(line_start, end);
                    line_start = i + 1;
                    col = 0;
                    if self.pg.line_count >= max {
                        return line_start;
                    }
                }
                _ => {
                    col += 1;
                    if col >= CHARS_PER_LINE {
                        self.push_line(line_start, i + 1);
                        line_start = i + 1;
                        col = 0;
                        if self.pg.line_count >= max {
                            return line_start;
                        }
                    }
                }
            }
        }

        if line_start < n && self.pg.line_count < max {
            let end = trim_trailing_cr(&self.pg.buf, line_start, n);
            self.push_line(line_start, end);
        }

        n
    }

    pub(super) fn push_line(&mut self, start: usize, end: usize) {
        if self.pg.line_count < LINES_PER_PAGE {
            self.pg.lines[self.pg.line_count] = LineSpan {
                start: start as u16,
                len: (end - start) as u16,
                flags: 0,
                indent: 0,
            };
            self.pg.line_count += 1;
        }
    }

    pub(super) fn reset_paging(&mut self) {
        self.pg.page = 0;
        self.pg.offsets.clear();
        self.pg.offsets.push(0);
        self.pg.fully_indexed = false;
        self.pg.index_limited = false;
        self.pg.buf_len = 0;
        self.pg.line_count = 0;
        self.pg.clear_prefetch();
        self.page_images = [const { None }; super::MAX_IMAGES_PER_PAGE];
        self.fullscreen_img = false;
    }

    pub(super) fn load_and_prefetch(
        &mut self,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<()> {
        self.load_page_with_options(k, true, true)
    }

    pub(super) fn load_for_index_only(
        &mut self,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<()> {
        self.load_page_with_options(k, false, false)
    }

    // Lay out the chapter held in RAM from a page whose offset is known to
    // the end. Overwrites the page buffer.
    pub(super) fn index_from(&mut self, page: usize) {
        let total = self.epub.ch_cache.len();
        if total == 0 || page >= self.pg.total_pages() {
            return;
        }
        self.pg.offsets.truncate(page + 1);
        self.pg.index_limited = false;

        let mut offset = self.pg.page_offset(page) as usize;
        while offset < total {
            let end = (offset + PAGE_BUF).min(total);
            let n = end - offset;
            self.pg.buf[..n].copy_from_slice(&self.epub.ch_cache[offset..end]);
            self.pg.buf_len = n;
            self.prescan_image_heights(None, n);
            let next = offset + self.wrap_lines_counted(n);
            if self.pg.line_count < self.max_lines as usize
                || next >= total
                || !self.pg.push_offset(next as u32)
            {
                break;
            }
            offset = next;
        }

        self.pg.fully_indexed = !self.pg.index_limited;
        log::info!("chapter indexed: {} pages", self.pg.total_pages());
    }

    pub(super) fn scan_to_last_page(
        &mut self,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<()> {
        while !self.pg.fully_indexed {
            self.pg.page = self.pg.total_pages() - 1;
            self.load_for_index_only(k)?;
            if self.pg.page + 1 < self.pg.total_pages() {
                self.pg.page += 1;
            } else {
                break;
            }
        }
        if self.pg.total_pages() > 0 {
            self.pg.page = self.pg.total_pages() - 1;
        }
        self.pg.prefetch_page = NO_PREFETCH;
        self.load_and_prefetch(k)
    }

    pub(super) fn page_forward(&mut self) -> bool {
        if self.state != State::Ready {
            return false;
        }

        if self.pg.page + 1 < self.pg.total_pages() {
            self.pg.page += 1;
            self.state = State::NeedPage;
            return true;
        }

        if self.is_epub
            && self.pg.fully_indexed
            && (self.epub.chapter as usize + 1) < self.epub.spine.len()
        {
            self.epub.chapter += 1;
            self.goto_last_page = false;
            self.state = State::NeedIndex;
            return true;
        }

        false
    }

    pub(super) fn page_backward(&mut self) -> bool {
        if self.state != State::Ready {
            return false;
        }

        if self.pg.page > 0 {
            self.pg.page -= 1;
            self.state = State::NeedPage;
            return true;
        }

        if self.is_epub && self.epub.chapter > 0 {
            self.epub.chapter -= 1;
            self.goto_last_page = true;
            self.state = State::NeedIndex;
            return true;
        }

        false
    }

    // next chapter (EPUB) or +10 pages (TXT)
    pub(super) fn jump_forward(&mut self) -> bool {
        if self.state != State::Ready {
            return false;
        }
        if self.is_epub {
            if (self.epub.chapter as usize + 1) < self.epub.spine.len() {
                self.epub.chapter += 1;
                self.goto_last_page = false;
                self.state = State::NeedIndex;
                return true;
            }
        } else {
            let last = if self.pg.total_pages() > 0 {
                self.pg.total_pages() - 1
            } else {
                0
            };
            let target = (self.pg.page + 10).min(last);
            if target != self.pg.page {
                self.pg.page = target;
                self.state = State::NeedPage;
                return true;
            }
        }
        false
    }

    // prev chapter (EPUB) or -10 pages (TXT)
    pub(super) fn jump_backward(&mut self) -> bool {
        if self.state != State::Ready {
            return false;
        }
        if self.is_epub {
            if self.epub.chapter > 0 {
                self.epub.chapter -= 1;
                self.goto_last_page = false;
                self.state = State::NeedIndex;
                return true;
            }
        } else {
            let target = self.pg.page.saturating_sub(10);
            if target != self.pg.page {
                self.pg.page = target;
                self.state = State::NeedPage;
                return true;
            }
        }
        false
    }
}

