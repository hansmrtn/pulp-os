#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchEvent {
    Press {
        x: u16,
        y: u16,
    },
    Tap {
        x: u16,
        y: u16,
    },
    Hold {
        x: u16,
        y: u16,
    },
    Drag {
        start_x: u16,
        start_y: u16,
        x: u16,
        y: u16,
    },
    Swipe {
        start_x: u16,
        start_y: u16,
        x: u16,
        y: u16,
    },
    // the contact ended without being a tap or swipe; clears press feedback
    Cancel,
}

pub fn pulls_down(touch: TouchEvent) -> bool {
    match touch {
        TouchEvent::Drag {
            start_x,
            start_y,
            x,
            y,
        }
        | TouchEvent::Swipe {
            start_x,
            start_y,
            x,
            y,
        } => {
            let dx = x as i16 - start_x as i16;
            let dy = y as i16 - start_y as i16;
            start_y < 40 && dy >= 48 && dy.unsigned_abs() > dx.unsigned_abs()
        }
        _ => false,
    }
}

pub fn goes_home(touch: TouchEvent) -> bool {
    match touch {
        TouchEvent::Drag {
            start_x,
            start_y,
            x,
            y,
        }
        | TouchEvent::Swipe {
            start_x,
            start_y,
            x,
            y,
        } => {
            let dx = x as i16 - start_x as i16;
            let dy = y as i16 - start_y as i16;
            start_y >= 760 && dy <= -56 && dy.unsigned_abs() > dx.unsigned_abs()
        }
        _ => false,
    }
}

// PIP touch reports contain a seven-byte header and ten-byte contact records.
pub fn decode_report(report: &[u8]) -> Option<Option<(u16, u16)>> {
    if report.len() < 7 || report[2] != 1 {
        return None;
    }
    let count = (report[5] & 0x1f) as usize;
    if report.len() < 7 + count * 10 {
        return None;
    }
    if count != 1 {
        return Some(None);
    }
    let contact = &report[7..17];
    if (contact[1] >> 5) & 3 == 3 {
        return Some(None);
    }
    let x = u16::from_le_bytes([contact[2], contact[3]]);
    let y = u16::from_le_bytes([contact[4], contact[5]]);
    if x >= 480 || y >= 800 {
        return None;
    }
    Some(Some((479 - x, 799 - y)))
}

#[derive(Default)]
pub struct TouchTracker {
    start: Option<(u16, u16)>,
    last: (u16, u16),
    emitted: (u16, u16),
    dragged: bool,
    held: bool,
    started_at: u64,
    updated_at: u64,
    cancelled: bool,
}

impl TouchTracker {
    pub fn update(&mut self, report: &[u8], now_ms: u64) -> Option<TouchEvent> {
        let point = decode_report(report)?;
        self.updated_at = now_ms;
        if (report[5] & 0x1f) > 1 {
            self.cancelled = true;
            return self.start.take().map(|_| TouchEvent::Cancel);
        }
        match point {
            Some(point) => {
                if self.cancelled {
                    return None;
                }
                if self.start.is_none() {
                    self.start = Some(point);
                    self.last = point;
                    self.emitted = point;
                    self.dragged = false;
                    self.held = false;
                    self.started_at = now_ms;
                    return Some(TouchEvent::Press {
                        x: point.0,
                        y: point.1,
                    });
                }
                self.last = point;
                let (start_x, start_y) = self.start?;
                let distance = point.0.abs_diff(start_x).max(point.1.abs_diff(start_y));
                if distance >= 10 {
                    self.dragged = true;
                }
                if self.dragged
                    && point
                        .0
                        .abs_diff(self.emitted.0)
                        .max(point.1.abs_diff(self.emitted.1))
                        >= 6
                {
                    self.emitted = point;
                    return Some(TouchEvent::Drag {
                        start_x,
                        start_y,
                        x: point.0,
                        y: point.1,
                    });
                }
                None
            }
            None => {
                self.cancelled = false;
                let (x, y) = self.start.take()?;
                if self.dragged {
                    Some(TouchEvent::Swipe {
                        start_x: x,
                        start_y: y,
                        x: self.last.0,
                        y: self.last.1,
                    })
                } else if self.held {
                    Some(TouchEvent::Cancel)
                } else {
                    Some(TouchEvent::Tap { x, y })
                }
            }
        }
    }

    pub fn hold(&mut self, now_ms: u64) -> Option<TouchEvent> {
        if self.dragged
            || self.held
            || self.cancelled
            || now_ms.saturating_sub(self.started_at) < 600
        {
            return None;
        }
        let (x, y) = self.start?;
        self.held = true;
        Some(TouchEvent::Hold { x, y })
    }

    // the controller went quiet without reporting a release
    pub fn expire(&mut self, now_ms: u64) -> Option<TouchEvent> {
        if now_ms.saturating_sub(self.updated_at) < 3000 {
            return None;
        }
        self.cancelled = false;
        self.start.take().map(|_| TouchEvent::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contact(x: u16, y: u16, event: u8) -> [u8; 17] {
        let mut report = [0; 17];
        report[0] = 17;
        report[2] = 1;
        report[5] = 1;
        report[8] = event << 5;
        report[9..11].copy_from_slice(&x.to_le_bytes());
        report[11..13].copy_from_slice(&y.to_le_bytes());
        report
    }

    #[test]
    fn tap_emits_once_on_release_in_portrait_coordinates() {
        let mut tracker = TouchTracker::default();
        assert_eq!(
            tracker.update(&contact(100, 200, 0), 1),
            Some(TouchEvent::Press { x: 379, y: 599 })
        );
        assert_eq!(tracker.update(&contact(102, 202, 1), 10), None);
        assert_eq!(
            tracker.update(&contact(102, 202, 3), 20),
            Some(TouchEvent::Tap { x: 379, y: 599 })
        );
        assert_eq!(tracker.update(&contact(102, 202, 3), 30), None);
    }

    #[test]
    fn swipe_does_not_activate_a_tapped_item() {
        let mut tracker = TouchTracker::default();
        tracker.update(&contact(100, 200, 0), 1);
        tracker.update(&contact(200, 210, 1), 10);
        assert_eq!(
            tracker.update(&contact(200, 210, 3), 20),
            Some(TouchEvent::Swipe {
                start_x: 379,
                start_y: 599,
                x: 279,
                y: 589
            })
        );
    }

    #[test]
    fn drag_reports_origin_and_never_becomes_a_tap_after_returning() {
        let mut tracker = TouchTracker::default();
        tracker.update(&contact(100, 200, 0), 1);
        assert_eq!(
            tracker.update(&contact(120, 200, 1), 10),
            Some(TouchEvent::Drag {
                start_x: 379,
                start_y: 599,
                x: 359,
                y: 599
            })
        );
        assert_eq!(tracker.update(&contact(123, 200, 1), 20), None);
        tracker.update(&contact(100, 200, 1), 30);
        assert_eq!(
            tracker.update(&contact(100, 200, 3), 40),
            Some(TouchEvent::Swipe {
                start_x: 379,
                start_y: 599,
                x: 379,
                y: 599
            })
        );
    }

    #[test]
    fn pull_down_requires_top_origin_and_vertical_motion() {
        assert!(pulls_down(TouchEvent::Drag {
            start_x: 200,
            start_y: 10,
            x: 210,
            y: 80
        }));
        assert!(pulls_down(TouchEvent::Swipe {
            start_x: 200,
            start_y: 10,
            x: 210,
            y: 80
        }));
        assert!(!pulls_down(TouchEvent::Drag {
            start_x: 200,
            start_y: 100,
            x: 210,
            y: 180
        }));
        assert!(!pulls_down(TouchEvent::Swipe {
            start_x: 200,
            start_y: 10,
            x: 100,
            y: 80
        }));
        assert!(!pulls_down(TouchEvent::Swipe {
            start_x: 200,
            start_y: 10,
            x: 200,
            y: 40
        }));
        assert!(!pulls_down(TouchEvent::Tap { x: 200, y: 10 }));
    }

    #[test]
    fn truncated_and_out_of_range_contacts_are_ignored() {
        assert_eq!(decode_report(&contact(480, 0, 0)), None);
        assert_eq!(decode_report(&contact(0, 800, 0)), None);
        assert_eq!(decode_report(&contact(0, 0, 0)[..16]), None);
    }

    #[test]
    fn stationary_hold_emits_once_and_does_not_open_the_book_on_release() {
        let mut tracker = TouchTracker::default();
        tracker.update(&contact(100, 200, 0), 1);
        assert_eq!(tracker.hold(600), None);
        assert_eq!(tracker.hold(601), Some(TouchEvent::Hold { x: 379, y: 599 }));
        assert_eq!(tracker.hold(800), None);
        assert_eq!(
            tracker.update(&contact(100, 200, 3), 900),
            Some(TouchEvent::Cancel)
        );
        tracker.update(&contact(100, 200, 0), 1000);
        tracker.update(&contact(130, 200, 1), 1010);
        assert_eq!(tracker.hold(1700), None);
    }

    #[test]
    fn home_swipe_requires_an_upward_bottom_edge_gesture() {
        assert!(goes_home(TouchEvent::Drag {
            start_x: 200,
            start_y: 790,
            x: 210,
            y: 720
        }));
        assert!(goes_home(TouchEvent::Swipe {
            start_x: 200,
            start_y: 760,
            x: 190,
            y: 700
        }));
        assert!(!goes_home(TouchEvent::Swipe {
            start_x: 200,
            start_y: 750,
            x: 200,
            y: 650
        }));
        assert!(!goes_home(TouchEvent::Swipe {
            start_x: 200,
            start_y: 790,
            x: 100,
            y: 720
        }));
        assert!(!goes_home(TouchEvent::Tap { x: 200, y: 790 }));
    }

    #[test]
    fn stale_or_multitouch_sequences_do_not_activate_controls() {
        let mut tracker = TouchTracker::default();
        tracker.update(&contact(100, 200, 0), 1);
        assert_eq!(tracker.expire(3000), None);
        assert_eq!(tracker.expire(3001), Some(TouchEvent::Cancel));
        assert_eq!(tracker.expire(6001), None);
        assert_eq!(tracker.update(&contact(100, 200, 3), 3002), None);
        tracker.update(&contact(100, 200, 0), 4000);
        let mut multi = [0; 27];
        multi[2] = 1;
        multi[5] = 2;
        assert_eq!(tracker.update(&multi, 4010), Some(TouchEvent::Cancel));
        assert_eq!(tracker.update(&multi, 4015), None);
        tracker.update(&contact(100, 200, 1), 4020);
        assert_eq!(tracker.update(&contact(100, 200, 3), 4030), None);
    }
}
