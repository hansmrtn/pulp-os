use crate::board::button::Button;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Press(Button),
    Release(Button),
    LongPress(Button),
    Repeat(Button),
    #[cfg(feature = "picco")]
    Touch(super::touch::TouchEvent),
    #[cfg(feature = "picco")]
    FrontlightChanged(bool),
    #[cfg(feature = "picco")]
    SwitchChanged(bool),
    // the cell must not be drained further; repeats until the device sleeps
    #[cfg(feature = "picco")]
    BatteryEmpty,
}

impl Event {
    // Must put the device to sleep whatever is on screen.
    pub fn requests_sleep(&self) -> bool {
        match self {
            Event::LongPress(Button::Power) => true,
            #[cfg(feature = "picco")]
            Event::BatteryEmpty => true,
            _ => false,
        }
    }
}
