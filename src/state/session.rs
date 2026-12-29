pub const SESSION_VERSION: u8 = 1;
pub const MAX_NAV_STACK: usize = 4;
pub const MAX_FILENAME_LEN: usize = 32;

#[derive(Clone, Copy)]
pub struct SessionData {
    pub nav_depth: u8,
    pub nav_stack: [u8; MAX_NAV_STACK],
    pub home_state: u8,
    pub home_selected: u8,
    pub home_bm_selected: u8,
    pub home_bm_scroll: u8,
    pub files_scroll: u16,
    pub files_selected: u8,
    pub files_total: u16,
    pub reader_filename: [u8; MAX_FILENAME_LEN],
    pub reader_filename_len: u8,
    pub reader_is_epub: bool,
    pub reader_chapter: u16,
    pub reader_byte_offset: u32,
    pub reader_font_size: u8,
}

impl Default for SessionData {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionData {
    pub const fn new() -> Self {
        Self {
            nav_depth: 1,
            nav_stack: [0; MAX_NAV_STACK],
            home_state: 0,
            home_selected: 0,
            home_bm_selected: 0,
            home_bm_scroll: 0,
            files_scroll: 0,
            files_selected: 0,
            files_total: 0,
            reader_filename: [0; MAX_FILENAME_LEN],
            reader_filename_len: 0,
            reader_is_epub: false,
            reader_chapter: 0,
            reader_byte_offset: 0,
            reader_font_size: 0,
        }
    }

    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let len = 1 + 1 + MAX_NAV_STACK + 4 + 5 + 1 + MAX_FILENAME_LEN + 1 + 2 + 4 + 1;
        if out.len() < len {
            return None;
        }

        let mut pos = 0usize;
        out[pos] = SESSION_VERSION;
        pos += 1;
        out[pos] = self.nav_depth;
        pos += 1;

        out[pos..pos + MAX_NAV_STACK].copy_from_slice(&self.nav_stack);
        pos += MAX_NAV_STACK;

        out[pos] = self.home_state;
        out[pos + 1] = self.home_selected;
        out[pos + 2] = self.home_bm_selected;
        out[pos + 3] = self.home_bm_scroll;
        pos += 4;

        out[pos..pos + 2].copy_from_slice(&self.files_scroll.to_le_bytes());
        pos += 2;
        out[pos] = self.files_selected;
        pos += 1;
        out[pos..pos + 2].copy_from_slice(&self.files_total.to_le_bytes());
        pos += 2;

        out[pos] = self.reader_filename_len;
        pos += 1;
        out[pos..pos + MAX_FILENAME_LEN].copy_from_slice(&self.reader_filename);
        pos += MAX_FILENAME_LEN;
        out[pos] = self.reader_is_epub as u8;
        pos += 1;
        out[pos..pos + 2].copy_from_slice(&self.reader_chapter.to_le_bytes());
        pos += 2;
        out[pos..pos + 4].copy_from_slice(&self.reader_byte_offset.to_le_bytes());
        pos += 4;
        out[pos] = self.reader_font_size;
        pos += 1;

        Some(pos)
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let need = 1 + 1 + MAX_NAV_STACK + 4 + 5 + 1 + MAX_FILENAME_LEN + 1 + 2 + 4 + 1;
        if data.len() < need || data[0] != SESSION_VERSION {
            return None;
        }

        let mut pos = 1usize;
        let nav_depth = data[pos];
        pos += 1;
        if nav_depth == 0 || nav_depth as usize > MAX_NAV_STACK {
            return None;
        }

        let mut nav_stack = [0u8; MAX_NAV_STACK];
        nav_stack.copy_from_slice(&data[pos..pos + MAX_NAV_STACK]);
        pos += MAX_NAV_STACK;

        let home_state = data[pos];
        let home_selected = data[pos + 1];
        let home_bm_selected = data[pos + 2];
        let home_bm_scroll = data[pos + 3];
        pos += 4;

        let files_scroll = u16::from_le_bytes([data[pos], data[pos + 1]]);
        pos += 2;
        let files_selected = data[pos];
        pos += 1;
        let files_total = u16::from_le_bytes([data[pos], data[pos + 1]]);
        pos += 2;

        let reader_filename_len = data[pos];
        pos += 1;
        if reader_filename_len as usize > MAX_FILENAME_LEN {
            return None;
        }

        let mut reader_filename = [0u8; MAX_FILENAME_LEN];
        reader_filename.copy_from_slice(&data[pos..pos + MAX_FILENAME_LEN]);
        pos += MAX_FILENAME_LEN;

        let reader_is_epub = data[pos] != 0;
        pos += 1;
        let reader_chapter = u16::from_le_bytes([data[pos], data[pos + 1]]);
        pos += 2;
        let reader_byte_offset =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;
        let reader_font_size = data[pos];

        Some(Self {
            nav_depth,
            nav_stack,
            home_state,
            home_selected,
            home_bm_selected,
            home_bm_scroll,
            files_scroll,
            files_selected,
            files_total,
            reader_filename,
            reader_filename_len,
            reader_is_epub,
            reader_chapter,
            reader_byte_offset,
            reader_font_size,
        })
    }
}
