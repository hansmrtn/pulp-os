// hardware drivers: chip-level and protocol-level, board-independent

pub mod battery;
#[cfg(feature = "picco")]
pub mod charger;
#[cfg(feature = "picco")]
pub mod frontlight;
#[cfg(feature = "picco")]
mod frontlight_switch;
pub mod input;
pub mod input_event;
#[cfg(feature = "picco")]
pub mod light_levels;
pub mod sdcard;
pub mod ssd1677;
#[cfg(feature = "picco")]
pub mod ssd2677;
pub mod storage;
pub mod strip;
#[cfg(feature = "picco")]
pub mod touch;
