use super::touch_layout::contains;
use crate::drivers::light_levels::LightLevels;
use crate::drivers::touch::TouchEvent;

pub const BRIGHTNESS_REGION: [u16; 4] = [0, 12, 480, 60];
pub const WARMTH_REGION: [u16; 4] = [0, 72, 480, 60];

pub const ICON_X: u16 = 22;
pub const MINUS_X: u16 = 48;
pub const MINUS_W: u16 = 40;
pub const TRACK_X: u16 = 100;
pub const TRACK_W: u16 = 236;
pub const PLUS_X: u16 = 348;
pub const PLUS_W: u16 = 40;
pub const VALUE_X: u16 = 388;
pub const VALUE_W: u16 = 76;

pub const FONT_ROW_Y: u16 = 140;
pub const THEME_ROW_Y: u16 = 188;
pub const CHAPTER_ROW_Y: u16 = 236;
pub const STEP_H: u16 = 48;
pub const ACTION_H: u16 = 52;

const STEP_DEC: [u16; 2] = [240, 104];
const STEP_INC: [u16; 2] = [368, 96];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    FontSmaller,
    FontLarger,
    ThemePrev,
    ThemeNext,
    Books,
    Contents,
    Bookmark,
    PreviousChapter,
    NextChapter,
    Invert,
    Refresh,
    Settings,
    Sleep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlHit {
    Nudge { brightness: bool, up: bool },
    Action(ControlAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlResult {
    None,
    Close,
    Pressed([u16; 4]),
    Light { brightness: bool, finished: bool },
    Action(ControlAction),
}

#[derive(Default)]
pub struct ControlPanel {
    pub open: bool,
    pub light_on: bool,
    pub levels: LightLevels,
    pub reading: bool,
    pub has_contents: bool,
    pub page_bookmarked: bool,
    pub has_previous_chapter: bool,
    pub has_next_chapter: bool,
    pub active_slider: Option<bool>,
    pub pressed: Option<ControlHit>,
}

pub fn slider_value(x: u16) -> u8 {
    (((x.clamp(TRACK_X, TRACK_X + TRACK_W) - TRACK_X) as u32 * 100 + TRACK_W as u32 / 2)
        / TRACK_W as u32) as u8
}

impl ControlPanel {
    pub fn show(&mut self, levels: LightLevels) {
        self.levels = levels;
        self.active_slider = None;
        self.pressed = None;
        self.open = true;
    }

    pub fn clear_feedback(&mut self) {
        self.active_slider = None;
        self.pressed = None;
    }

    pub fn has_chapter_row(&self) -> bool {
        self.reading
    }

    pub fn utility_y(&self) -> u16 {
        if !self.reading {
            140
        } else if self.has_chapter_row() {
            296
        } else {
            244
        }
    }

    pub fn panel_rect(&self) -> [u16; 4] {
        [0, 0, 480, self.utility_y() + ACTION_H + 12]
    }

    fn hit_target(&self, x: u16, y: u16) -> Option<(ControlHit, [u16; 4])> {
        let hit = |rect: [u16; 4], target| contains(rect, x, y).then_some((target, rect));
        for (brightness, row) in [(true, BRIGHTNESS_REGION), (false, WARMTH_REGION)] {
            for (up, x, w) in [(false, MINUS_X, MINUS_W), (true, PLUS_X, PLUS_W)] {
                let found = hit([x, row[1], w, row[3]], ControlHit::Nudge { brightness, up });
                if found.is_some() {
                    return found;
                }
            }
        }
        let action = |rect, action| hit(rect, ControlHit::Action(action));
        if self.reading {
            for (y, dec, inc) in [
                (
                    FONT_ROW_Y,
                    ControlAction::FontSmaller,
                    ControlAction::FontLarger,
                ),
                (
                    THEME_ROW_Y,
                    ControlAction::ThemePrev,
                    ControlAction::ThemeNext,
                ),
            ] {
                let found = action([STEP_DEC[0], y, STEP_DEC[1], STEP_H], dec)
                    .or_else(|| action([STEP_INC[0], y, STEP_INC[1], STEP_H], inc));
                if found.is_some() {
                    return found;
                }
            }
            for (x, enabled, target) in [
                (
                    16,
                    self.has_previous_chapter,
                    ControlAction::PreviousChapter,
                ),
                (128, self.has_contents, ControlAction::Contents),
                (240, true, ControlAction::Bookmark),
                (352, self.has_next_chapter, ControlAction::NextChapter),
            ] {
                if enabled && let Some(found) = action([x, CHAPTER_ROW_Y, 112, ACTION_H], target) {
                    return Some(found);
                }
            }
        }
        [
            ControlAction::Books,
            ControlAction::Invert,
            ControlAction::Refresh,
            ControlAction::Settings,
            ControlAction::Sleep,
        ]
        .into_iter()
        .enumerate()
        .find_map(|(i, target)| {
            action([10 + i as u16 * 92, self.utility_y(), 92, ACTION_H], target)
        })
    }

    fn track_hit(x: u16, y: u16) -> Option<bool> {
        if !(MINUS_X + MINUS_W..PLUS_X).contains(&x) {
            None
        } else if contains(BRIGHTNESS_REGION, x, y) {
            Some(true)
        } else if contains(WARMTH_REGION, x, y) {
            Some(false)
        } else {
            None
        }
    }

    fn level(&mut self, brightness: bool) -> &mut u8 {
        if brightness {
            &mut self.levels.brightness
        } else {
            &mut self.levels.warmth
        }
    }

    fn set_level(&mut self, brightness: bool, value: u8, finished: bool) -> ControlResult {
        *self.level(brightness) = value;
        ControlResult::Light {
            brightness,
            finished,
        }
    }

    fn release(&mut self) -> ControlResult {
        if self.pressed.take().is_some() {
            ControlResult::Pressed(self.panel_rect())
        } else {
            ControlResult::None
        }
    }

    // Only a press on an open slider starts a drag: the pull that opens the
    // shade begins inside the brightness row and must not change the light.
    pub fn on_touch(&mut self, touch: TouchEvent) -> ControlResult {
        match touch {
            TouchEvent::Press { x, y } => {
                self.active_slider = Self::track_hit(x, y);
                if let Some(brightness) = self.active_slider {
                    self.pressed = None;
                    return self.set_level(brightness, slider_value(x), false);
                }
                if let Some((hit, rect)) = self.hit_target(x, y) {
                    self.pressed = Some(hit);
                    return ControlResult::Pressed(rect);
                }
                ControlResult::None
            }
            TouchEvent::Drag { x, .. } => {
                if let Some(brightness) = self.active_slider {
                    if slider_value(x) == *self.level(brightness) {
                        return ControlResult::None;
                    }
                    return self.set_level(brightness, slider_value(x), false);
                }
                self.release()
            }
            TouchEvent::Tap { x, y } => {
                let slider = self.active_slider.take().or_else(|| Self::track_hit(x, y));
                if let Some(brightness) = slider {
                    self.pressed = None;
                    return self.set_level(brightness, slider_value(x), true);
                }
                if !contains(self.panel_rect(), x, y) {
                    self.pressed = None;
                    return ControlResult::Close;
                }
                match self.hit_target(x, y) {
                    Some((ControlHit::Nudge { brightness, up }, _)) => {
                        self.pressed = None;
                        let level = *self.level(brightness);
                        let level = if up {
                            level.saturating_add(5).min(100)
                        } else {
                            level.saturating_sub(5)
                        };
                        self.set_level(brightness, level, true)
                    }
                    Some((ControlHit::Action(action), _)) => {
                        self.pressed = None;
                        ControlResult::Action(action)
                    }
                    None => self.release(),
                }
            }
            TouchEvent::Swipe {
                start_x,
                start_y,
                x,
                y,
            } => {
                if let Some(brightness) = self.active_slider.take() {
                    return self.set_level(brightness, slider_value(x), true);
                }
                let dy = y as i16 - start_y as i16;
                if dy <= -48 && dy.unsigned_abs() > x.abs_diff(start_x) {
                    self.pressed = None;
                    return ControlResult::Close;
                }
                self.release()
            }
            TouchEvent::Cancel => {
                if let Some(brightness) = self.active_slider.take() {
                    return ControlResult::Light {
                        brightness,
                        finished: true,
                    };
                }
                self.release()
            }
            TouchEvent::Hold { .. } => ControlResult::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_press_drag_clamp_and_release_smoothly() {
        let mut panel = ControlPanel::default();
        panel.show(LightLevels::default());
        assert_eq!(
            panel.on_touch(TouchEvent::Press { x: 218, y: 40 }),
            ControlResult::Light {
                brightness: true,
                finished: false
            }
        );
        assert_eq!(panel.active_slider, Some(true));
        assert_eq!(
            panel.on_touch(TouchEvent::Drag {
                start_x: 218,
                start_y: 40,
                x: 0,
                y: 260,
            }),
            ControlResult::Light {
                brightness: true,
                finished: false
            }
        );
        assert_eq!((panel.levels.brightness, panel.levels.warmth), (0, 50));
        assert_eq!(
            panel.on_touch(TouchEvent::Swipe {
                start_x: 218,
                start_y: 40,
                x: 479,
                y: 260,
            }),
            ControlResult::Light {
                brightness: true,
                finished: true
            }
        );
        assert_eq!(panel.active_slider, None);
        assert_eq!(panel.levels.brightness, 100);
        panel.on_touch(TouchEvent::Tap { x: 65, y: 40 });
        assert_eq!(panel.levels.brightness, 95);
        panel.on_touch(TouchEvent::Tap { x: 365, y: 40 });
        assert_eq!(panel.levels.brightness, 100);
        panel.on_touch(TouchEvent::Tap { x: 218, y: 100 });
        assert_eq!(panel.levels.warmth, 50);
    }

    #[test]
    fn flat_shade_exposes_reading_actions_and_press_feedback() {
        let mut panel = ControlPanel::default();
        panel.show(LightLevels::default());
        assert_eq!(
            panel.on_touch(TouchEvent::Swipe {
                start_x: 240,
                start_y: 4,
                x: 240,
                y: 160,
            }),
            ControlResult::None
        );
        let utility_y = panel.utility_y() + 20;
        assert!(matches!(
            panel.on_touch(TouchEvent::Press {
                x: 400,
                y: utility_y
            }),
            ControlResult::Pressed(_)
        ));
        assert_eq!(
            panel.pressed,
            Some(ControlHit::Action(ControlAction::Sleep))
        );
        assert_eq!(
            panel.on_touch(TouchEvent::Tap {
                x: 400,
                y: utility_y
            }),
            ControlResult::Action(ControlAction::Sleep)
        );
        assert_eq!(panel.pressed, None);
        panel.reading = true;
        panel.has_contents = true;
        assert_eq!(
            panel.on_touch(TouchEvent::Tap {
                x: 180,
                y: CHAPTER_ROW_Y + 20
            }),
            ControlResult::Action(ControlAction::Contents)
        );
        assert_eq!(
            panel.on_touch(TouchEvent::Tap {
                x: 280,
                y: CHAPTER_ROW_Y + 20
            }),
            ControlResult::Action(ControlAction::Bookmark)
        );
        assert_eq!(
            panel.on_touch(TouchEvent::Tap {
                x: 280,
                y: FONT_ROW_Y + 20
            }),
            ControlResult::Action(ControlAction::FontSmaller)
        );
        assert_eq!(
            panel.on_touch(TouchEvent::Tap {
                x: 410,
                y: THEME_ROW_Y + 20
            }),
            ControlResult::Action(ControlAction::ThemeNext)
        );
    }

    #[test]
    fn outside_taps_and_upward_swipes_dismiss_without_navigation() {
        let mut panel = ControlPanel::default();
        panel.show(LightLevels::default());
        assert_eq!(
            panel.on_touch(TouchEvent::Tap { x: 240, y: 400 }),
            ControlResult::Close
        );
        assert_eq!(
            panel.on_touch(TouchEvent::Swipe {
                start_x: 240,
                start_y: 180,
                x: 230,
                y: 80,
            }),
            ControlResult::Close
        );
    }

    // The drag that opens the shade starts inside the brightness row.
    #[test]
    fn opening_pull_never_moves_a_slider() {
        for start_y in 0..40 {
            let mut panel = ControlPanel::default();
            panel.show(LightLevels::default());
            let before = (panel.levels.brightness, panel.levels.warmth);
            panel.on_touch(TouchEvent::Drag {
                start_x: 60,
                start_y,
                x: 62,
                y: 120,
            });
            panel.on_touch(TouchEvent::Swipe {
                start_x: 60,
                start_y,
                x: 64,
                y: 200,
            });
            assert_eq!((panel.levels.brightness, panel.levels.warmth), before);
            assert!(panel.open);
        }
    }

    #[test]
    fn cancelled_contact_commits_the_slider_and_clears_a_pressed_button() {
        let mut panel = ControlPanel::default();
        panel.show(LightLevels::default());
        panel.on_touch(TouchEvent::Press { x: 218, y: 40 });
        assert_eq!(
            panel.on_touch(TouchEvent::Cancel),
            ControlResult::Light {
                brightness: true,
                finished: true
            }
        );
        assert_eq!(panel.active_slider, None);
        panel.on_touch(TouchEvent::Press { x: 60, y: 40 });
        assert!(matches!(
            panel.on_touch(TouchEvent::Cancel),
            ControlResult::Pressed(_)
        ));
        assert_eq!(panel.pressed, None);
        assert_eq!(panel.on_touch(TouchEvent::Cancel), ControlResult::None);
    }
}
