// embassy spawned tasks: input polling, housekeeping, idle sleep

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer};

use crate::drivers::battery::{EmptyDetector, Reading};
use crate::drivers::input::InputDriver;

use super::timing;

pub use super::input_events::{INPUT_EVENTS, next_input, try_next_input};

// signal input_task to reset hold timers after a navigation event is consumed
pub static RESET_HOLD: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[inline]
pub fn request_hold_reset() {
    RESET_HOLD.signal(());
}

// Wake the main scheduler loop when a non-input event (battery, clock,
// housekeeping, idle sleep, or background worker result) is ready.
pub static WAKE_SCHEDULER: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[inline]
pub fn wake_scheduler() {
    WAKE_SCHEDULER.signal(());
}

pub static BATTERY: Signal<CriticalSectionRawMutex, Reading> = Signal::new();
#[cfg(feature = "picco")]
pub static PREPARE_INPUT_SLEEP: Signal<CriticalSectionRawMutex, ()> = Signal::new();
#[cfg(feature = "picco")]
pub static INPUT_SLEEP_READY: Signal<CriticalSectionRawMutex, bool> = Signal::new();
#[cfg(feature = "picco")]
pub static FRONTLIGHT_LEVELS: Signal<
    CriticalSectionRawMutex,
    crate::drivers::light_levels::LightLevels,
> = Signal::new();
#[cfg(feature = "picco")]
pub static SWITCH_INVERTS: Signal<CriticalSectionRawMutex, bool> = Signal::new();
pub static CLOCK_UTC: Signal<
    CriticalSectionRawMutex,
    Option<crate::drivers::rtc_clock::ClockTime>,
> = Signal::new();
pub static SET_CLOCK_UTC: Signal<CriticalSectionRawMutex, crate::drivers::rtc_clock::ClockTime> =
    Signal::new();

#[embassy_executor::task]
pub async fn input_task(mut input: InputDriver) -> ! {
    let mut idle_ticks: u32 = 0;
    let mut next_battery_read = Instant::now();
    let mut empty = EmptyDetector::default();

    loop {
        // adaptive polling: fast rate during active input, slow when idle
        let tick_ms = if idle_ticks >= timing::INPUT_IDLE_TICKS {
            timing::INPUT_TICK_SLOW_MS
        } else {
            timing::INPUT_TICK_FAST_MS
        };
        Timer::after(Duration::from_millis(tick_ms)).await;

        #[cfg(feature = "picco")]
        if let Some(levels) = FRONTLIGHT_LEVELS.try_take() {
            input.set_frontlight(levels);
        }

        #[cfg(feature = "picco")]
        if let Some(inverts) = SWITCH_INVERTS.try_take() {
            input.set_switch_inverts(inverts);
        }

        if let Some(utc) = SET_CLOCK_UTC.try_take() {
            input.write_clock_utc(utc);
            CLOCK_UTC.signal(Some(utc));
            wake_scheduler();
        }

        #[cfg(feature = "picco")]
        if PREPARE_INPUT_SLEEP.try_take().is_some() {
            INPUT_SLEEP_READY.signal(input.prepare_sleep());
        }

        if RESET_HOLD.try_take().is_some() {
            input.reset_hold_state();
        }

        if let Some(ev) = input.poll() {
            super::input_events::submit_input(ev).await;
            IDLE_RESET.signal(());
            idle_ticks = 0; // reset to fast polling on any event
        } else {
            idle_ticks = idle_ticks.saturating_add(1);
        }

        // Use elapsed time rather than input-loop iterations.  The loop
        // intentionally changes from 10 ms to 50 ms while idle.
        if Instant::now() >= next_battery_read {
            let reading = input.read_battery();
            BATTERY.signal(reading);
            CLOCK_UTC.signal(input.read_clock_utc());
            wake_scheduler();
            let secs = if reading.is_empty() {
                timing::BATTERY_LOW_INTERVAL_SECS
            } else {
                timing::BATTERY_INTERVAL_SECS
            };
            next_battery_read = Instant::now() + Duration::from_secs(secs);
            // Checked here because this task keeps running in every mode,
            // including Wi-Fi upload.
            if empty.update(reading) {
                #[cfg(feature = "picco")]
                super::input_events::submit_input(crate::drivers::input::Event::BatteryEmpty).await;
            }
        }
    }
}

pub static STATUS_DUE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
pub static SD_CHECK_DUE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
pub static BOOKMARK_FLUSH_DUE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[embassy_executor::task]
pub async fn housekeeping_task() -> ! {
    Timer::after(Duration::from_secs(timing::HOUSEKEEPING_INITIAL_DELAY_SECS)).await;

    let mut status_ticker = Ticker::every(Duration::from_secs(timing::STATUS_INTERVAL_SECS));
    let mut sd_ticker = Ticker::every(Duration::from_secs(timing::SD_CHECK_INTERVAL_SECS));

    Timer::after(Duration::from_secs(timing::BOOKMARK_FLUSH_STAGGER_SECS)).await;
    let mut bm_ticker = Ticker::every(Duration::from_secs(timing::BOOKMARK_FLUSH_INTERVAL_SECS));

    loop {
        use embassy_futures::select::{Either3, select3};

        match select3(status_ticker.next(), sd_ticker.next(), bm_ticker.next()).await {
            Either3::First(_) => STATUS_DUE.signal(()),
            Either3::Second(_) => SD_CHECK_DUE.signal(()),
            Either3::Third(_) => BOOKMARK_FLUSH_DUE.signal(()),
        }
        wake_scheduler();
    }
}

pub static IDLE_TIMEOUT_MINS: Signal<CriticalSectionRawMutex, u16> = Signal::new();
pub static IDLE_RESET: Signal<CriticalSectionRawMutex, ()> = Signal::new();
pub static IDLE_SLEEP_DUE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[inline]
pub fn set_idle_timeout(minutes: u16) {
    IDLE_TIMEOUT_MINS.signal(minutes);
}

// The timeout is re-sent with every status tick, so it must not restart the
// countdown; only activity does.
#[embassy_executor::task]
pub async fn idle_timeout_task() -> ! {
    use embassy_futures::select::{Either3, select3};

    let mut timeout_mins = 0;
    let mut last_activity = Instant::now();
    loop {
        let due = async {
            if timeout_mins == 0 {
                core::future::pending::<()>().await;
            }
            Timer::at(last_activity + Duration::from_secs(timeout_mins as u64 * 60)).await;
        };
        match select3(IDLE_RESET.wait(), IDLE_TIMEOUT_MINS.wait(), due).await {
            Either3::First(()) => last_activity = Instant::now(),
            Either3::Second(minutes) => timeout_mins = minutes,
            Either3::Third(()) => {
                IDLE_SLEEP_DUE.signal(());
                wake_scheduler();
                last_activity = Instant::now();
            }
        }
    }
}
