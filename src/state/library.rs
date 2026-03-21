use crate::drivers::storage::{DirEntry, DirPage};
use crate::error::{Error, ErrorKind, Result};
use crate::kernel::KernelHandle;

const MAX_DIR_ENTRIES: usize = 128;
pub const TITLES_FILE: &str = "TITLES.BIN";

pub struct LibraryIndex {
    entries: [DirEntry; MAX_DIR_ENTRIES],
    count: usize,
    valid: bool,
}

impl Default for LibraryIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryIndex {
    pub const fn new() -> Self {
        Self {
            entries: [DirEntry::EMPTY; MAX_DIR_ENTRIES],
            count: 0,
            valid: false,
        }
    }

    pub fn ensure_loaded(&mut self, k: &mut KernelHandle<'_>) -> Result<()> {
        if self.valid {
            return Ok(());
        }

        let count = k.list_root_files(&mut self.entries)?;
        self.count = count;
        sort_entries(&mut self.entries, self.count);
        self.load_titles(k)?;
        for i in 0..self.count {
            self.entries[i].humanize_sfn();
        }
        self.valid = true;
        Ok(())
    }

    fn load_titles(&mut self, k: &mut KernelHandle<'_>) -> Result<()> {
        let size = match k.app_data_size(TITLES_FILE) {
            Ok(size) if size > 0 => size,
            _ => return Ok(()),
        };

        let mut buf = [0u8; 512];
        let mut line = [0u8; 128];
        let mut line_len = 0usize;
        let mut offset = 0u32;

        while offset < size {
            let want = (size - offset).min(buf.len() as u32) as usize;
            let n = k.read_app_data_chunk(TITLES_FILE, offset, &mut buf[..want])?;
            if n == 0 {
                break;
            }
            offset += n as u32;

            for &b in &buf[..n] {
                if b == b'\n' {
                    if line_len > 0 {
                        self.apply_title_line(&line[..line_len]);
                        line_len = 0;
                    }
                    continue;
                }

                if line_len < line.len() {
                    line[line_len] = b;
                    line_len += 1;
                }
            }
        }

        if line_len > 0 {
            self.apply_title_line(&line[..line_len]);
        }

        Ok(())
    }

    fn apply_title_line(&mut self, line: &[u8]) {
        let tab_pos = match line.iter().position(|&b| b == b'\t') {
            Some(p) => p,
            None => return,
        };
        let file_part = &line[..tab_pos];
        let title_part = &line[tab_pos + 1..];
        if title_part.is_empty() {
            return;
        }

        let file_str = match core::str::from_utf8(file_part) {
            Ok(s) => s,
            Err(_) => return,
        };

        for i in 0..self.count {
            if self.entries[i].name_str().eq_ignore_ascii_case(file_str) {
                self.entries[i].set_title(title_part);
                break;
            }
        }
    }

    pub fn page(
        &mut self,
        k: &mut KernelHandle<'_>,
        offset: usize,
        buf: &mut [DirEntry],
    ) -> Result<DirPage> {
        self.ensure_loaded(k)?;
        let total = self.count;
        let start = offset.min(total);
        let end = (start + buf.len()).min(total);
        let count = end - start;
        buf[..count].clone_from_slice(&self.entries[start..end]);
        Ok(DirPage { total, count })
    }

    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    pub fn next_untitled_epub(&self, from: usize) -> Option<(usize, [u8; 13], u8)> {
        for i in from..self.count {
            let e = &self.entries[i];
            if e.has_real_title() || e.is_dir {
                continue;
            }
            let name = e.name_str().as_bytes();
            if name.len() >= 5
                && name[name.len() - 5..name.len() - 4] == [b'.']
                && name[name.len() - 4..].eq_ignore_ascii_case(b"EPUB")
            {
                return Some((i, e.name, e.name_len));
            }
        }
        None
    }

    pub fn find_title(&self, filename: &[u8]) -> Option<(&[u8], u8)> {
        let name = match core::str::from_utf8(filename) {
            Ok(s) => s,
            Err(_) => return None,
        };
        for i in 0..self.count {
            let e = &self.entries[i];
            if e.name_str().eq_ignore_ascii_case(name) {
                let len = (e.title_len & 0x7F) as usize;
                if len > 0 {
                    return Some((&e.title[..len], len as u8));
                }
                return None;
            }
        }
        None
    }

    pub fn record_title(
        &mut self,
        k: &mut KernelHandle<'_>,
        index: usize,
        title: &[u8],
    ) -> Result<()> {
        if index >= self.count {
            return Err(Error::new(ErrorKind::NotFound, "record_title"));
        }
        self.entries[index].set_title(title);
        self.rewrite_titles(k)
    }

    pub fn record_title_by_name(
        &mut self,
        k: &mut KernelHandle<'_>,
        filename: &[u8],
        title: &[u8],
    ) -> Result<()> {
        self.ensure_loaded(k)?;
        let name = core::str::from_utf8(filename)
            .map_err(|_| Error::new(ErrorKind::BadEncoding, "record_title_by_name"))?;
        for i in 0..self.count {
            if self.entries[i].name_str().eq_ignore_ascii_case(name) {
                return self.record_title(k, i, title);
            }
        }
        Err(Error::new(ErrorKind::NotFound, "record_title_by_name"))
    }

    fn rewrite_titles(&self, k: &mut KernelHandle<'_>) -> Result<()> {
        k.write_app_data(TITLES_FILE, &[])?;

        let mut line = [0u8; 128];
        for entry in &self.entries[..self.count] {
            if !entry.has_real_title() {
                continue;
            }

            let title_len = (entry.title_len & 0x7F) as usize;
            let line_len = entry.name_len as usize + 1 + title_len + 1;
            if line_len > line.len() {
                continue;
            }

            line[..entry.name_len as usize].copy_from_slice(&entry.name[..entry.name_len as usize]);
            line[entry.name_len as usize] = b'\t';
            line[entry.name_len as usize + 1..entry.name_len as usize + 1 + title_len]
                .copy_from_slice(&entry.title[..title_len]);
            line[line_len - 1] = b'\n';
            k.append_app_data(TITLES_FILE, &line[..line_len])?;
        }

        Ok(())
    }
}

fn sort_entries(entries: &mut [DirEntry], count: usize) {
    for i in 1..count {
        let key = entries[i];
        let mut j = i;
        while j > 0 && entry_gt(&entries[j - 1], &key) {
            entries[j] = entries[j - 1];
            j -= 1;
        }
        entries[j] = key;
    }
}

fn entry_gt(a: &DirEntry, b: &DirEntry) -> bool {
    if a.is_dir != b.is_dir {
        return !a.is_dir;
    }
    let an = a.name_str().as_bytes();
    let bn = b.name_str().as_bytes();
    for (ab, bb) in an.iter().zip(bn.iter()) {
        let ac = ab.to_ascii_lowercase();
        let bc = bb.to_ascii_lowercase();
        if ac != bc {
            return ac > bc;
        }
    }
    an.len() > bn.len()
}
