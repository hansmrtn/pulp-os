// hardware drivers: chip-level and protocol-level, board-independent

pub mod battery;
#[cfg(feature = "picco")]
pub mod charger;
#[cfg(feature = "picco")]
pub mod frontlight;
#[cfg(feature = "picco")]
pub(crate) mod frontlight_switch;
pub mod input;
pub mod input_event;
#[cfg(feature = "picco")]
pub mod light_levels;
pub mod rtc_clock;
pub mod sdcard;
#[cfg(feature = "x4")]
pub mod ssd1677;
#[cfg(feature = "picco")]
pub mod ssd2677;
pub mod storage;
pub mod strip;
#[cfg(feature = "picco")]
pub mod touch;
#[cfg(feature = "picco")]
pub mod usb_msc;
#[cfg(feature = "x4")]
pub mod usb_serial_proto;
