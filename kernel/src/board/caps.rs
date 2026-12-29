// Compile-time board capabilities, layout bounds, and memory budgets.
// Apps inspect these constants instead of branching on board names directly.

pub const HAS_TOUCH: bool = cfg!(feature = "picco");
pub const HAS_FRONTLIGHT: bool = cfg!(feature = "picco");
pub const HAS_RTC: bool = cfg!(feature = "picco");
pub const HAS_GRAY_AA: bool = cfg!(feature = "picco");
pub const HAS_SWITCH: bool = cfg!(feature = "picco");
pub const HAS_PSRAM: bool = cfg!(feature = "picco");
pub const HAS_BUTTON_BAR: bool = cfg!(feature = "x4");

// Bottom usable Y coordinate for primary UI content (leaves room for Picco's
// bottom home-swipe edge or X4's persistent physical button hint bar).
pub const SAFE_BOTTOM: u16 = if HAS_BUTTON_BAR { 748 } else { 768 };
pub const LIST_BOTTOM: u16 = if HAS_BUTTON_BAR { 740 } else { 752 };

// Cover thumbnail dimensions and decode budgets tuned to each board's heap.
pub const HOME_COVER_W: u16 = if HAS_PSRAM { 300 } else { 200 };
pub const HOME_COVER_H: u16 = if HAS_PSRAM { 420 } else { 280 };
pub const COVER_DECODE_W: u16 = if HAS_PSRAM { 480 } else { 240 };
pub const COVER_DECODE_H: u16 = if HAS_PSRAM { 720 } else { 360 };
pub const COVER_MAX_CD: usize = if HAS_PSRAM { 512 * 1024 } else { 64 * 1024 };
pub const COVER_MAX_UNCOMP: u32 = if HAS_PSRAM {
    4 * 1024 * 1024
} else {
    512 * 1024
};
