// Per-book page bookmarks stored in .pulp/<8hex>/MARKS.BIN.
use crate::kernel::KernelHandle;

pub const MAX_MARKS: usize = 32;
pub const SNIPPET_CAP: usize = 40;
const MARKS_FILE: &str = "MARKS.BIN";
const MAGIC: [u8; 4] = *b"PMK1";
const HEADER_LEN: usize = 8;
const REC_LEN: usize = 48; // chapter(2) + byte_offset(4) + snippet_len(1) + pad(1) + snippet(40)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageMark {
    pub chapter: u16,
    pub byte_offset: u32,
    pub snippet: [u8; SNIPPET_CAP],
    pub snippet_len: u8,
}

impl PageMark {
    pub const EMPTY: Self = Self {
        chapter: 0,
        byte_offset: 0,
        snippet: [0; SNIPPET_CAP],
        snippet_len: 0,
    };

    #[cfg(any(feature = "picco", test))]
    pub fn snippet_str(&self) -> &str {
        core::str::from_utf8(&self.snippet[..self.snippet_len as usize]).unwrap_or("")
    }

    fn encode(&self) -> [u8; REC_LEN] {
        let mut rec = [0u8; REC_LEN];
        rec[0..2].copy_from_slice(&self.chapter.to_le_bytes());
        rec[2..6].copy_from_slice(&self.byte_offset.to_le_bytes());
        rec[6] = self.snippet_len.min(SNIPPET_CAP as u8);
        rec[8..8 + SNIPPET_CAP].copy_from_slice(&self.snippet);
        rec
    }

    fn decode(rec: &[u8]) -> Self {
        let chapter = u16::from_le_bytes([rec[0], rec[1]]);
        let byte_offset = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]);
        let snippet_len = rec[6].min(SNIPPET_CAP as u8);
        let mut snippet = [0u8; SNIPPET_CAP];
        snippet.copy_from_slice(&rec[8..8 + SNIPPET_CAP]);
        Self {
            chapter,
            byte_offset,
            snippet,
            snippet_len,
        }
    }
}

pub struct BookMarks {
    items: [PageMark; MAX_MARKS],
    count: usize,
}

impl Default for BookMarks {
    fn default() -> Self {
        Self::new()
    }
}

impl BookMarks {
    pub const fn new() -> Self {
        Self {
            items: [PageMark::EMPTY; MAX_MARKS],
            count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, idx: usize) -> Option<&PageMark> {
        (idx < self.count).then(|| &self.items[idx])
    }

    // Matches any bookmark whose offset falls inside the visible page [start, end).
    pub fn find_in_range(&self, chapter: u16, start: u32, end: u32) -> Option<usize> {
        let end = end.max(start.saturating_add(1));
        (0..self.count).find(|&i| {
            let m = &self.items[i];
            m.chapter == chapter && m.byte_offset >= start && m.byte_offset < end
        })
    }

    // Toggles a bookmark on the current page. Returns true if added, false if removed.
    pub fn toggle(&mut self, chapter: u16, start: u32, end: u32, snippet: &str) -> bool {
        if let Some(idx) = self.find_in_range(chapter, start, end) {
            for i in idx..self.count - 1 {
                self.items[i] = self.items[i + 1];
            }
            self.count -= 1;
            return false;
        }
        let mut mark = PageMark {
            chapter,
            byte_offset: start,
            snippet: [0; SNIPPET_CAP],
            snippet_len: 0,
        };
        let mut len = 0usize;
        for ch in snippet.chars() {
            let c = if ch.is_whitespace() { ' ' } else { ch };
            if c == ' ' && (len == 0 || mark.snippet[len - 1] == b' ') {
                continue;
            }
            let mut b = [0u8; 4];
            let s = c.encode_utf8(&mut b).as_bytes();
            if len + s.len() > SNIPPET_CAP {
                break;
            }
            mark.snippet[len..len + s.len()].copy_from_slice(s);
            len += s.len();
        }
        while len > 0 && mark.snippet[len - 1] == b' ' {
            len -= 1;
        }
        mark.snippet_len = len as u8;

        // Keep sorted by (chapter, byte_offset); drop oldest if full.
        if self.count == MAX_MARKS {
            for i in 0..MAX_MARKS - 1 {
                self.items[i] = self.items[i + 1];
            }
            self.count -= 1;
        }
        let pos = (0..self.count)
            .find(|&i| (self.items[i].chapter, self.items[i].byte_offset) > (chapter, start))
            .unwrap_or(self.count);
        for i in (pos..self.count).rev() {
            self.items[i + 1] = self.items[i];
        }
        self.items[pos] = mark;
        self.count += 1;
        true
    }

    pub fn load(&mut self, k: &mut KernelHandle<'_>, dir: &str) {
        self.count = 0;
        let Ok(size) = k.file_size_app_subdir(dir, MARKS_FILE) else {
            return;
        };
        if (size as usize) < HEADER_LEN {
            return;
        }
        let mut hdr = [0u8; HEADER_LEN];
        if k.read_app_subdir_chunk(dir, MARKS_FILE, 0, &mut hdr).ok() != Some(HEADER_LEN) {
            return;
        }
        if hdr[0..4] != MAGIC {
            return;
        }
        let n = (hdr[4] as usize).min(MAX_MARKS);
        if (size as usize) < HEADER_LEN + n * REC_LEN {
            return;
        }
        let mut rec = [0u8; REC_LEN];
        for i in 0..n {
            let off = (HEADER_LEN + i * REC_LEN) as u32;
            if k.read_app_subdir_chunk(dir, MARKS_FILE, off, &mut rec).ok() != Some(REC_LEN) {
                break;
            }
            self.items[self.count] = PageMark::decode(&rec);
            self.count += 1;
        }
    }

    pub fn save(&self, k: &mut KernelHandle<'_>, dir: &str) {
        let _ = k.ensure_app_subdir(dir);
        let mut buf = [0u8; HEADER_LEN + MAX_MARKS * REC_LEN];
        buf[0..4].copy_from_slice(&MAGIC);
        buf[4] = self.count as u8;
        for i in 0..self.count {
            let off = HEADER_LEN + i * REC_LEN;
            buf[off..off + REC_LEN].copy_from_slice(&self.items[i].encode());
        }
        let _ = k.write_app_subdir(dir, MARKS_FILE, &buf[..HEADER_LEN + self.count * REC_LEN]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_adds_sorts_matches_page_range_and_removes() {
        let mut marks = BookMarks::new();
        assert!(marks.toggle(2, 500, 900, "  Second   chapter\nline "));
        assert!(marks.toggle(0, 100, 400, "First page"));
        assert_eq!(marks.len(), 2);
        assert_eq!(marks.get(0).unwrap().snippet_str(), "First page");
        assert_eq!(marks.get(1).unwrap().snippet_str(), "Second chapter line");
        assert_eq!(marks.find_in_range(2, 400, 600), Some(1));
        assert!(!marks.toggle(2, 400, 600, "ignored"));
        assert_eq!(marks.len(), 1);
    }
}
