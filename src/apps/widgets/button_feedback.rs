// button label overlay at screen edges
//
// renders action labels ("Back", "OK", "<<", ">>") near the
// physical button positions so users know what each button does.
// uses the shared ButtonMapper so labels update when buttons are
// swapped via settings.

use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::PrimitiveStyle};

use crate::board::SCREEN_H;
use crate::board::action::{Action, ButtonMapper};
use crate::board::button::Button;
use crate::board::layout::{CX_BACK, CX_CONFIRM, CX_LEFT, CX_RIGHT};
use crate::drivers::strip::StripBuffer;
use crate::fonts::bitmap::BitmapFont;
use crate::fonts::font_data;
use crate::ui::{Alignment, Region};

const TAB_W: u16 = 60;
const TAB_H: u16 = 22;
const BOTTOM_INSET: u16 = 4;

pub const BUTTON_BAR_H: u16 = TAB_H + BOTTOM_INSET;

const BOTTOM_BUMPS: [(Button, u16); 4] = [
    (Button::Back, CX_BACK),
    (Button::Confirm, CX_CONFIRM),
    (Button::Left, CX_LEFT),
    (Button::Right, CX_RIGHT),
];

fn bump_region(center_x: u16) -> Region {
    Region::new(
        center_x.saturating_sub(TAB_W / 2),
        SCREEN_H - TAB_H - BOTTOM_INSET,
        TAB_W,
        TAB_H,
    )
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::Next => "Next",
        Action::Prev => "Prev",
        Action::NextJump => ">>",
        Action::PrevJump => "<<",
        Action::Select => "OK",
        Action::Back => "Back",
        Action::Menu => "Menu",
    }
}

pub struct ButtonFeedback {
    swap: bool,
    font: Option<&'static BitmapFont>,
}

impl Default for ButtonFeedback {
    fn default() -> Self {
        Self::new()
    }
}

impl ButtonFeedback {
    pub const fn new() -> Self {
        Self {
            swap: false,
            font: None,
        }
    }

    pub fn set_chrome_font(&mut self, font: &'static BitmapFont) {
        self.font = Some(font);
    }

    pub fn set_swap(&mut self, swap: bool) -> bool {
        if self.swap != swap {
            self.swap = swap;
            true
        } else {
            false
        }
    }

    pub fn draw(&self, strip: &mut StripBuffer) {
        let font = self.font.unwrap_or(&font_data::REGULAR_BODY_SMALL);
        let mut mapper = ButtonMapper::new();
        mapper.set_swap(self.swap);

        for &(button, center_x) in &BOTTOM_BUMPS {
            let r = bump_region(center_x);
            if !r.intersects(strip.logical_window()) {
                continue;
            }

            r.to_rect()
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
                .draw(strip)
                .unwrap();

            let label = action_label(mapper.map_button(button));
            font.draw_aligned(strip, r, label, Alignment::Center, BinaryColor::On);
        }
    }
}
