use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
#[cfg(feature = "picco")]
use embassy_sync::signal::Signal;

use crate::drivers::input_event::Event;

pub const INPUT_CHANNEL_CAP: usize = 8;
pub static INPUT_EVENTS: Channel<CriticalSectionRawMutex, Event, INPUT_CHANNEL_CAP> =
    Channel::new();
#[cfg(feature = "picco")]
static TOUCH_MOVE: Signal<CriticalSectionRawMutex, Event> = Signal::new();

pub fn try_next_input() -> Option<Event> {
    if let Ok(event) = INPUT_EVENTS.try_receive() {
        return Some(event);
    }
    #[cfg(feature = "picco")]
    if let Some(event) = TOUCH_MOVE.try_take() {
        return Some(event);
    }
    None
}

pub async fn next_input() -> Event {
    #[cfg(feature = "picco")]
    {
        use embassy_futures::select::{Either, select};
        if let Ok(event) = INPUT_EVENTS.try_receive() {
            return event;
        }
        match select(INPUT_EVENTS.receive(), TOUCH_MOVE.wait()).await {
            Either::First(event) | Either::Second(event) => event,
        }
    }
    #[cfg(feature = "x4")]
    INPUT_EVENTS.receive().await
}

pub async fn submit_input(event: Event) {
    #[cfg(feature = "picco")]
    {
        use crate::drivers::touch::TouchEvent;
        match event {
            Event::Touch(TouchEvent::Drag { .. }) => {
                TOUCH_MOVE.signal(event);
                return;
            }
            // Presses and releases must arrive as pairs; wait for room.
            Event::Touch(_) => {
                let _ = TOUCH_MOVE.try_take();
                INPUT_EVENTS.send(event).await;
                return;
            }
            Event::FrontlightChanged(_) => {
                INPUT_EVENTS.send(event).await;
                return;
            }
            _ => {}
        }
    }
    if INPUT_EVENTS.try_send(event).is_err() {
        log::warn!("input: channel full, dropping {:?}", event);
    }
}

#[cfg(all(test, feature = "picco"))]
mod tests {
    extern crate std;
    use super::*;
    use crate::board::button::Button;
    use crate::drivers::touch::TouchEvent;
    use core::future::Future;
    use core::task::{Context, Poll, Waker};

    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("input should be ready"),
        }
    }

    #[test]
    fn moves_coalesce_without_delaying_buttons_or_replaying_after_release() {
        while INPUT_EVENTS.try_receive().is_ok() {}
        let _ = TOUCH_MOVE.try_take();
        for x in 100..200 {
            ready(submit_input(Event::Touch(TouchEvent::Drag {
                start_x: 100,
                start_y: 200,
                x,
                y: 200,
            })));
        }
        let button = Event::Press(Button::Power);
        ready(submit_input(button));
        assert_eq!(ready(next_input()), button);
        assert_eq!(
            ready(next_input()),
            Event::Touch(TouchEvent::Drag {
                start_x: 100,
                start_y: 200,
                x: 199,
                y: 200,
            })
        );
        ready(submit_input(Event::Touch(TouchEvent::Drag {
            start_x: 100,
            start_y: 200,
            x: 180,
            y: 200,
        })));
        let release = Event::Touch(TouchEvent::Swipe {
            start_x: 100,
            start_y: 200,
            x: 210,
            y: 200,
        });
        ready(submit_input(release));
        assert_eq!(ready(next_input()), release);
        assert!(TOUCH_MOVE.try_take().is_none());
        assert!(INPUT_EVENTS.try_receive().is_err());
    }
}
