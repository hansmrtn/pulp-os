pub mod action;
pub mod battery;
pub mod button;
pub mod caps;
#[cfg(feature = "x4")]
pub mod layout;
#[cfg(feature = "x4")]
pub mod raw_gpio;

#[cfg(all(feature = "x4", feature = "picco"))]
compile_error!("select exactly one board: x4 or picco");
#[cfg(not(any(feature = "x4", feature = "picco")))]
compile_error!("select a board: x4 or picco");

pub use crate::drivers::sdcard::{SdStorage, SyncSdCard};
#[cfg(feature = "x4")]
pub use crate::drivers::ssd1677::DisplayDriver;
#[cfg(feature = "picco")]
pub use crate::drivers::ssd2677::DisplayDriver;
pub use crate::drivers::strip::{HEIGHT, SPI_FREQ_MHZ, StripBuffer, WIDTH};
pub use button::Button;
#[cfg(feature = "x4")]
pub use button::{ROW1_THRESHOLDS, ROW2_THRESHOLDS, decode_ladder};

pub const SCREEN_W: u16 = HEIGHT;
pub const SCREEN_H: u16 = WIDTH;

#[cfg(feature = "x4")]
include!("x4.rs");
#[cfg(feature = "picco")]
include!("picco.rs");
