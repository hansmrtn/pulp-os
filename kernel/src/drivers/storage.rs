// sd card file operations
//
// all I/O through embedded-sdmmc AsyncVolumeManager; functions are
// synchronous, wrapping async ops with poll_once (SPI bus is blocking
// so every .await resolves immediately)
//
// returns the unified Error type (re-exported as StorageError for
// backward compat); apps receive it through KernelHandle

use core::cell::RefMut;
use core::ops::ControlFlow;

use embedded_sdmmc::{Mode, RawDirectory, RawFile};

use crate::drivers::sdcard::{SdStorage, SdStorageInner, poll_once};
use crate::error::{Error, ErrorKind};

pub const PULP_DIR: &str = "_PULP";
pub const TITLE_CAP: usize = 64;

// backward-compatible alias
pub type StorageError = Error;

pub struct FileCursor<'a> {
    inner: RefMut<'a, SdStorageInner>,
    file: RawFile,
    parent_dir: Option<RawDirectory>,
    label: &'static str,
}

impl FileCursor<'_> {
    pub fn len(&self) -> crate::error::Result<u32> {
        self.inner
            .mgr
            .file_length(self.file)
            .map_err(|_| Error::new(ErrorKind::OpenFile, self.label))
    }

    pub fn seek_start(&mut self, offset: u32) -> crate::error::Result<()> {
        self.inner
            .mgr
            .file_seek_from_start(self.file, offset)
            .map_err(|_| Error::new(ErrorKind::SeekFailed, self.label))
    }

    pub fn read(&mut self, buf: &mut [u8]) -> crate::error::Result<usize> {
        poll_once(async {
            self.inner
                .mgr
                .read(self.file, buf)
                .await
                .map_err(|_| Error::new(ErrorKind::ReadFailed, self.label))
        })
    }

    pub fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> crate::error::Result<usize> {
        self.seek_start(offset)?;
        self.read(buf)
    }

    fn close_inner(&mut self) {
        let _ = poll_once(async { self.inner.mgr.close_file(self.file).await });
        if let Some(dir) = self.parent_dir.take() {
            let _ = self.inner.mgr.close_dir(dir);
        }
    }
}

impl Drop for FileCursor<'_> {
    fn drop(&mut self) {
        self.close_inner();
    }
}

#[derive(Clone, Copy)]
pub struct DirEntry {
    pub name: [u8; 13],
    pub name_len: u8,
    pub is_dir: bool,
    pub size: u32,
    pub title: [u8; TITLE_CAP],
    pub title_len: u8,
}

impl DirEntry {
    pub const EMPTY: Self = Self {
        name: [0u8; 13],
        name_len: 0,
        is_dir: false,
        size: 0,
        title: [0u8; TITLE_CAP],
        title_len: 0,
    };

    pub fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }

    pub fn display_name(&self) -> &str {
        let len = (self.title_len & 0x7F) as usize;
        if len > 0 {
            core::str::from_utf8(&self.title[..len]).unwrap_or(self.name_str())
        } else {
            self.name_str()
        }
    }

    pub fn has_real_title(&self) -> bool {
        self.title_len > 0 && self.title_len & 0x80 == 0
    }

    pub fn set_title(&mut self, s: &[u8]) {
        let n = s.len().min(TITLE_CAP);
        self.title[..n].copy_from_slice(&s[..n]);
        self.title_len = n as u8;
    }

    // write a humanized SFN into the title buffer as a soft fallback;
    // does not prevent the title scanner from resolving a real title
    pub fn humanize_sfn(&mut self) {
        if self.name_len == 0 || self.has_real_title() {
            return;
        }
        if let Some(n) = humanize_upper(&self.name[..self.name_len as usize], &mut self.title) {
            self.title_len = 0x80 | n as u8;
        }
    }
}

pub struct DirPage {
    pub total: usize,
    pub count: usize,
}

/// Capitalize first letter, lowercase the rest of an all-uppercase name.
/// Returns Some(len) if the name was all-uppercase; None otherwise.
pub fn humanize_upper(src: &[u8], dst: &mut [u8]) -> Option<u8> {
    if src.is_empty() || src.iter().any(|&b| b.is_ascii_lowercase()) {
        return None;
    }
    let n = src.len().min(dst.len());
    for i in 0..n {
        dst[i] = if i == 0 {
            src[i]
        } else {
            src[i].to_ascii_lowercase()
        };
    }
    Some(n as u8)
}

fn ext_eq(name: &[u8], target: &[u8]) -> bool {
    let dot = match name.iter().rposition(|&b| b == b'.') {
        Some(p) => p,
        None => return false,
    };
    let ext = &name[dot + 1..];
    ext.len() == target.len() && ext.eq_ignore_ascii_case(target)
}

fn has_supported_ext(name: &[u8]) -> bool {
    ext_eq(name, b"TXT") || ext_eq(name, b"EPUB") || ext_eq(name, b"EPU") || ext_eq(name, b"MD")
}

// build "NAME.EXT" bytes from a ShortFileName

fn sfn_to_bytes(name: &embedded_sdmmc::ShortFileName, out: &mut [u8; 13]) -> u8 {
    let base = name.base_name();
    let ext = name.extension();
    let mut pos = 0usize;
    let blen = base.len().min(8);
    out[..blen].copy_from_slice(&base[..blen]);
    pos += blen;
    if !ext.is_empty() {
        out[pos] = b'.';
        pos += 1;
        let elen = ext.len().min(3);
        out[pos..pos + elen].copy_from_slice(&ext[..elen]);
        pos += elen;
    }
    pos as u8
}

// file-operation macros; each evaluates to Result<T, Error>
// none use ? internally so caller cleanup is never bypassed

macro_rules! op_file_size {
    ($inner:expr, $dir:expr, $name:expr) => {
        $inner
            .mgr
            .find_directory_entry($dir, $name)
            .await
            .map(|e| e.size)
            .map_err(|_| Error::new(ErrorKind::OpenFile, "file_size"))
    };
}

macro_rules! op_read_chunk {
    ($inner:expr, $dir:expr, $name:expr, $offset:expr, $buf:expr) => {
        match $inner
            .mgr
            .open_file_in_dir($dir, $name, Mode::ReadOnly)
            .await
        {
            Err(_) => Err(Error::new(ErrorKind::OpenFile, "read_chunk")),
            Ok(file) => {
                let result = match $inner.mgr.file_seek_from_start(file, $offset) {
                    Ok(()) => $inner
                        .mgr
                        .read(file, $buf)
                        .await
                        .map_err(|_| Error::new(ErrorKind::ReadFailed, "read_chunk")),
                    Err(_) => Err(Error::new(ErrorKind::SeekFailed, "read_chunk")),
                };
                let _ = $inner.mgr.close_file(file).await;
                result
            }
        }
    };
}

macro_rules! op_read_start {
    ($inner:expr, $dir:expr, $name:expr, $buf:expr) => {
        match $inner
            .mgr
            .open_file_in_dir($dir, $name, Mode::ReadOnly)
            .await
        {
            Err(_) => Err(Error::new(ErrorKind::OpenFile, "read_start")),
            Ok(file) => {
                let size = $inner.mgr.file_length(file).unwrap_or(0);
                let result = $inner
                    .mgr
                    .read(file, $buf)
                    .await
                    .map_err(|_| Error::new(ErrorKind::ReadFailed, "read_start"));
                let _ = $inner.mgr.close_file(file).await;
                result.map(|n| (size, n))
            }
        }
    };
}

macro_rules! op_write_mode {
    ($inner:expr, $dir:expr, $name:expr, $data:expr, $mode:expr, $label:expr) => {
        match $inner.mgr.open_file_in_dir($dir, $name, $mode).await {
            Err(_) => Err(Error::new(ErrorKind::OpenFile, $label)),
            Ok(file) => {
                let result = if ($data).is_empty() {
                    Ok(())
                } else {
                    $inner
                        .mgr
                        .write(file, $data)
                        .await
                        .map_err(|_| Error::new(ErrorKind::WriteFailed, $label))
                };
                let close_result = $inner
                    .mgr
                    .close_file(file)
                    .await
                    .map_err(|_| Error::new(ErrorKind::WriteFailed, $label));
                match (result, close_result) {
                    (Err(e), _) => Err(e),
                    (Ok(()), Err(e)) => Err(e),
                    (Ok(()), Ok(())) => Ok(()),
                }
            }
        }
    };
}

macro_rules! op_delete {
    ($inner:expr, $dir:expr, $name:expr) => {{
        $inner
            .mgr
            .delete_entry_in_dir($dir, $name)
            .await
            .map_err(|_| Error::new(ErrorKind::DeleteFailed, "delete"))
    }};
}

// dir-scoping macros; open subdir, execute body, close handle

macro_rules! in_dir {
    ($inner:expr, $dirname:expr, |$dir:ident| $body:expr) => {
        match $inner.mgr.open_dir($inner.root, $dirname).await {
            Err(_) => Err(Error::new(ErrorKind::OpenDir, "in_dir")),
            Ok($dir) => {
                let _r = $body;
                let _ = $inner.mgr.close_dir($dir);
                _r
            }
        }
    };
}

macro_rules! in_subdir {
    ($inner:expr, $d1:expr, $d2:expr, |$dir:ident| $body:expr) => {
        match $inner.mgr.open_dir($inner.root, $d1).await {
            Err(_) => Err(Error::new(ErrorKind::OpenDir, "in_subdir")),
            Ok(_mid) => match $inner.mgr.open_dir(_mid, $d2).await {
                Err(_) => {
                    let _ = $inner.mgr.close_dir(_mid);
                    Err(Error::new(ErrorKind::OpenDir, "in_subdir"))
                }
                Ok($dir) => {
                    let _r = $body;
                    let _ = $inner.mgr.close_dir($dir);
                    let _ = $inner.mgr.close_dir(_mid);
                    _r
                }
            },
        }
    };
}

fn borrow(sd: &SdStorage) -> core::result::Result<core::cell::RefMut<'_, SdStorageInner>, Error> {
    sd.borrow_inner()
        .ok_or(Error::new(ErrorKind::NoCard, "storage::borrow"))
}

fn open_file_cursor_in_dir<'a>(
    mut inner: RefMut<'a, SdStorageInner>,
    dir: RawDirectory,
    parent_dir: Option<RawDirectory>,
    name: &str,
    label: &'static str,
) -> crate::error::Result<FileCursor<'a>> {
    let file =
        match poll_once(async { inner.mgr.open_file_in_dir(dir, name, Mode::ReadOnly).await }) {
            Ok(file) => file,
            Err(_) => {
                if let Some(parent) = parent_dir {
                    let _ = inner.mgr.close_dir(parent);
                }
                return Err(Error::new(ErrorKind::OpenFile, label));
            }
        };

    Ok(FileCursor {
        inner,
        file,
        parent_dir,
        label,
    })
}

pub fn open_root_file_cursor<'a>(
    sd: &'a SdStorage,
    name: &str,
) -> crate::error::Result<FileCursor<'a>> {
    let inner = borrow(sd)?;
    let root = inner.root;
    open_file_cursor_in_dir(inner, root, None, name, "open_root_cursor")
}

pub fn open_file_cursor_in_pulp<'a>(
    sd: &'a SdStorage,
    name: &str,
) -> crate::error::Result<FileCursor<'a>> {
    let mut inner = borrow(sd)?;
    let root = inner.root;
    let dir = match poll_once(async { inner.mgr.open_dir(root, PULP_DIR).await }) {
        Ok(dir) => dir,
        Err(_) => return Err(Error::new(ErrorKind::OpenDir, "open_pulp_cursor")),
    };
    open_file_cursor_in_dir(inner, dir, Some(dir), name, "open_pulp_cursor")
}

// A file kept open while streaming. Unlike FileCursor it borrows the card only
// for the duration of each call, so it can be held across await points; other
// files stay usable. Reopening per block would rescan the directory, walk the
// FAT chain and rewrite the directory entry every time.
pub struct StreamFile<'a> {
    sd: &'a SdStorage,
    file: Option<RawFile>,
}

impl<'a> StreamFile<'a> {
    pub fn open_root(sd: &'a SdStorage, name: &str) -> crate::error::Result<Self> {
        let mut inner = borrow(sd)?;
        let root = inner.root;
        let file = poll_once(inner.mgr.open_file_in_dir(root, name, Mode::ReadOnly))
            .map_err(|_| Error::new(ErrorKind::OpenFile, "stream: open book"))?;
        drop(inner);
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    pub fn open_pulp_rw(sd: &'a SdStorage, name: &str) -> crate::error::Result<Self> {
        let file = poll_once(async {
            let mut guard = borrow(sd)?;
            let inner = &mut *guard;
            in_dir!(inner, PULP_DIR, |dir| inner
                .mgr
                .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrAppend)
                .await
                .map_err(|_| Error::new(
                    ErrorKind::OpenFile,
                    "stream: open cache"
                )))
        })?;
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    fn at(&self, offset: u32) -> crate::error::Result<(RefMut<'a, SdStorageInner>, RawFile)> {
        let mut inner = borrow(self.sd)?;
        let file = self
            .file
            .ok_or(Error::new(ErrorKind::OpenFile, "stream: closed"))?;
        inner
            .mgr
            .file_seek_from_start(file, offset)
            .map_err(|_| Error::new(ErrorKind::SeekFailed, "stream: seek"))?;
        Ok((inner, file))
    }

    pub fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> crate::error::Result<usize> {
        let (mut inner, file) = self.at(offset)?;
        poll_once(inner.mgr.read(file, buf))
            .map_err(|_| Error::new(ErrorKind::ReadFailed, "stream: read"))
    }

    pub fn write_at(&mut self, offset: u32, data: &[u8]) -> crate::error::Result<()> {
        let (mut inner, file) = self.at(offset)?;
        poll_once(inner.mgr.write(file, data))
            .map_err(|_| Error::new(ErrorKind::WriteFailed, "stream: write"))
    }

    // Writers must close explicitly: this is where the new length is stored.
    pub fn close(mut self) -> crate::error::Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> crate::error::Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let mut inner = borrow(self.sd)?;
        poll_once(inner.mgr.close_file(file))
            .map_err(|_| Error::new(ErrorKind::WriteFailed, "stream: close"))
    }
}

impl Drop for StreamFile<'_> {
    fn drop(&mut self) {
        let _ = self.close_inner();
    }
}

// root file operations

pub fn file_size(sd: &SdStorage, name: &str) -> crate::error::Result<u32> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_file_size!(inner, inner.root, name)
    })
}

pub fn read_file_chunk(
    sd: &SdStorage,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> crate::error::Result<usize> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_read_chunk!(inner, inner.root, name, offset, buf)
    })
}

pub fn read_file_start(
    sd: &SdStorage,
    name: &str,
    buf: &mut [u8],
) -> crate::error::Result<(u32, usize)> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_read_start!(inner, inner.root, name, buf)
    })
}

pub fn write_file(sd: &SdStorage, name: &str, data: &[u8]) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_write_mode!(
            inner,
            inner.root,
            name,
            data,
            Mode::ReadWriteCreateOrTruncate,
            "write"
        )
    })
}

pub fn append_root_file(sd: &SdStorage, name: &str, data: &[u8]) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_write_mode!(
            inner,
            inner.root,
            name,
            data,
            Mode::ReadWriteCreateOrAppend,
            "append"
        )
    })
}

pub fn delete_file(sd: &SdStorage, name: &str) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        op_delete!(inner, inner.root, name)
    })
}

// directory listing

pub fn list_root_files(sd: &SdStorage, buf: &mut [DirEntry]) -> crate::error::Result<usize> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;

        let mut count = 0usize;
        let mut total = 0usize;

        inner
            .mgr
            .iterate_dir(inner.root, |entry| {
                if entry.attributes.is_volume() || entry.attributes.is_directory() {
                    return ControlFlow::Continue(());
                }

                let mut name_buf = [0u8; 13];
                let name_len = sfn_to_bytes(&entry.name, &mut name_buf);
                let sfn = &name_buf[..name_len as usize];

                if sfn.is_empty() || sfn[0] == b'.' || sfn[0] == b'_' {
                    return ControlFlow::Continue(());
                }
                if !has_supported_ext(sfn) {
                    return ControlFlow::Continue(());
                }

                total += 1;

                if count < buf.len() {
                    buf[count] = DirEntry {
                        name: name_buf,
                        name_len,
                        is_dir: false,
                        size: entry.size,
                        title: [0u8; TITLE_CAP],
                        title_len: 0,
                    };
                    count += 1;
                }
                ControlFlow::Continue(())
            })
            .await
            .map_err(|_| Error::new(ErrorKind::ReadFailed, "list_root_files"))?;

        if total > count {
            log::warn!(
                "dir: {} supported files on SD, only {} fit in buffer (max {})",
                total,
                count,
                buf.len(),
            );
        }
        Ok(count)
    })
}

// directory management

pub fn ensure_dir(sd: &SdStorage, name: &str) -> crate::error::Result<()> {
    // two poll_once calls so the large make_dir future never shares
    // a stack frame with open_dir, halving peak stack usage
    let exists = poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        match inner.mgr.open_dir(inner.root, name).await {
            Ok(dir) => {
                let _ = inner.mgr.close_dir(dir);
                Ok::<_, Error>(true)
            }
            Err(_) => Ok(false),
        }
    })?;

    if exists {
        return Ok(());
    }

    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        match inner.mgr.make_dir_in_dir(inner.root, name).await {
            Ok(()) => Ok(()),
            Err(embedded_sdmmc::Error::DirAlreadyExists) => Ok(()),
            Err(_) => Err(Error::new(ErrorKind::WriteFailed, "ensure_dir")),
        }
    })
}

// single-directory file operations

pub fn write_file_in_dir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_write_mode!(
            inner,
            dir_h,
            name,
            data,
            Mode::ReadWriteCreateOrTruncate,
            "write"
        ))
    })
}

pub fn append_file_in_dir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_write_mode!(
            inner,
            dir_h,
            name,
            data,
            Mode::ReadWriteCreateOrAppend,
            "append"
        ))
    })
}

pub fn read_file_chunk_in_dir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> crate::error::Result<usize> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_read_chunk!(
            inner, dir_h, name, offset, buf
        ))
    })
}

pub fn read_file_start_in_dir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    buf: &mut [u8],
) -> crate::error::Result<(u32, usize)> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_read_start!(inner, dir_h, name, buf))
    })
}

pub fn file_size_in_dir(sd: &SdStorage, dir: &str, name: &str) -> crate::error::Result<u32> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_file_size!(inner, dir_h, name))
    })
}

pub fn delete_file_in_dir(sd: &SdStorage, dir: &str, name: &str) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, dir, |dir_h| op_delete!(inner, dir_h, name))
    })
}

// async boot path (runs inside the real executor)

pub async fn ensure_pulp_dir_async(sd: &SdStorage) -> crate::error::Result<()> {
    ensure_dir(sd, PULP_DIR)
}

// _PULP subdirectory operations

pub fn ensure_pulp_subdir(sd: &SdStorage, name: &str) -> crate::error::Result<()> {
    let exists = poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, PULP_DIR, |pulp_h| {
            match inner.mgr.open_dir(pulp_h, name).await {
                Ok(sub) => {
                    let _ = inner.mgr.close_dir(sub);
                    Ok::<_, Error>(true)
                }
                Err(_) => Ok(false),
            }
        })
    })?;

    if exists {
        return Ok(());
    }

    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, PULP_DIR, |pulp_h| {
            match inner.mgr.make_dir_in_dir(pulp_h, name).await {
                Ok(()) => Ok::<_, Error>(()),
                Err(embedded_sdmmc::Error::DirAlreadyExists) => Ok(()),
                Err(_) => Err(Error::new(ErrorKind::WriteFailed, "ensure_pulp_subdir")),
            }
        })
    })
}

pub fn write_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| op_write_mode!(
            inner,
            sub_h,
            name,
            data,
            Mode::ReadWriteCreateOrTruncate,
            "write"
        ))
    })
}

pub fn append_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| op_write_mode!(
            inner,
            sub_h,
            name,
            data,
            Mode::ReadWriteCreateOrAppend,
            "append"
        ))
    })
}

pub fn write_at_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    offset: u32,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| {
            match inner
                .mgr
                .open_file_in_dir(sub_h, name, Mode::ReadWriteCreateOrAppend)
                .await
            {
                Err(_) => Err(Error::new(ErrorKind::OpenFile, "write_at_subdir")),
                Ok(file) => {
                    let result = match inner.mgr.file_seek_from_start(file, offset) {
                        Ok(()) => inner
                            .mgr
                            .write(file, data)
                            .await
                            .map_err(|_| Error::new(ErrorKind::WriteFailed, "write_at_subdir")),
                        Err(_) => Err(Error::new(ErrorKind::SeekFailed, "write_at_subdir")),
                    };
                    let close_result = inner
                        .mgr
                        .close_file(file)
                        .await
                        .map_err(|_| Error::new(ErrorKind::WriteFailed, "write_at_subdir"));
                    match (result, close_result) {
                        (Err(e), _) => Err(e),
                        (Ok(()), Err(e)) => Err(e),
                        (Ok(()), Ok(())) => Ok(()),
                    }
                }
            }
        })
    })
}

pub fn read_chunk_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> crate::error::Result<usize> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| op_read_chunk!(
            inner, sub_h, name, offset, buf
        ))
    })
}

pub fn file_size_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
) -> crate::error::Result<u32> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| op_file_size!(
            inner, sub_h, name
        ))
    })
}

pub fn delete_in_pulp_subdir(sd: &SdStorage, dir: &str, name: &str) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_subdir!(inner, PULP_DIR, dir, |sub_h| op_delete!(inner, sub_h, name))
    })
}

// _PULP/ direct file operations (cache files live directly in _PULP/)

pub fn read_chunk_in_pulp(
    sd: &SdStorage,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> crate::error::Result<usize> {
    read_file_chunk_in_dir(sd, PULP_DIR, name, offset, buf)
}

pub fn write_in_pulp(sd: &SdStorage, name: &str, data: &[u8]) -> crate::error::Result<()> {
    write_file_in_dir(sd, PULP_DIR, name, data)
}

pub fn append_in_pulp(sd: &SdStorage, name: &str, data: &[u8]) -> crate::error::Result<()> {
    append_file_in_dir(sd, PULP_DIR, name, data)
}

pub fn file_size_in_pulp(sd: &SdStorage, name: &str) -> crate::error::Result<u32> {
    file_size_in_dir(sd, PULP_DIR, name)
}

pub fn delete_in_pulp(sd: &SdStorage, name: &str) -> crate::error::Result<()> {
    delete_file_in_dir(sd, PULP_DIR, name)
}

// seek+write: open existing file, seek to offset, write data, close
// used to update the chapter offset table after all chapters are appended
pub fn write_at_in_pulp(
    sd: &SdStorage,
    name: &str,
    offset: u32,
    data: &[u8],
) -> crate::error::Result<()> {
    poll_once(async {
        let mut guard = borrow(sd)?;
        let inner = &mut *guard;
        in_dir!(inner, PULP_DIR, |dir_h| {
            match inner
                .mgr
                .open_file_in_dir(dir_h, name, Mode::ReadWriteCreateOrAppend)
                .await
            {
                Err(_) => Err(Error::new(ErrorKind::OpenFile, "write_at")),
                Ok(file) => {
                    let result = match inner.mgr.file_seek_from_start(file, offset) {
                        Ok(()) => inner
                            .mgr
                            .write(file, data)
                            .await
                            .map_err(|_| Error::new(ErrorKind::WriteFailed, "write_at")),
                        Err(_) => Err(Error::new(ErrorKind::SeekFailed, "write_at")),
                    };
                    let close_result = inner
                        .mgr
                        .close_file(file)
                        .await
                        .map_err(|_| Error::new(ErrorKind::WriteFailed, "write_at"));
                    match (result, close_result) {
                        (Err(e), _) => Err(e),
                        (Ok(()), Err(e)) => Err(e),
                        (Ok(()), Ok(())) => Ok(()),
                    }
                }
            }
        })
    })
}
