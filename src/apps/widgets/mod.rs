// font-dependent UI widgets (app-side)
//
// these widgets depend on BitmapFont from the fontdue pipeline and
// live in the apps layer, not the kernel; the kernel's ui/ module
// holds only font-independent primitives (Region, Alignment, etc)

#[cfg(feature = "picco")]
pub mod battery_status;
pub mod bitmap_label;
#[cfg(feature = "picco")]
pub mod book_options;
#[cfg(feature = "x4")]
pub mod button_feedback;
#[cfg(feature = "picco")]
pub mod control_input;
#[cfg(feature = "picco")]
pub mod controls;
#[cfg(feature = "picco")]
pub mod icons;
#[cfg(feature = "picco")]
pub mod keyboard;
pub mod list;
pub mod quick_menu;
pub mod selectable_row;
#[cfg(feature = "picco")]
pub mod touch_layout;
#[cfg(feature = "picco")]
pub mod touch_ui;

pub use bitmap_label::{BitmapDynLabel, BitmapLabel};
#[cfg(feature = "x4")]
pub use button_feedback::{BUTTON_BAR_H, ButtonFeedback};
pub use list::ListSelection;
pub use quick_menu::QuickMenu;
pub use selectable_row::draw_selection_if_visible;
