// kernel handle: synchronous syscall boundary for apps
//
// every storage method calls a single storage::* function and returns
// the unified Error result; apps call these directly

use crate::drivers::battery::Reading;
use crate::drivers::sdcard::SdStorage;
use crate::drivers::storage::{self, DirEntry, StreamFile};
use crate::error::Result;
use crate::kernel::wake::uptime_secs;

pub struct ReadCursor<'a> {
    inner: storage::FileCursor<'a>,
}

impl ReadCursor<'_> {
    #[inline]
    pub fn len(&self) -> Result<u32> {
        self.inner.len()
    }

    #[inline]
    pub fn is_empty(&self) -> Result<bool> {
        self.inner.is_empty()
    }

    #[inline]
    pub fn seek_start(&mut self, offset: u32) -> Result<()> {
        self.inner.seek_start(offset)
    }

    #[inline]
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.inner.read(buf)
    }

    #[inline]
    pub fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> Result<usize> {
        self.inner.read_at(offset, buf)
    }
}

// synchronous API surface for apps
//
// borrows only storage, so background work can keep running while the
// scheduler watches the display
pub struct KernelHandle<'k> {
    sd: &'k SdStorage,
    sd_ok: bool,
    battery: Reading,
    clock_utc: Option<crate::drivers::rtc_clock::ClockTime>,
    display_busy: bool,
}

impl<'k> KernelHandle<'k> {
    pub(crate) fn new(
        sd: &'k SdStorage,
        sd_ok: bool,
        battery: Reading,
        clock_utc: Option<crate::drivers::rtc_clock::ClockTime>,
    ) -> Self {
        Self {
            sd,
            sd_ok,
            battery,
            clock_utc,
            display_busy: false,
        }
    }

    pub fn clock_utc(&self) -> Option<crate::drivers::rtc_clock::ClockTime> {
        self.clock_utc
    }

    pub(crate) fn while_display_busy(mut self) -> Self {
        self.display_busy = true;
        self
    }

    // True while a waveform is running. Work started now is dropped when it
    // ends, so long uninterruptible jobs should wait.
    pub fn display_busy(&self) -> bool {
        self.display_busy
    }

    pub fn stream_book(&self, name: &str) -> Result<StreamFile<'k>> {
        StreamFile::open_root(self.sd, name)
    }

    pub fn stream_cache(&self, name: &str) -> Result<StreamFile<'k>> {
        StreamFile::open_pulp_rw(self.sd, name)
    }

    pub fn stream_cache_create(&self, name: &str) -> Result<StreamFile<'k>> {
        StreamFile::open_pulp_create(self.sd, name)
    }

    pub fn with_file_cursor<F, R>(&mut self, name: &str, f: F) -> Result<R>
    where
        F: FnOnce(&mut ReadCursor<'_>) -> Result<R>,
    {
        let cursor = storage::open_root_file_cursor(self.sd, name)?;
        let mut cursor = ReadCursor { inner: cursor };
        f(&mut cursor)
    }

    pub fn with_cache_cursor<F, R>(&mut self, name: &str, f: F) -> Result<R>
    where
        F: FnOnce(&mut ReadCursor<'_>) -> Result<R>,
    {
        let cursor = storage::open_file_cursor_in_pulp(self.sd, name)?;
        let mut cursor = ReadCursor { inner: cursor };
        f(&mut cursor)
    }

    // root storage primitives

    #[inline]
    pub fn file_size(&mut self, name: &str) -> Result<u32> {
        storage::file_size(self.sd, name)
    }

    #[inline]
    pub fn read_chunk(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<usize> {
        storage::read_file_chunk(self.sd, name, offset, buf)
    }

    #[inline]
    pub fn read_file_start(&mut self, name: &str, buf: &mut [u8]) -> Result<(u32, usize)> {
        storage::read_file_start(self.sd, name, buf)
    }

    #[inline]
    pub fn delete_file(&mut self, name: &str) -> Result<()> {
        storage::delete_file(self.sd, name)
    }

    #[inline]
    pub fn list_root_files(&mut self, buf: &mut [DirEntry]) -> Result<usize> {
        storage::list_root_files(self.sd, buf)
    }

    // .pulp-settings/ direct file ops (settings, bookmarks, titles, v3 book caches)

    #[inline]
    pub fn read_app_data_start(&mut self, name: &str, buf: &mut [u8]) -> Result<(u32, usize)> {
        storage::read_start_in_pulp(self.sd, name, buf)
    }

    #[inline]
    pub fn write_app_data(&mut self, name: &str, data: &[u8]) -> Result<()> {
        storage::write_in_pulp(self.sd, name, data)
    }

    #[inline]
    pub fn read_cache_chunk(&mut self, name: &str, offset: u32, buf: &mut [u8]) -> Result<usize> {
        storage::read_chunk_in_pulp(self.sd, name, offset, buf)
    }

    #[inline]
    pub fn write_cache(&mut self, name: &str, data: &[u8]) -> Result<()> {
        storage::write_in_pulp(self.sd, name, data)
    }

    #[inline]
    pub fn append_cache(&mut self, name: &str, data: &[u8]) -> Result<()> {
        storage::append_in_pulp(self.sd, name, data)
    }

    #[inline]
    pub fn write_cache_at(&mut self, name: &str, offset: u32, data: &[u8]) -> Result<()> {
        storage::write_at_in_pulp(self.sd, name, offset, data)
    }

    #[inline]
    pub fn delete_cache(&mut self, name: &str) -> Result<()> {
        storage::delete_in_pulp(self.sd, name)
    }

    #[inline]
    pub fn cache_file_size(&mut self, name: &str) -> Result<u32> {
        storage::file_size_in_pulp(self.sd, name)
    }

    // .pulp-settings/<subdir>/ file ops (per-book images, covers, marks)

    #[inline]
    pub fn ensure_app_subdir(&mut self, dir: &str) -> Result<()> {
        storage::ensure_pulp_subdir(self.sd, dir)
    }

    #[inline]
    pub fn read_app_subdir_chunk(
        &mut self,
        dir: &str,
        name: &str,
        offset: u32,
        buf: &mut [u8],
    ) -> Result<usize> {
        storage::read_chunk_in_pulp_subdir(self.sd, dir, name, offset, buf)
    }

    #[inline]
    pub fn write_app_subdir(&mut self, dir: &str, name: &str, data: &[u8]) -> Result<()> {
        storage::write_in_pulp_subdir(self.sd, dir, name, data)
    }

    #[inline]
    pub fn append_app_subdir(&mut self, dir: &str, name: &str, data: &[u8]) -> Result<()> {
        storage::append_in_pulp_subdir(self.sd, dir, name, data)
    }

    #[inline]
    pub fn write_app_subdir_at(
        &mut self,
        dir: &str,
        name: &str,
        offset: u32,
        data: &[u8],
    ) -> Result<()> {
        storage::write_at_in_pulp_subdir(self.sd, dir, name, offset, data)
    }

    #[inline]
    pub fn file_size_app_subdir(&mut self, dir: &str, name: &str) -> Result<u32> {
        storage::file_size_in_pulp_subdir(self.sd, dir, name)
    }

    #[inline]
    pub fn delete_app_subdir(&mut self, dir: &str, name: &str) -> Result<()> {
        storage::delete_in_pulp_subdir(self.sd, dir, name)
    }

    // system info (sync, no I/O)

    #[inline]
    pub fn battery(&self) -> Reading {
        self.battery
    }

    #[inline]
    pub fn uptime_secs(&self) -> u32 {
        uptime_secs()
    }

    #[inline]
    pub fn sd_ok(&self) -> bool {
        self.sd_ok
    }
}
