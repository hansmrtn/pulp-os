// debounced input from ADC ladders and power button
// one button at a time (ladder hw limitation)
// ADC reads oversampled to reject noise (~40 us per channel)

use esp_hal::time::{Duration, Instant};

use super::battery::Reading;
use crate::board::InputHw;
use crate::board::button::Button;
#[cfg(feature = "x4")]
use crate::board::button::{ROW1_THRESHOLDS, ROW2_THRESHOLDS, decode_ladder};
use crate::kernel::timing;

macro_rules! read_averaged {
    ($adc:expr, $pin:expr) => {{
        let mut sum: u32 = 0;
        for _ in 0..timing::ADC_OVERSAMPLE {
            sum += nb::block!($adc.read_oneshot($pin)).unwrap_or(0) as u32;
        }
        (sum / timing::ADC_OVERSAMPLE) as u16
    }};
}

pub use super::input_event::Event;

struct EventQueue {
    buf: [Option<Event>; 4],
    head: usize,
    len: usize,
}

impl EventQueue {
    const fn new() -> Self {
        Self {
            buf: [None; 4],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, ev: Event) {
        if self.len >= self.buf.len() {
            log::warn!("input: local queue full, dropping {:?}", ev);
            return;
        }
        let tail = (self.head + self.len) % self.buf.len();
        self.buf[tail] = Some(ev);
        self.len += 1;
    }

    fn pop(&mut self) -> Option<Event> {
        if self.len == 0 {
            return None;
        }
        let ev = self.buf[self.head].take();
        self.head = (self.head + 1) % self.buf.len();
        self.len -= 1;
        ev
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

pub struct InputDriver {
    hw: InputHw,
    stable: Option<Button>,
    candidate: Option<Button>,
    candidate_since: Instant,
    press_since: Instant,
    long_press_fired: bool,
    last_repeat: Instant,
    hold_consumed: bool,
    queue: EventQueue,
}

impl InputDriver {
    pub fn new(hw: InputHw) -> Self {
        let now = Instant::now();
        Self {
            hw,
            stable: None,
            candidate: None,
            candidate_since: now,
            press_since: now,
            long_press_fired: false,
            last_repeat: now,
            hold_consumed: false,
            queue: EventQueue::new(),
        }
    }

    pub fn reset_hold_state(&mut self) {
        self.hold_consumed = true;
    }

    pub fn poll(&mut self) -> Option<Event> {
        if !self.queue.is_empty() {
            return self.queue.pop();
        }

        let button = self.poll_buttons();
        #[cfg(feature = "picco")]
        if let Some(on) = self.hw.poll_frontlight() {
            self.queue.push(Event::FrontlightChanged(on));
        }
        #[cfg(feature = "picco")]
        if let Some(on) = self.hw.poll_switch() {
            self.queue.push(Event::SwitchChanged(on));
        }
        #[cfg(feature = "picco")]
        if let Some(event) = self.hw.poll_touch() {
            self.queue.push(Event::Touch(event));
        }
        button.or_else(|| self.queue.pop())
    }

    fn poll_buttons(&mut self) -> Option<Event> {
        let raw = self.read_raw();
        let now = Instant::now();

        if raw != self.candidate {
            // raw deviated from stable; restart hold timer so
            // sub-debounce releases don't accumulate into LongPress
            if self.stable.is_some() && raw != self.stable {
                self.press_since = now;
                self.long_press_fired = false;
                self.last_repeat = now;
            }
            self.candidate = raw;
            self.candidate_since = now;
        }

        let debounced = if now - self.candidate_since >= Duration::from_millis(timing::DEBOUNCE_MS)
        {
            self.candidate
        } else {
            self.stable
        };

        if debounced != self.stable {
            if let Some(old) = self.stable {
                self.queue.push(Event::Release(old));
                self.hold_consumed = false;
            }
            if let Some(new) = debounced {
                self.queue.push(Event::Press(new));
                self.press_since = now;
                self.long_press_fired = false;
                self.last_repeat = now;
            }
            self.stable = debounced;
            return self.queue.pop();
        }

        if let Some(btn) = self.stable
            && !self.hold_consumed
        {
            let held = now - self.press_since;

            if !self.long_press_fired && held >= Duration::from_millis(timing::LONG_PRESS_MS) {
                self.long_press_fired = true;
                self.last_repeat = now;
                log::info!("input: LongPress({:?}) after {}ms", btn, held.as_millis());
                return Some(Event::LongPress(btn));
            }

            if self.long_press_fired
                && (now - self.last_repeat) >= Duration::from_millis(timing::REPEAT_MS)
            {
                self.last_repeat = now;
                return Some(Event::Repeat(btn));
            }
        }

        None
    }

    fn read_raw(&mut self) -> Option<Button> {
        let power_low = crate::board::power_button_is_low();
        if power_low {
            return Some(Button::Power);
        }

        #[cfg(feature = "x4")]
        {
            let mv1 = self.read_averaged_row1();
            let mv2 = self.read_averaged_row2();
            decode_ladder(mv1, ROW1_THRESHOLDS).or_else(|| decode_ladder(mv2, ROW2_THRESHOLDS))
        }
        #[cfg(feature = "picco")]
        {
            self.hw.read_button()
        }
    }

    #[cfg(feature = "x4")]
    fn read_averaged_row1(&mut self) -> u16 {
        read_averaged!(self.hw.adc, &mut self.hw.row1)
    }

    #[cfg(feature = "x4")]
    fn read_averaged_row2(&mut self) -> u16 {
        read_averaged!(self.hw.adc, &mut self.hw.row2)
    }

    pub fn read_battery(&mut self) -> Reading {
        #[cfg(feature = "picco")]
        let charge = self.hw.service_charger();
        #[cfg(feature = "x4")]
        let charge = super::battery::ChargeState::Unknown;
        let adc_mv = read_averaged!(self.hw.adc, &mut self.hw.battery);
        Reading {
            millivolts: super::battery::adc_to_battery_mv(adc_mv),
            charge,
        }
    }

    #[cfg(feature = "picco")]
    pub fn set_frontlight(&mut self, levels: super::light_levels::LightLevels) {
        self.hw.set_frontlight(levels);
    }

    #[cfg(feature = "picco")]
    pub fn set_switch_inverts(&mut self, inverts: bool) {
        self.hw.set_switch_inverts(inverts);
    }

    pub fn read_clock_utc(&mut self) -> Option<super::rtc_clock::ClockTime> {
        self.hw.read_clock_utc()
    }

    pub fn write_clock_utc(&mut self, time: super::rtc_clock::ClockTime) {
        self.hw.write_clock_utc(time);
    }

    #[cfg(feature = "picco")]
    pub fn prepare_sleep(&mut self) -> bool {
        self.hw.prepare_sleep()
    }
}
