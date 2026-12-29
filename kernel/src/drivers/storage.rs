// sd card file operations backed directly by embedded-sdmmc VolumeManager.

use core::ops::ControlFlow;

use embedded_sdmmc::{Mode, RawDirectory, RawFile};

use crate::drivers::sdcard::{SdStorage, SdStorageInner};
use crate::error::{Error, ErrorKind, Result};

pub const PULP_DIR: &str = ".pulp-settings";
pub const TITLE_CAP: usize = 64;

pub struct FileCursor<'a> {
    inner: &'a SdStorageInner,
    file: RawFile,
    parent_dir: Option<RawDirectory>,
    label: &'static str,
}

impl FileCursor<'_> {
    pub fn len(&self) -> Result<u32> {
        self.inner
            .mgr
            .file_length(self.file)
            .map_err(|_| Error::new(ErrorKind::OpenFile, self.label))
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    pub fn seek_start(&mut self, offset: u32) -> Result<()> {
        self.inner
            .mgr
            .file_seek_from_start(self.file, offset)
            .map_err(|_| Error::new(ErrorKind::SeekFailed, self.label))
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.inner
            .mgr
            .read(self.file, buf)
            .map_err(|_| Error::new(ErrorKind::ReadFailed, self.label))
    }

    pub fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> Result<usize> {
        self.seek_start(offset)?;
        self.read(buf)
    }
}

impl Drop for FileCursor<'_> {
    fn drop(&mut self) {
        let _ = self.inner.mgr.close_file(self.file);
        if let Some(dir) = self.parent_dir.take() {
            let _ = self.inner.mgr.close_dir(dir);
        }
    }
}

#[derive(Clone, Copy)]
pub struct DirEntry {
    pub name: [u8; 13],
    pub name_len: u8,
    pub size: u32,
    pub title: [u8; TITLE_CAP],
    pub title_len: u8,
}

impl DirEntry {
    pub const EMPTY: Self = Self {
        name: [0u8; 13],
        name_len: 0,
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
        let mut n = s.len().min(TITLE_CAP);
        if n < s.len() {
            while n > 0 && (s[n] & 0xC0) == 0x80 {
                n -= 1;
            }
        }
        for (dst, &b) in self.title[..n].iter_mut().zip(&s[..n]) {
            *dst = if matches!(b, b'\t' | b'\r' | b'\n') {
                b' '
            } else {
                b
            };
        }
        self.title_len = n as u8;
    }

    // write a humanized SFN into the title buffer as a soft fallback;
    // does not prevent the title scanner from resolving a real title
    pub fn humanize_sfn(&mut self) {
        if self.name_len == 0 || self.has_real_title() {
            return;
        }
        if let Some(n) = humanize_upper(&self.name[..self.name_len as usize], &mut self.title) {
            self.title_len = 0x80 | n;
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
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let ext = &name[dot + 1..];
    ext.len() == target.len() && ext.eq_ignore_ascii_case(target)
}

fn has_supported_ext(name: &[u8]) -> bool {
    ext_eq(name, b"TXT") || ext_eq(name, b"EPUB") || ext_eq(name, b"EPU") || ext_eq(name, b"MD")
}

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

fn inner(sd: &SdStorage) -> Result<&SdStorageInner> {
    sd.inner()
        .ok_or(Error::new(ErrorKind::NoCard, "storage::inner"))
}

fn with_dir<T>(
    sd: &SdStorage,
    dirname: &str,
    f: impl FnOnce(&SdStorageInner, RawDirectory) -> Result<T>,
) -> Result<T> {
    let inner = inner(sd)?;
    let dir = inner
        .mgr
        .open_dir_lfn(inner.root, dirname)
        .map_err(|_| Error::new(ErrorKind::OpenDir, "with_dir"))?;
    let res = f(inner, dir);
    let _ = inner.mgr.close_dir(dir);
    res
}

fn with_pulp_subdir<T>(
    sd: &SdStorage,
    sub: &str,
    f: impl FnOnce(&SdStorageInner, RawDirectory) -> Result<T>,
) -> Result<T> {
    with_dir(sd, PULP_DIR, |inner, pulp| {
        let dir = inner
            .mgr
            .open_dir(pulp, sub)
            .map_err(|_| Error::new(ErrorKind::OpenDir, "with_pulp_subdir"))?;
        let res = f(inner, dir);
        let _ = inner.mgr.close_dir(dir);
        res
    })
}

fn file_size_in(inner: &SdStorageInner, dir: RawDirectory, name: &str) -> Result<u32> {
    inner
        .mgr
        .find_directory_entry(dir, name)
        .map(|e| e.size)
        .map_err(|_| Error::new(ErrorKind::OpenFile, "file_size"))
}

fn read_chunk_in(
    inner: &SdStorageInner,
    dir: RawDirectory,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> Result<usize> {
    let file = inner
        .mgr
        .open_file_in_dir(dir, name, Mode::ReadOnly)
        .map_err(|_| Error::new(ErrorKind::OpenFile, "read_chunk"))?;
    let res = inner
        .mgr
        .file_seek_from_start(file, offset)
        .map_err(|_| Error::new(ErrorKind::SeekFailed, "read_chunk"))
        .and_then(|()| {
            inner
                .mgr
                .read(file, buf)
                .map_err(|_| Error::new(ErrorKind::ReadFailed, "read_chunk"))
        });
    let _ = inner.mgr.close_file(file);
    res
}

fn read_start_in(
    inner: &SdStorageInner,
    dir: RawDirectory,
    name: &str,
    buf: &mut [u8],
) -> Result<(u32, usize)> {
    let file = inner
        .mgr
        .open_file_in_dir(dir, name, Mode::ReadOnly)
        .map_err(|_| Error::new(ErrorKind::OpenFile, "read_start"))?;
    let size = inner.mgr.file_length(file).unwrap_or(0);
    let res = inner
        .mgr
        .read(file, buf)
        .map_err(|_| Error::new(ErrorKind::ReadFailed, "read_start"));
    let _ = inner.mgr.close_file(file);
    res.map(|n| (size, n))
}

fn write_mode_in(
    inner: &SdStorageInner,
    dir: RawDirectory,
    name: &str,
    data: &[u8],
    mode: Mode,
    label: &'static str,
) -> Result<()> {
    let file = inner
        .mgr
        .open_file_in_dir(dir, name, mode)
        .map_err(|_| Error::new(ErrorKind::OpenFile, label))?;
    let res = if data.is_empty() {
        Ok(())
    } else {
        inner
            .mgr
            .write(file, data)
            .map_err(|_| Error::new(ErrorKind::WriteFailed, label))
    };
    let close = inner
        .mgr
        .close_file(file)
        .map_err(|_| Error::new(ErrorKind::WriteFailed, label));
    res.and(close)
}

fn write_at_in(
    inner: &SdStorageInner,
    dir: RawDirectory,
    name: &str,
    offset: u32,
    data: &[u8],
    label: &'static str,
) -> Result<()> {
    let file = inner
        .mgr
        .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrAppend)
        .map_err(|_| Error::new(ErrorKind::OpenFile, label))?;
    let res = inner
        .mgr
        .file_seek_from_start(file, offset)
        .map_err(|_| Error::new(ErrorKind::SeekFailed, label))
        .and_then(|()| {
            inner
                .mgr
                .write(file, data)
                .map_err(|_| Error::new(ErrorKind::WriteFailed, label))
        });
    let close = inner
        .mgr
        .close_file(file)
        .map_err(|_| Error::new(ErrorKind::WriteFailed, label));
    res.and(close)
}

fn delete_in(inner: &SdStorageInner, dir: RawDirectory, name: &str) -> Result<()> {
    inner
        .mgr
        .delete_entry_in_dir(dir, name)
        .map_err(|_| Error::new(ErrorKind::DeleteFailed, "delete"))
}

fn open_cursor_in<'a>(
    inner: &'a SdStorageInner,
    dir: RawDirectory,
    parent_dir: Option<RawDirectory>,
    name: &str,
    label: &'static str,
) -> Result<FileCursor<'a>> {
    let file = match inner.mgr.open_file_in_dir(dir, name, Mode::ReadOnly) {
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

pub fn open_root_file_cursor<'a>(sd: &'a SdStorage, name: &str) -> Result<FileCursor<'a>> {
    let inner = inner(sd)?;
    open_cursor_in(inner, inner.root, None, name, "open_root_cursor")
}

pub fn open_file_cursor_in_pulp<'a>(sd: &'a SdStorage, name: &str) -> Result<FileCursor<'a>> {
    let inner = inner(sd)?;
    let dir = inner
        .mgr
        .open_dir_lfn(inner.root, PULP_DIR)
        .map_err(|_| Error::new(ErrorKind::OpenDir, "open_pulp_cursor"))?;
    open_cursor_in(inner, dir, Some(dir), name, "open_pulp_cursor")
}

// A file kept open while streaming so sequential reads/writes avoid rescanning
// the directory and walking the FAT chain on every block.
pub struct StreamFile<'a> {
    sd: &'a SdStorage,
    file: Option<RawFile>,
}

impl<'a> StreamFile<'a> {
    pub fn open_root(sd: &'a SdStorage, name: &str) -> Result<Self> {
        let inner = inner(sd)?;
        let file = inner
            .mgr
            .open_file_in_dir(inner.root, name, Mode::ReadOnly)
            .map_err(|_| Error::new(ErrorKind::OpenFile, "stream: open book"))?;
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    pub fn open_root_create(sd: &'a SdStorage, name: &str) -> Result<Self> {
        let inner = inner(sd)?;
        let file = inner
            .mgr
            .open_file_in_dir(inner.root, name, Mode::ReadWriteCreateOrTruncate)
            .map_err(|_| Error::new(ErrorKind::OpenFile, "stream: create root"))?;
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    pub fn open_pulp_rw(sd: &'a SdStorage, name: &str) -> Result<Self> {
        let file = with_dir(sd, PULP_DIR, |inner, dir| {
            inner
                .mgr
                .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrAppend)
                .map_err(|_| Error::new(ErrorKind::OpenFile, "stream: open cache"))
        })?;
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    pub fn open_pulp_create(sd: &'a SdStorage, name: &str) -> Result<Self> {
        let file = with_dir(sd, PULP_DIR, |inner, dir| {
            inner
                .mgr
                .open_file_in_dir(dir, name, Mode::ReadWriteCreateOrTruncate)
                .map_err(|_| Error::new(ErrorKind::OpenFile, "stream: create cache"))
        })?;
        Ok(Self {
            sd,
            file: Some(file),
        })
    }

    fn handle(&self) -> Result<(&'a SdStorageInner, RawFile)> {
        let inner = inner(self.sd)?;
        let file = self
            .file
            .ok_or(Error::new(ErrorKind::OpenFile, "stream: closed"))?;
        Ok((inner, file))
    }

    fn at(&self, offset: u32) -> Result<(&'a SdStorageInner, RawFile)> {
        let (inner, file) = self.handle()?;
        inner
            .mgr
            .file_seek_from_start(file, offset)
            .map_err(|_| Error::new(ErrorKind::SeekFailed, "stream: seek"))?;
        Ok((inner, file))
    }

    pub fn read_at(&mut self, offset: u32, buf: &mut [u8]) -> Result<usize> {
        let (inner, file) = self.at(offset)?;
        inner
            .mgr
            .read(file, buf)
            .map_err(|_| Error::new(ErrorKind::ReadFailed, "stream: read"))
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (inner, file) = self.handle()?;
        inner
            .mgr
            .write(file, data)
            .map_err(|_| Error::new(ErrorKind::WriteFailed, "stream: write"))
    }

    pub fn write_at(&mut self, offset: u32, data: &[u8]) -> Result<()> {
        let (inner, file) = self.at(offset)?;
        inner
            .mgr
            .write(file, data)
            .map_err(|_| Error::new(ErrorKind::WriteFailed, "stream: write"))
    }

    // Writers must close explicitly: this is where the new length is stored.
    pub fn close(mut self) -> Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let inner = inner(self.sd)?;
        inner
            .mgr
            .close_file(file)
            .map_err(|_| Error::new(ErrorKind::WriteFailed, "stream: close"))
    }
}

impl Drop for StreamFile<'_> {
    fn drop(&mut self) {
        let _ = self.close_inner();
    }
}

// root file operations

pub fn file_size(sd: &SdStorage, name: &str) -> Result<u32> {
    let inner = inner(sd)?;
    file_size_in(inner, inner.root, name)
}

pub fn read_file_chunk(sd: &SdStorage, name: &str, offset: u32, buf: &mut [u8]) -> Result<usize> {
    let inner = inner(sd)?;
    read_chunk_in(inner, inner.root, name, offset, buf)
}

pub fn read_file_start(sd: &SdStorage, name: &str, buf: &mut [u8]) -> Result<(u32, usize)> {
    let inner = inner(sd)?;
    read_start_in(inner, inner.root, name, buf)
}

pub fn write_file(sd: &SdStorage, name: &str, data: &[u8]) -> Result<()> {
    let inner = inner(sd)?;
    write_mode_in(
        inner,
        inner.root,
        name,
        data,
        Mode::ReadWriteCreateOrTruncate,
        "write",
    )
}

pub fn append_root_file(sd: &SdStorage, name: &str, data: &[u8]) -> Result<()> {
    let inner = inner(sd)?;
    write_mode_in(
        inner,
        inner.root,
        name,
        data,
        Mode::ReadWriteCreateOrAppend,
        "append",
    )
}

pub fn delete_file(sd: &SdStorage, name: &str) -> Result<()> {
    let inner = inner(sd)?;
    delete_in(inner, inner.root, name)
}

// directory listing

pub fn list_root_files(sd: &SdStorage, buf: &mut [DirEntry]) -> Result<usize> {
    let inner = inner(sd)?;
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
                    size: entry.size,
                    title: [0u8; TITLE_CAP],
                    title_len: 0,
                };
                count += 1;
            }
            ControlFlow::Continue(())
        })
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
}

// directory management

pub fn ensure_pulp_dir(sd: &SdStorage) -> Result<()> {
    let inner = inner(sd)?;
    if let Ok(dir) = inner.mgr.open_dir_lfn(inner.root, PULP_DIR) {
        let _ = inner.mgr.close_dir(dir);
        return Ok(());
    }
    match inner.mgr.make_dir_lfn_in_dir(inner.root, PULP_DIR, true) {
        Ok(()) | Err(embedded_sdmmc::Error::DirAlreadyExists) => Ok(()),
        Err(_) => Err(Error::new(ErrorKind::WriteFailed, "ensure_pulp_dir")),
    }
}

pub fn ensure_pulp_subdir(sd: &SdStorage, name: &str) -> Result<()> {
    with_dir(sd, PULP_DIR, |inner, pulp| {
        if let Ok(sub) = inner.mgr.open_dir(pulp, name) {
            let _ = inner.mgr.close_dir(sub);
            return Ok(());
        }
        match inner.mgr.make_dir_in_dir(pulp, name) {
            Ok(()) | Err(embedded_sdmmc::Error::DirAlreadyExists) => Ok(()),
            Err(_) => Err(Error::new(ErrorKind::WriteFailed, "ensure_pulp_subdir")),
        }
    })
}

// _PULP/ direct file operations

pub fn read_start_in_pulp(sd: &SdStorage, name: &str, buf: &mut [u8]) -> Result<(u32, usize)> {
    with_dir(sd, PULP_DIR, |inner, dir| {
        read_start_in(inner, dir, name, buf)
    })
}

pub fn read_chunk_in_pulp(
    sd: &SdStorage,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> Result<usize> {
    with_dir(sd, PULP_DIR, |inner, dir| {
        read_chunk_in(inner, dir, name, offset, buf)
    })
}

pub fn write_in_pulp(sd: &SdStorage, name: &str, data: &[u8]) -> Result<()> {
    with_dir(sd, PULP_DIR, |inner, dir| {
        write_mode_in(
            inner,
            dir,
            name,
            data,
            Mode::ReadWriteCreateOrTruncate,
            "write",
        )
    })
}

pub fn append_in_pulp(sd: &SdStorage, name: &str, data: &[u8]) -> Result<()> {
    with_dir(sd, PULP_DIR, |inner, dir| {
        write_mode_in(
            inner,
            dir,
            name,
            data,
            Mode::ReadWriteCreateOrAppend,
            "append",
        )
    })
}

pub fn write_at_in_pulp(sd: &SdStorage, name: &str, offset: u32, data: &[u8]) -> Result<()> {
    with_dir(sd, PULP_DIR, |inner, dir| {
        write_at_in(inner, dir, name, offset, data, "write_at")
    })
}

pub fn file_size_in_pulp(sd: &SdStorage, name: &str) -> Result<u32> {
    with_dir(sd, PULP_DIR, |inner, dir| file_size_in(inner, dir, name))
}

pub fn delete_in_pulp(sd: &SdStorage, name: &str) -> Result<()> {
    with_dir(sd, PULP_DIR, |inner, dir| delete_in(inner, dir, name))
}

// _PULP/<subdir>/ file operations

pub fn read_chunk_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    offset: u32,
    buf: &mut [u8],
) -> Result<usize> {
    with_pulp_subdir(sd, dir, |inner, sub| {
        read_chunk_in(inner, sub, name, offset, buf)
    })
}

pub fn write_in_pulp_subdir(sd: &SdStorage, dir: &str, name: &str, data: &[u8]) -> Result<()> {
    with_pulp_subdir(sd, dir, |inner, sub| {
        write_mode_in(
            inner,
            sub,
            name,
            data,
            Mode::ReadWriteCreateOrTruncate,
            "write",
        )
    })
}

pub fn append_in_pulp_subdir(sd: &SdStorage, dir: &str, name: &str, data: &[u8]) -> Result<()> {
    with_pulp_subdir(sd, dir, |inner, sub| {
        write_mode_in(
            inner,
            sub,
            name,
            data,
            Mode::ReadWriteCreateOrAppend,
            "append",
        )
    })
}

pub fn write_at_in_pulp_subdir(
    sd: &SdStorage,
    dir: &str,
    name: &str,
    offset: u32,
    data: &[u8],
) -> Result<()> {
    with_pulp_subdir(sd, dir, |inner, sub| {
        write_at_in(inner, sub, name, offset, data, "write_at_subdir")
    })
}

pub fn file_size_in_pulp_subdir(sd: &SdStorage, dir: &str, name: &str) -> Result<u32> {
    with_pulp_subdir(sd, dir, |inner, sub| file_size_in(inner, sub, name))
}

pub fn delete_in_pulp_subdir(sd: &SdStorage, dir: &str, name: &str) -> Result<()> {
    with_pulp_subdir(sd, dir, |inner, sub| delete_in(inner, sub, name))
}
