// kernel: owns hardware resources, caches, and system state
//
// constructed once during boot in main(), lives for the lifetime of
// the program; not a separate Embassy task -- a struct held by main
//
// apps interact exclusively through KernelHandle, which borrows the
// kernel for the duration of an async lifecycle method

pub mod app;
pub mod handle;
pub mod input_events;
pub mod resource;
pub mod rtc_session;
pub mod scheduler;
mod sleep_art;
pub mod tasks;
pub mod timing;
pub mod wake;
pub mod work_queue;

// Unified error types (primary home: crate::error)
pub use crate::error::{Error, ErrorKind, Result, ResultExt};

// backward-compatible alias
pub use crate::drivers::storage::StorageError;

pub use app::{
    AppContext, AppIdType, AppLayer, Launcher, NavEvent, QuickAction, QuickActionKind, Redraw,
    Transition,
};
pub use handle::KernelHandle;
pub use wake::uptime_secs;

use esp_hal::delay::Delay;

use crate::board::Epd;
use crate::drivers::battery::Reading;
use crate::drivers::sdcard::SdStorage;
use crate::drivers::strip::StripBuffer;

pub struct Kernel {
    pub(crate) sd: SdStorage,
    pub(crate) epd: Epd,
    pub(crate) strip: &'static mut StripBuffer,
    pub(crate) delay: Delay,
    pub(crate) sd_ok: bool,
    pub(crate) battery: Reading,
    #[cfg(feature = "picco")]
    pub(crate) clock_utc: Option<crate::drivers::rtc_clock::ClockTime>,
    pub(crate) partial_refreshes: u32,
    pub(crate) total_partial_refreshes: u32,
    pub(crate) total_full_refreshes: u32,
    #[cfg(feature = "picco")]
    pub(crate) input_started: Option<embassy_time::Instant>,

    // true when RED RAM is out of sync with BW after a skipped
    // phase3_sync (rapid navigation); next partial uses inv_red
    pub(crate) red_stale: bool,
    // consecutive display recoveries without a successful refresh
    pub(crate) display_failures: u8,
}

impl Kernel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sd: SdStorage,
        epd: Epd,
        strip: &'static mut StripBuffer,
        delay: Delay,
        sd_ok: bool,
        battery: Reading,
    ) -> Self {
        Self {
            sd,
            epd,
            strip,
            delay,
            sd_ok,
            battery,
            #[cfg(feature = "picco")]
            clock_utc: None,
            partial_refreshes: 0,
            total_partial_refreshes: 0,
            total_full_refreshes: 0,
            #[cfg(feature = "picco")]
            input_started: None,
            red_stale: false,
            display_failures: 0,
        }
    }

    #[inline]
    pub fn handle(&self) -> KernelHandle<'_> {
        KernelHandle::new(
            &self.sd,
            self.sd_ok,
            self.battery,
            #[cfg(feature = "picco")]
            self.clock_utc,
        )
    }

    #[cfg(feature = "picco")]
    pub fn set_clock_utc(&mut self, clock_utc: Option<crate::drivers::rtc_clock::ClockTime>) {
        self.clock_utc = clock_utc;
    }

    #[inline]
    pub fn reset_partial_count(&mut self) {
        self.partial_refreshes = 0;
        self.red_stale = false;
    }
}
