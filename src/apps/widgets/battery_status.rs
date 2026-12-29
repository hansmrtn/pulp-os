// Battery and clock line shown at the top of Home on Picco.
use crate::drivers::battery::{ChargeState, Reading};
use crate::drivers::rtc_clock::ClockTime;
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::ui::{Alignment, Region, StackFmt};
use core::fmt::Write;

pub const CLOCK_REGION: Region = Region::new(24, 16, 160, 24);
pub const REGION: Region = Region::new(216, 16, 240, 24);
const LOW: u8 = 10;

#[derive(Default)]
pub struct BatteryStatus {
    shown: Option<Reading>,
    shown_hm: Option<(u8, u8)>,
}

impl BatteryStatus {
    // True when the line should be redrawn. Readings wander by a percent, and
    // every change costs a screen refresh.
    pub fn update(&mut self, now: Reading) -> bool {
        let changed = self.shown.is_none_or(|shown| {
            shown.charge != now.charge
                || match (shown.percent(), now.percent()) {
                    (Some(a), Some(b)) => a.abs_diff(b) >= 2 || (a <= LOW) != (b <= LOW),
                    (a, b) => a != b,
                }
        });
        if changed {
            self.shown = Some(now);
        }
        changed
    }

    pub fn update_clock(&mut self, utc: Option<ClockTime>, tz_offset: i8) -> bool {
        let hm = utc.map(|t| t.local_hm(tz_offset));
        if self.shown_hm != hm {
            self.shown_hm = hm;
            true
        } else {
            false
        }
    }

    pub fn label(&self) -> StackFmt<32> {
        let mut out = StackFmt::new();
        let Some(reading) = self.shown else {
            return out;
        };
        let _ = match (reading.charge, reading.percent()) {
            (ChargeState::BatteryFault, _) => write!(out, "Battery fault"),
            (_, None) => write!(out, "Battery not detected"),
            (ChargeState::Charging, Some(p)) => write!(out, "Charging {p}%"),
            (ChargeState::Full, _) => write!(out, "Charged"),
            (ChargeState::Idle, Some(p)) => write!(out, "Not charging {p}%"),
            (_, Some(p)) if p <= LOW => write!(out, "Low battery {p}%"),
            (_, Some(p)) => write!(out, "{p}%"),
        };
        out
    }

    pub fn draw(&self, strip: &mut StripBuffer) {
        if let Some((h, m)) = self.shown_hm {
            let mut clk = StackFmt::<8>::new();
            let _ = write!(clk, "{:02}:{:02}", h, m);
            super::touch_ui::text(
                strip,
                CLOCK_REGION,
                clk.as_str(),
                fonts::chrome_font(),
                Alignment::CenterLeft,
            );
        } else {
            super::touch_ui::text(
                strip,
                CLOCK_REGION,
                "pulp-os",
                fonts::chrome_font(),
                Alignment::CenterLeft,
            );
        }
        super::touch_ui::text(
            strip,
            REGION,
            self.label().as_str(),
            fonts::chrome_font(),
            Alignment::CenterRight,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millivolts: u16, charge: ChargeState) -> Reading {
        Reading { millivolts, charge }
    }

    #[test]
    fn says_what_is_wrong_instead_of_showing_a_made_up_percentage() {
        const MID_MV: u16 = if cfg!(feature = "picco") { 3876 } else { 3870 };
        const LOW_LABEL: &str = if cfg!(feature = "picco") {
            "Low battery 7%"
        } else {
            "Low battery 10%"
        };
        const CHARGE_LABEL: &str = if cfg!(feature = "picco") {
            "Charging 7%"
        } else {
            "Charging 10%"
        };
        let mut status = BatteryStatus::default();
        for (reading, label) in [
            (at(MID_MV, ChargeState::OnBattery), "60%"),
            (at(3600, ChargeState::OnBattery), LOW_LABEL),
            (at(3600, ChargeState::Charging), CHARGE_LABEL),
            (at(MID_MV, ChargeState::Idle), "Not charging 60%"),
            // both taken from a device whose battery had failed
            (at(4196, ChargeState::BatteryFault), "Battery fault"),
            (at(2206, ChargeState::Idle), "Battery not detected"),
        ] {
            assert!(status.update(reading), "{label}");
            assert_eq!(status.label().as_str(), label);
        }
    }

    #[test]
    fn small_wobbles_do_not_refresh_the_screen() {
        let mut status = BatteryStatus::default();
        assert!(status.update(at(3876, ChargeState::OnBattery)));
        for mv in [3870, 3880, 3872, 3879] {
            assert!(!status.update(at(mv, ChargeState::OnBattery)));
        }
        assert!(status.update(at(3850, ChargeState::OnBattery)));
    }
}
