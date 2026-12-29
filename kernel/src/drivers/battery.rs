// battery voltage estimation, generic over board calibration
// board-specific divider ratio and discharge curve live in board::battery

use crate::board::battery::{DISCHARGE_CURVE, DIVIDER_MULT, EMPTY_MV};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeState {
    // the board cannot tell, or its charger did not answer
    Unknown,
    OnBattery,
    // external power, but not charging
    Idle,
    Charging,
    Full,
    BatteryFault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub millivolts: u16,
    pub charge: ChargeState,
}

impl Reading {
    // None when the voltage cannot be the cell's: a failed conversion, or a
    // charger with no working battery behind it.
    pub fn percent(&self) -> Option<u8> {
        let plausible = (2500..=4500).contains(&self.millivolts);
        (plausible && self.charge != ChargeState::BatteryFault)
            .then(|| battery_percentage(self.millivolts))
    }

    // Running on a cell that must not be drained further.
    pub fn is_empty(&self) -> bool {
        let on_battery = matches!(self.charge, ChargeState::OnBattery | ChargeState::Unknown);
        on_battery
            && EMPTY_MV.is_some_and(|empty| self.percent().is_some() && self.millivolts <= empty)
    }
}

// Requires a run of empty readings, so one sag during a screen refresh does
// not turn the device off.
#[derive(Default)]
pub struct EmptyDetector {
    run: u8,
}

impl EmptyDetector {
    pub const READINGS: u8 = 3;

    pub fn update(&mut self, reading: Reading) -> bool {
        self.run = if reading.is_empty() {
            self.run.saturating_add(1)
        } else {
            0
        };
        self.run >= Self::READINGS
    }
}

pub fn adc_to_battery_mv(adc_mv: u16) -> u16 {
    (adc_mv as u32 * DIVIDER_MULT) as u16
}

pub fn battery_percentage(battery_mv: u16) -> u8 {
    let mv = battery_mv as u32;

    if mv >= DISCHARGE_CURVE[0].0 {
        return DISCHARGE_CURVE[0].1;
    }

    let last = DISCHARGE_CURVE.len() - 1;
    if mv <= DISCHARGE_CURVE[last].0 {
        return DISCHARGE_CURVE[last].1;
    }

    let mut i = 0;
    while i + 1 < DISCHARGE_CURVE.len() {
        let (mv_hi, pct_hi) = DISCHARGE_CURVE[i];
        let (mv_lo, pct_lo) = DISCHARGE_CURVE[i + 1];
        if mv >= mv_lo {
            let span_mv = mv_hi - mv_lo;
            if span_mv == 0 {
                return pct_hi;
            }
            let span_pct = (pct_hi - pct_lo) as u32;
            let frac = mv - mv_lo;
            return (pct_lo as u32 + frac * span_pct / span_mv) as u8;
        }
        i += 1;
    }

    0
}

#[cfg(all(test, feature = "picco"))]
mod tests {
    use super::*;

    fn at(millivolts: u16, charge: ChargeState) -> Reading {
        Reading { millivolts, charge }
    }

    #[test]
    fn a_draining_cell_shuts_down_long_before_it_is_damaged() {
        let mut detector = EmptyDetector::default();
        let mut stopped_at = None;
        for mv in (2200..=4300).rev().step_by(5) {
            if detector.update(at(mv, ChargeState::OnBattery)) {
                stopped_at = Some(mv);
                break;
            }
        }
        assert!(stopped_at.is_some_and(|mv| (3350..=3400).contains(&mv)));
    }

    #[test]
    fn sags_bad_readings_and_external_power_do_not_shut_down() {
        let mut detector = EmptyDetector::default();
        for reading in [
            at(3390, ChargeState::OnBattery),
            at(3390, ChargeState::OnBattery),
            at(3450, ChargeState::OnBattery),
        ]
        .into_iter()
        .cycle()
        .take(30)
        {
            assert!(!detector.update(reading));
        }
        for reading in [
            at(0, ChargeState::OnBattery),
            at(3200, ChargeState::Charging),
            at(3200, ChargeState::Idle),
            at(3250, ChargeState::BatteryFault),
        ] {
            for _ in 0..10 {
                assert!(!detector.update(reading), "{reading:?}");
            }
        }
        // an unreadable charger must not disable the protection
        assert!(at(3300, ChargeState::Unknown).is_empty());
    }

    #[test]
    fn a_failed_battery_never_shows_a_percentage() {
        assert_eq!(at(4196, ChargeState::BatteryFault).percent(), None);
        assert_eq!(at(2206, ChargeState::Idle).percent(), None);
        assert_eq!(at(4305, ChargeState::Full).percent(), Some(100));
    }
}
