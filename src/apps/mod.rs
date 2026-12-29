// app modules, AppId definition, and re-exports from kernel::app
//
// AppId is defined here (the distro side) the kernel attempts to be generic

use crate::board::action::ActionEvent;
use crate::drivers::strip::StripBuffer;
use crate::kernel::KernelHandle;
use crate::kernel::app::{AppIdType, QuickAction};
use crate::state::AppServices;

#[cfg(feature = "picco")]
pub mod covers;
pub mod files;
pub mod home;
pub mod manager;
pub mod reader;
pub mod widgets;

pub mod settings;
pub mod upload;

pub const RECENT_FILE: &str = "RECENT";

#[derive(Debug, Clone, Copy)]
pub enum PendingSetting {
    BookFontSize(u8),
}

#[allow(async_fn_in_trait)]
pub trait App<Id> {
    fn on_enter(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    );

    fn on_exit(&mut self, _shared: &mut AppServices) {}

    fn on_suspend(&mut self, shared: &mut AppServices) {
        self.on_exit(shared);
    }

    fn on_resume(
        &mut self,
        ctx: &mut AppContext,
        shared: &mut AppServices,
        k: &mut KernelHandle<'_>,
    ) {
        self.on_enter(ctx, shared, k);
    }

    fn on_event(
        &mut self,
        event: ActionEvent,
        ctx: &mut AppContext,
        shared: &mut AppServices,
    ) -> Transition;

    #[cfg(feature = "picco")]
    fn on_touch(
        &mut self,
        _x: u16,
        _y: u16,
        _ctx: &mut AppContext,
        _shared: &mut AppServices,
    ) -> Transition {
        Transition::None
    }

    #[cfg(feature = "picco")]
    fn on_touch_press(&mut self, _x: u16, _y: u16, _ctx: &mut AppContext) {}

    #[cfg(feature = "picco")]
    fn clear_touch_press(&mut self, _ctx: &mut AppContext) {}

    fn quick_actions(&self) -> &[QuickAction] {
        &[]
    }

    fn on_quick_trigger(&mut self, _id: u8, _ctx: &mut AppContext, _shared: &mut AppServices) {}

    fn on_quick_cycle_update(
        &mut self,
        _id: u8,
        _value: u8,
        _ctx: &mut AppContext,
        _shared: &mut AppServices,
    ) {
    }

    fn draw(&self, strip: &mut StripBuffer);

    async fn background(
        &mut self,
        _ctx: &mut AppContext,
        _shared: &mut AppServices,
        _k: &mut KernelHandle<'_>,
    ) {
    }

    fn pending_setting(&self) -> Option<PendingSetting> {
        None
    }

    fn save_state(&self, _shared: &mut AppServices) {}

    fn has_background_when_suspended(&self) -> bool {
        false
    }

    fn background_suspended(&mut self, _shared: &mut AppServices, _k: &mut KernelHandle<'_>) {}
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppId {
    Home,
    Files,
    Reader,
    Settings,
    // upload bypasses the App trait; AppManager::needs_special_mode
    // returns true for this variant and run_special_mode handles it
    Upload,
}

impl AppIdType for AppId {
    const HOME: Self = Self::Home;
}

impl AppId {
    pub const fn as_raw(self) -> u8 {
        self as u8
    }

    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Home),
            1 => Some(Self::Files),
            2 => Some(Self::Reader),
            3 => Some(Self::Settings),
            4 => Some(Self::Upload),
            _ => None,
        }
    }
}

pub type Transition = crate::kernel::app::Transition<AppId>;
pub type NavEvent = crate::kernel::app::NavEvent<AppId>;
pub type Launcher = crate::kernel::app::Launcher<AppId>;

pub use crate::kernel::app::{AppContext, Redraw};

// unified error types
pub use crate::kernel::{Error, ErrorKind, Result, ResultExt};

// backward-compatible alias
pub use crate::kernel::StorageError;
