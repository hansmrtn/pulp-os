pub mod bookmarks;
pub mod cover_cache;
pub mod library;
pub mod session;
pub mod settings;

use crate::kernel::KernelHandle;

pub struct AppServices {
    pub settings: settings::SettingsStore,
    pub bookmarks: bookmarks::BookmarkCache,
    pub library: library::LibraryIndex,
    pub covers: cover_cache::CoverRingCache,
    pub pending_jump: Option<(u16, u32)>,
}

impl Default for AppServices {
    fn default() -> Self {
        Self::new()
    }
}

impl AppServices {
    pub const fn new() -> Self {
        Self {
            settings: settings::SettingsStore::new(),
            bookmarks: bookmarks::BookmarkCache::new(),
            library: library::LibraryIndex::new(),
            covers: cover_cache::CoverRingCache::new(),
            pending_jump: None,
        }
    }

    pub fn load_eager(&mut self, k: &mut KernelHandle<'_>) {
        self.settings.load(k);
        self.bookmarks.ensure_loaded(k);
    }

    pub fn housekeeping(&mut self, k: &mut KernelHandle<'_>) {
        let _ = self.settings.save_if_dirty(k);
        self.bookmarks.flush(k);
    }

    pub fn prepare_sleep(&mut self, k: &mut KernelHandle<'_>) {
        let _ = self.settings.save_if_dirty(k);
        self.bookmarks.flush(k);
    }
}
