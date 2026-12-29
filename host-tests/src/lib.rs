// Host-native unit test harness for pulp-kernel and pulp-os pure logic.
// Compiles the real unmodified firmware source modules without esp-hal so
// unit tests run on macOS/Linux in under a second for both `picco` and `x4`.

#![allow(dead_code, unused_imports, unused_macros)]

extern crate alloc;

pub use crate as pulp_kernel;

pub mod error {
    include!("../../kernel/src/error.rs");
}
pub use error::{Error, ErrorKind, Result};

#[path = "../../kernel/src/util/mod.rs"]
pub mod util;

#[path = "../../kernel/src/ui/mod.rs"]
pub mod ui;

pub mod board {
    pub mod action {
        include!("../../kernel/src/board/action.rs");
    }
    pub mod battery {
        include!("../../kernel/src/board/battery.rs");
    }
    pub mod button {
        include!("../../kernel/src/board/button.rs");
    }
    pub mod caps {
        include!("../../kernel/src/board/caps.rs");
    }

    pub const SCREEN_W: u16 = 480;
    pub const SCREEN_H: u16 = 800;
}

pub mod drivers {
    pub mod epd {
        pub const WIDTH: u16 = 800;
        pub const HEIGHT: u16 = 480;
    }

    pub mod input {
        pub use super::input_event::Event;
    }

    pub mod battery {
        include!("../../kernel/src/drivers/battery.rs");
    }
    #[cfg(feature = "picco")]
    pub mod charger {
        include!("../../kernel/src/drivers/charger.rs");
    }
    #[cfg(feature = "picco")]
    pub mod frontlight_switch {
        include!("../../kernel/src/drivers/frontlight_switch.rs");
    }
    pub mod input_event {
        include!("../../kernel/src/drivers/input_event.rs");
    }
    #[cfg(feature = "picco")]
    pub mod light_levels {
        include!("../../kernel/src/drivers/light_levels.rs");
    }
    pub mod rtc_clock {
        include!("../../kernel/src/drivers/rtc_clock.rs");
    }
    #[cfg(feature = "picco")]
    pub mod ssd2677_pixels {
        include!("../../kernel/src/drivers/ssd2677_pixels.rs");
    }
    pub mod strip {
        include!("../../kernel/src/drivers/strip.rs");
    }
    #[cfg(feature = "picco")]
    pub mod touch {
        include!("../../kernel/src/drivers/touch.rs");
    }
    #[cfg(feature = "picco")]
    pub mod usb_msc {
        include!("../../kernel/src/drivers/usb_msc.rs");
    }
    #[cfg(feature = "x4")]
    pub mod usb_serial_proto {
        include!("../../kernel/src/drivers/usb_serial_proto.rs");
    }
}

pub mod kernel {
    pub mod input_events {
        include!("../../kernel/src/kernel/input_events.rs");
    }

    /// Minimal compile-time stub so pure modules (`settings`, `marks`) compile
    /// unmodified on host while their pure parsing/formatting tests run.
    pub struct KernelHandle<'a>(core::marker::PhantomData<&'a ()>);

    impl KernelHandle<'_> {
        pub fn read_app_data_start(
            &mut self,
            _name: &str,
            _buf: &mut [u8],
        ) -> crate::Result<(u32, usize)> {
            Err(crate::Error::new(crate::ErrorKind::NotFound, "host stub"))
        }
        pub fn write_app_data(&mut self, _name: &str, _data: &[u8]) -> crate::Result<()> {
            Ok(())
        }
        pub fn read_app_subdir_chunk(
            &mut self,
            _dir: &str,
            _name: &str,
            _offset: u32,
            _buf: &mut [u8],
        ) -> crate::Result<usize> {
            Err(crate::Error::new(crate::ErrorKind::NotFound, "host stub"))
        }
        pub fn ensure_app_subdir(&mut self, _dir: &str) -> crate::Result<()> {
            Ok(())
        }
        pub fn write_app_subdir(
            &mut self,
            _dir: &str,
            _name: &str,
            _data: &[u8],
        ) -> crate::Result<()> {
            Ok(())
        }
    }
}

#[path = "../../src/fonts/mod.rs"]
pub mod fonts;

pub mod state {
    pub mod cover_cache {
        include!("../../src/state/cover_cache.rs");
    }
    pub mod settings {
        include!("../../src/state/settings.rs");
    }
}

pub mod apps {
    pub mod widgets {
        pub mod battery_status {
            include!("../../src/apps/widgets/battery_status.rs");
        }
        #[cfg(feature = "picco")]
        pub mod book_options {
            include!("../../src/apps/widgets/book_options.rs");
        }
        #[cfg(feature = "picco")]
        pub mod control_input {
            include!("../../src/apps/widgets/control_input.rs");
        }
        pub mod keyboard {
            include!("../../src/apps/widgets/keyboard.rs");
        }
        pub mod touch_layout {
            include!("../../src/apps/widgets/touch_layout.rs");
        }
        pub mod touch_ui {
            include!("../../src/apps/widgets/touch_ui.rs");
        }
    }

    pub mod reader {
        pub mod layout {
            include!("../../src/apps/reader/layout.rs");
        }
        pub mod marks {
            include!("../../src/apps/reader/marks.rs");
        }
    }
}
