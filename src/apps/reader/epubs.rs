// epub init, chapter cache pipeline, and background cache state machine
//
// pure epub-state methods live on impl EpubState (init_zip,
// check_cache, finish_cache, cache_chapter_async, try_cache_chapter).
// methods that also touch PageState or ReaderApp fields stay on
// impl ReaderApp (epub_init_opf, epub_index_chapter, bg_cache_step).

use crate::drivers::storage::StreamFile;
use alloc::vec::Vec;

use smol_epub::cache;
use smol_epub::epub;

use crate::error::{Error, ErrorKind};
use crate::kernel::KernelHandle;
use crate::kernel::resource;
use crate::kernel::work_queue;

use super::{
    BgCacheState, CACHE_FINGERPRINT_OFFSET, CHAPTER_CACHE_MAX, EOCD_TAIL,
    EPUB_CENTRAL_DIRECTORY_MAX, EpubState, ReaderApp, ZipIndex,
};

fn update_fingerprint(hash: &mut u32, data: &[u8]) {
    for &byte in data {
        *hash ^= byte as u32;
        *hash = hash.wrapping_mul(0x0100_0193);
    }
}

fn archive_fingerprint(name: &str, size: u32, central_directory: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5;
    update_fingerprint(&mut hash, name.as_bytes());
    update_fingerprint(&mut hash, &size.to_le_bytes());
    update_fingerprint(&mut hash, central_directory);
    hash
}

struct BookReader<'k>(StreamFile<'k>);

impl smol_epub::async_io::AsyncReadAt for BookReader<'_> {
    async fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> Result<usize, &'static str> {
        self.0.read_at(offset, buf).map_err(Into::into)
    }
}

// writes one chapter into the flat cache file in _PULP/ (v3 format)
struct ChapterWriter<'k> {
    file: StreamFile<'k>,
    offset: u32,
}

impl smol_epub::async_io::AsyncWriteChunk for ChapterWriter<'_> {
    async fn write_chunk(&mut self, data: &[u8]) -> Result<(), &'static str> {
        self.file
            .write_at(self.offset, data)
            .map_err(|e: Error| -> &'static str { e.into() })?;
        self.offset += data.len() as u32;
        Ok(())
    }
}

impl EpubState {
    pub(super) fn init_zip(
        &mut self,
        k: &mut KernelHandle<'_>,
        name: &str,
        scratch: &mut [u8],
    ) -> crate::error::Result<()> {
        let epub_size = k.file_size(name)?;
        if epub_size < 22 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "epub_init_zip: too small",
            ));
        }
        self.archive_size = epub_size;
        self.name_hash = cache::fnv1a(name.as_bytes());
        self.cache_file = cache::cache_filename(self.name_hash);
        self.cache_dir = cache::dir_name_for_hash(self.name_hash);

        let tail_size = (epub_size as usize).min(EOCD_TAIL);
        let tail_offset = epub_size - tail_size as u32;
        let n = k.read_chunk(name, tail_offset, &mut scratch[..tail_size])?;
        let (cd_offset, cd_size) = match ZipIndex::parse_eocd(&scratch[..n], epub_size) {
            Ok(v) => v,
            Err(first_err) if (epub_size as usize) > tail_size && scratch.len() > tail_size => {
                // Retry with up to 4 KB tail for EPUBs with long ZIP comments.
                let wide = (epub_size as usize).min(scratch.len()).min(4096);
                let wn = k.read_chunk(name, epub_size - wide as u32, &mut scratch[..wide])?;
                ZipIndex::parse_eocd(&scratch[..wn], epub_size).map_err(|msg| {
                    log::warn!("epub: EOCD parse failed ({} / {})", first_err, msg);
                    Error::new(ErrorKind::ParseFailed, msg)
                })?
            }
            Err(msg) => {
                log::warn!("epub: EOCD parse failed: {}", msg);
                return Err(Error::new(ErrorKind::ParseFailed, msg));
            }
        };

        log::info!(
            "epub: CD at offset {} size {} ({} file bytes)",
            cd_offset,
            cd_size,
            epub_size
        );

        let cd_size = cd_size as usize;
        if cd_size > EPUB_CENTRAL_DIRECTORY_MAX {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "epub_init_zip: CD too large",
            ));
        }
        if !resource::heap_admission(cd_size, "EPUB central directory") {
            return Err(Error::new(
                ErrorKind::OutOfMemory,
                "epub_init_zip: CD admission",
            ));
        }

        let mut cd_buf = Vec::new();
        cd_buf
            .try_reserve_exact(cd_size)
            .map_err(|_| Error::new(ErrorKind::OutOfMemory, "epub_init_zip: CD alloc"))?;
        cd_buf.resize(cd_size, 0);
        super::read_full(k, name, cd_offset, &mut cd_buf)?;
        self.source_fingerprint = archive_fingerprint(name, epub_size, &cd_buf);
        self.zip.clear();
        if !resource::heap_admission(cd_size / 2 + 8 * 1024, "EPUB index while CD is retained") {
            return Err(Error::new(
                ErrorKind::OutOfMemory,
                "epub_init_zip: index admission",
            ));
        }
        self.zip.parse_central_directory(&cd_buf).map_err(|msg| {
            log::warn!("epub: CD parse failed: {}", msg);
            Error::new(ErrorKind::ParseFailed, msg)
        })?;
        drop(cd_buf);

        log::info!("epub: {} entries in ZIP", self.zip.count());

        Ok(())
    }

    // Validate the cache file against the open book and read its chapter table.
    fn load_cache_table(
        &mut self,
        k: &mut KernelHandle<'_>,
        scratch: &mut [u8],
    ) -> Result<usize, &'static str> {
        let cf = self.cache_file;
        let cf_str = cache::cache_filename_str(&cf);

        let mut header = [0u8; cache::HEADER_SIZE];
        let n = k
            .read_cache_chunk(cf_str, 0, &mut header)
            .map_err(|_| "no file")?;
        if n < header.len() {
            return Err("short header");
        }
        let hdr = cache::parse_v3_header(&header)?;
        cache::validate_v3_header(&hdr, self.archive_size, self.name_hash, self.spine.len())?;
        if !hdr.chapters_complete() {
            return Err("incomplete");
        }
        let fingerprint = &header[CACHE_FINGERPRINT_OFFSET..CACHE_FINGERPRINT_OFFSET + 4];
        if fingerprint != self.source_fingerprint.to_le_bytes() {
            return Err("book changed");
        }

        let count = hdr.chapter_count as usize;
        let table = scratch
            .get_mut(..count * cache::CHAPTER_ENTRY_SIZE)
            .ok_or("table too large")?;
        let n = k
            .read_cache_chunk(cf_str, hdr.table_offset(), table)
            .map_err(|_| "table read failed")?;
        if n < table.len() {
            return Err("short table");
        }
        cache::parse_chapter_table(table, count, &mut self.chapter_table)?;

        let size = k.cache_file_size(cf_str).map_err(|_| "size read failed")?;
        let in_file = |&(offset, len): &(u32, u32)| {
            offset >= hdr.data_offset() && offset.saturating_add(len) <= size
        };
        if !self.chapter_table[..count].iter().all(in_file) {
            return Err("table out of range");
        }
        self.cache_end = size;
        Ok(count)
    }

    pub(super) fn check_cache(
        &mut self,
        k: &mut KernelHandle<'_>,
        scratch: &mut [u8],
    ) -> crate::error::Result<bool> {
        self.cache_end = 0;
        // image subdir (images stay in _PULP/_XXXXXXX/)
        let dir = self.cache_dir;
        k.ensure_app_subdir(cache::dir_name_str(&dir))?;

        match self.load_cache_table(k, scratch) {
            Ok(count) => {
                self.chapters_cached = true;
                self.ch_cached[..count].fill(true);
                log::info!("epub: v3 cache hit ({} chapters)", count);
                return Ok(true);
            }
            Err(reason) => log::info!("epub: cache not usable: {}", reason),
        }

        log::info!("epub: building v3 cache for {} chapters", self.spine.len());
        self.cache_chapter = 0;
        self.chapters_cached = false;
        self.ch_cached = [false; cache::MAX_CACHE_CHAPTERS];
        Ok(false)
    }

    pub(super) fn finish_cache(
        &mut self,
        k: &mut KernelHandle<'_>,
        title: &[u8],
        filename: &[u8],
    ) -> crate::error::Result<()> {
        let cf = self.cache_file;
        let cf_str = cache::cache_filename_str(&cf);
        let spine_len = self.spine.len();
        if !self.ch_cached[..spine_len].iter().all(|&cached| cached) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "epub_finish_cache: incomplete chapters",
            ));
        }

        // build v3 header with chapters_complete flag
        let mut hdr = cache::CacheHeader::empty();
        hdr.version = cache::CACHE_V3;
        hdr.chapter_count = spine_len as u16;
        hdr.flags = cache::FLAG_CHAPTERS_COMPLETE;
        hdr.epub_size = self.archive_size;
        hdr.name_hash = self.name_hash;

        let tlen = title.len().min(cache::TITLE_CAP);
        hdr.title[..tlen].copy_from_slice(&title[..tlen]);
        hdr.title_len = tlen as u8;
        let nlen = filename.len().min(cache::NAME_CAP);
        hdr.name[..nlen].copy_from_slice(&filename[..nlen]);
        hdr.name_len = nlen as u8;

        let mut hdr_buf = [0u8; cache::HEADER_SIZE];
        cache::encode_v3_header(&hdr, &mut hdr_buf);
        hdr_buf[CACHE_FINGERPRINT_OFFSET..CACHE_FINGERPRINT_OFFSET + 4]
            .copy_from_slice(&self.source_fingerprint.to_le_bytes());

        // Write every chapter table entry, then commit the complete header
        // over a single open handle so an interrupted build cannot look valid.
        let mut file = k.stream_cache(cf_str)?;
        let mut tbl_buf = [0u8; 8];
        for i in 0..spine_len {
            cache::encode_chapter_table(&self.chapter_table[i..i + 1], &mut tbl_buf);
            let offset = cache::HEADER_SIZE as u32 + (i * cache::CHAPTER_ENTRY_SIZE) as u32;
            file.write_at(offset, &tbl_buf[..cache::CHAPTER_ENTRY_SIZE])?;
        }
        file.write_at(0, &hdr_buf)?;
        file.close()?;

        self.chapters_cached = true;
        log::info!("epub: v3 cache complete ({} chapters)", spine_len);
        Ok(())
    }

    // async streaming chapter cache: decompress, strip HTML, append to v3 flat file.
    // tracks offset/size in chapter_table for random access reads.
    pub(super) async fn cache_chapter_async(
        &mut self,
        k: &mut KernelHandle<'_>,
        ch: usize,
        epub_name: &str,
    ) -> crate::error::Result<()> {
        if ch >= self.spine.len() || self.ch_cached[ch] {
            return Ok(());
        }

        let cf = self.cache_file;
        let cf_str = cache::cache_filename_str(&cf);
        let entry_idx = self.spine.items[ch] as usize;
        let entry = *self.zip.entry(entry_idx);

        // Initialize once so a resumed book can begin at a nonzero chapter.
        if self.cache_end == 0 {
            let spine_len = self.spine.len();
            let mut init_buf = [0u8; cache::HEADER_SIZE];
            let mut hdr = cache::CacheHeader::empty();
            hdr.version = cache::CACHE_V3;
            hdr.chapter_count = spine_len as u16;
            hdr.epub_size = self.archive_size;
            hdr.name_hash = self.name_hash;
            cache::encode_v3_header(&hdr, &mut init_buf);
            init_buf[CACHE_FINGERPRINT_OFFSET..CACHE_FINGERPRINT_OFFSET + 4]
                .copy_from_slice(&self.source_fingerprint.to_le_bytes());

            let mut file = k.stream_cache_create(cf_str)?;
            file.write(&init_buf)?;
            let tbl_size = spine_len * cache::CHAPTER_ENTRY_SIZE;
            let zeros = [0u8; 64];
            let mut remaining = tbl_size;
            while remaining > 0 {
                let chunk = remaining.min(zeros.len());
                file.write(&zeros[..chunk])?;
                remaining -= chunk;
            }
            file.close()?;
            self.cache_end = (cache::HEADER_SIZE + tbl_size) as u32;
        }

        // Input can interrupt this at any await. The end offset only moves once
        // a chapter is complete, so a retry overwrites the abandoned part.
        let ch_offset = self.cache_end;

        let mut reader = BookReader(k.stream_book(epub_name)?);
        let mut writer = ChapterWriter {
            file: k.stream_cache(cf_str)?,
            offset: ch_offset,
        };

        let text_size = smol_epub::async_io::stream_strip_entry_async(
            &entry,
            entry.local_offset,
            &mut reader,
            &mut writer,
        )
        .await
        .map_err(|msg| Error::from(msg).with_source("cache_chapter_async: stream"))?;

        writer.file.close()?;
        self.cache_end = writer.offset;
        self.chapter_table[ch] = (ch_offset, text_size);
        self.ch_cached[ch] = true;

        log::info!(
            "epub: cached ch{}/{} = {} bytes at offset {}",
            ch,
            self.spine.len(),
            text_size,
            ch_offset,
        );
        Ok(())
    }

    pub(super) fn try_cache_chapter(&mut self, k: &mut KernelHandle<'_>) -> bool {
        if !self.chapters_cached {
            return false;
        }

        let ch = self.chapter as usize;
        let (ch_off, ch_size_u32) = if ch < cache::MAX_CACHE_CHAPTERS {
            self.chapter_table[ch]
        } else {
            return false;
        };
        let ch_size = ch_size_u32 as usize;

        if ch_size == 0 || ch_size > CHAPTER_CACHE_MAX {
            self.ch_cache = Vec::new();
            return false;
        }

        // Do not retain a large chapter buffer while the image worker owns
        // compressed input or decoded output.  Falling back to bounded SD
        // reads is slower but keeps the high-water peaks disjoint.
        if !work_queue::is_idle() {
            self.ch_cache = Vec::new();
            log::info!("chapter cache: worker active, using bounded SD reads");
            return false;
        }

        if self.ch_cache.len() == ch_size {
            log::info!("chapter cache: reusing {} bytes in RAM", ch_size);
            return true;
        }

        self.ch_cache = Vec::new();
        if !resource::heap_admission(ch_size, "chapter cache") {
            log::info!("chapter cache: heap admission denied for {} bytes", ch_size);
            return false;
        }
        if self.ch_cache.try_reserve_exact(ch_size).is_err() {
            log::info!("chapter cache: OOM for {} bytes", ch_size);
            return false;
        }
        self.ch_cache.resize(ch_size, 0);

        let cf = self.cache_file;
        let cf_str = cache::cache_filename_str(&cf);

        let loaded = k.with_cache_cursor(cf_str, |cursor| {
            let mut pos = 0;
            while pos < ch_size {
                match cursor.read_at(ch_off + pos as u32, &mut self.ch_cache[pos..])? {
                    0 => return Err(Error::new(ErrorKind::ReadFailed, "chapter cache: short")),
                    n => pos += n,
                }
            }
            Ok(())
        });
        if let Err(e) = loaded {
            log::warn!("chapter cache: {}", e);
            self.ch_cache = Vec::new();
            return false;
        }

        log::info!(
            "chapter cache: loaded ch{} ({} bytes) into RAM",
            self.chapter,
            ch_size,
        );
        true
    }

    #[inline]
    pub(super) fn current_chapter_size(&self) -> u32 {
        self.chapter_size(self.chapter as usize)
    }
}

impl ReaderApp {
    pub(super) fn epub_init_opf(
        &mut self,
        shared: &mut crate::state::AppServices,
        k: &mut KernelHandle<'_>,
    ) -> crate::error::Result<()> {
        let name = self.name_copy();

        let mut opf_path_buf = [0u8; epub::OPF_PATH_CAP];
        let opf_path_len = if let Some(container_idx) = self.epub.zip.find("META-INF/container.xml")
        {
            let container_data =
                super::extract_zip_entry(k, name.as_str(), &self.epub.zip, container_idx).map_err(
                    |_| Error::new(ErrorKind::ReadFailed, "epub_init_opf: container read"),
                )?;
            let len = epub::parse_container(&container_data, &mut opf_path_buf).map_err(|_| {
                Error::new(ErrorKind::ParseFailed, "epub_init_opf: container parse")
            })?;
            drop(container_data);
            len
        } else {
            log::warn!("epub: no container.xml, scanning for .opf");
            epub::find_opf_in_zip(&self.epub.zip, &mut opf_path_buf)
                .map_err(|_| Error::new(ErrorKind::NotFound, "epub_init_opf: no .opf in zip"))?
        };

        let opf_path = core::str::from_utf8(&opf_path_buf[..opf_path_len])
            .map_err(|_| Error::new(ErrorKind::BadEncoding, "epub_init_opf: OPF path"))?;

        log::info!("epub: OPF at {}", opf_path);

        let opf_idx = self
            .epub
            .zip
            .find(opf_path)
            .or_else(|| self.epub.zip.find_icase(opf_path))
            .ok_or(Error::new(ErrorKind::NotFound, "epub_init_opf: OPF entry"))?;
        let opf_data = super::extract_zip_entry(k, name.as_str(), &self.epub.zip, opf_idx)
            .map_err(|_| Error::new(ErrorKind::ReadFailed, "epub_init_opf: OPF read"))?;

        let opf_dir = opf_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        epub::parse_opf(
            &opf_data,
            opf_dir,
            &self.epub.zip,
            &mut self.epub.meta,
            &mut self.epub.spine,
        )
        .map_err(|_| Error::new(ErrorKind::ParseFailed, "epub_init_opf: OPF parse"))?;

        // defer TOC to NeedToc to avoid stack overflow while OPF is live
        self.epub.toc_source = epub::find_toc_source(&opf_data, opf_dir, &self.epub.zip);
        #[cfg(feature = "picco")]
        let cover_index = epub::find_cover_image(&opf_data, opf_dir, &self.epub.zip);
        drop(opf_data);

        log::info!(
            "epub: \"{}\" by {} -- {} chapters",
            self.epub.meta.title_str(),
            self.epub.meta.author_str(),
            self.epub.spine.len()
        );

        let tlen = self.epub.meta.title_len as usize;
        if tlen > 0 {
            let mut n = tlen.min(self.title.len());
            while !self.epub.meta.title_str().is_char_boundary(n) {
                n -= 1;
            }
            self.title[..n].copy_from_slice(&self.epub.meta.title[..n]);
            self.title_len = n as u8;

            if let Err(e) = shared.library.record_title_by_name(
                k,
                name.as_str().as_bytes(),
                self.epub.meta.title_str().as_bytes(),
            ) {
                log::warn!("epub: failed to save title mapping: {}", e);
            }
        }

        self.epub.toc = None;
        #[cfg(feature = "picco")]
        {
            self.opening.card_dirty = true;
            self.prepare_opening_cover(cover_index, k);
        }

        Ok(())
    }

    pub(super) fn epub_index_chapter(&mut self) {
        self.reset_paging();
        // force reload; ch_cache may hold a different chapter's data
        // with the same byte count (try_cache_chapter only checks len)
        self.epub.ch_cache = Vec::new();
        self.file_size = self.epub.current_chapter_size();
        log::info!(
            "epub: index chapter {}/{} ({} bytes cached text)",
            self.epub.chapter + 1,
            self.epub.spine.len(),
            self.file_size,
        );
    }

    // run one step of background caching; async because CacheChapter
    // awaits cache_chapter_async which yields during deflate
    pub(super) async fn bg_cache_step(&mut self, k: &mut KernelHandle<'_>) {
        match self.epub.bg_cache {
            BgCacheState::CacheChapter if k.display_busy() => {}
            BgCacheState::CacheChapter => {
                let spine_len = self.epub.spine.len();

                // skip chapters already cached
                while (self.epub.cache_chapter as usize) < spine_len
                    && self.epub.ch_cached[self.epub.cache_chapter as usize]
                {
                    self.epub.cache_chapter += 1;
                }

                // priority: cache chapters adjacent to reading position
                // before continuing the sequential scan; forward/backward
                // nav stays instant
                let reading_ch = self.epub.chapter as usize;
                let name = self.name_copy();
                for &adj in &[reading_ch + 1, reading_ch.saturating_sub(1)] {
                    if adj < spine_len && adj != reading_ch && !self.epub.ch_cached[adj] {
                        log::info!(
                            "epub: priority cache ch{} (adjacent to ch{})",
                            adj,
                            reading_ch,
                        );
                        if let Err(e) = self.epub.cache_chapter_async(k, adj, name.as_str()).await {
                            log::warn!("epub: priority ch{} failed: {}", adj, e);
                        }
                    }
                }

                let ch = self.epub.cache_chapter as usize;
                if ch >= spine_len {
                    match self.epub.finish_cache(
                        k,
                        &self.title[..self.title_len as usize],
                        &self.filename[..self.filename_len],
                    ) {
                        Ok(()) => {}
                        Err(e) => {
                            log::warn!("bg: cache finalization failed: {}", e);
                            self.epub.bg_cache = BgCacheState::Idle;
                            return;
                        }
                    }
                    self.epub.img_cache_ch = self.epub.chapter;
                    self.epub.img_cache_offset = 0;
                    self.epub.img_scan_wrapped = false;
                    self.epub.bg_cache = BgCacheState::CacheImage;
                    return;
                }

                match self.epub.cache_chapter_async(k, ch, name.as_str()).await {
                    Ok(()) => {
                        self.epub.cache_chapter += 1;
                    }
                    Err(e) => {
                        log::warn!("bg: ch{} failed: {}, pausing cache", ch, e);
                        self.epub.bg_cache = BgCacheState::Idle;
                    }
                }
            }

            BgCacheState::CacheImage => {
                match self.epub_find_and_dispatch_image(k) {
                    Ok(true) => {
                        // worker busy: dispatched a small image, wait
                        // worker idle: decoded inline, scan next tick
                        if !work_queue::is_idle() {
                            self.epub.bg_cache = BgCacheState::WaitImage;
                        }
                    }
                    Ok(false) => self.epub.bg_cache = BgCacheState::Idle,
                    Err(e) => {
                        log::warn!("bg: image error: {}, continuing", e);
                        // stay in CacheImage; next tick scans for the next one
                    }
                }
            }
            BgCacheState::WaitImage => self.poll_image_wait(k),
            BgCacheState::Idle => {}
        }
    }
}
