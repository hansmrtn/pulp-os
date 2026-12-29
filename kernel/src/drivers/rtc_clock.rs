// PCF8563 / BM8563 hardware RTC driver (I2C 0x51) and UTC/local time helpers.
use embedded_hal::i2c::I2c;

const ADDRESS: u8 = 0x51;
const REG_SECONDS: u8 = 0x02;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl ClockTime {
    pub fn local_hm(self, tz_offset_hours: i8) -> (u8, u8) {
        let h = (self.hour as i16 + tz_offset_hours as i16).rem_euclid(24) as u8;
        (h, self.minute)
    }
}

fn from_bcd(b: u8) -> u8 {
    (b >> 4) * 10 + (b & 0x0f)
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

pub fn read_utc<I: I2c>(bus: &mut I) -> Option<ClockTime> {
    let mut raw = [0u8; 7];
    bus.write_read(ADDRESS, &[REG_SECONDS], &mut raw).ok()?;
    // Bit 7 of seconds register is VL (voltage low / clock integrity lost).
    if raw[0] & 0x80 != 0 {
        return None;
    }
    let second = from_bcd(raw[0] & 0x7f);
    let minute = from_bcd(raw[1] & 0x7f);
    let hour = from_bcd(raw[2] & 0x3f);
    let day = from_bcd(raw[3] & 0x3f);
    let month = from_bcd(raw[5] & 0x1f);
    let year = 2000 + from_bcd(raw[6]) as u16;
    if !(2024..=2099).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(ClockTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

pub fn write_utc<I: I2c>(bus: &mut I, t: ClockTime) -> Result<(), I::Error> {
    let yr = t.year.saturating_sub(2000).min(99) as u8;
    let payload = [
        REG_SECONDS,
        to_bcd(t.second.min(59)) & 0x7f, // clears VL bit
        to_bcd(t.minute.min(59)),
        to_bcd(t.hour.min(23)),
        to_bcd(t.day.clamp(1, 31)),
        0, // weekday (unused)
        to_bcd(t.month.clamp(1, 12)),
        to_bcd(yr),
    ];
    bus.write(ADDRESS, &payload)
}

// Convert Unix timestamp (seconds since 1970-01-01 00:00:00 UTC) to ClockTime.
// Howard Hinnant's civil-from-days algorithm.
pub fn unix_to_utc(unix_secs: u64) -> ClockTime {
    let sod = (unix_secs % 86_400) as u32;
    let hour = (sod / 3600) as u8;
    let minute = ((sod % 3600) / 60) as u8;
    let second = (sod % 60) as u8;

    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = (y + if month <= 2 { 1 } else { 0 }) as u16;
    ClockTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_to_utc_handles_known_dates_and_leap_day() {
        // 2024-02-29 23:59:59 UTC
        let leap = unix_to_utc(1_709_251_199);
        assert_eq!(
            leap,
            ClockTime {
                year: 2024,
                month: 2,
                day: 29,
                hour: 23,
                minute: 59,
                second: 59,
            }
        );
        assert_eq!(leap.local_hm(-8), (15, 59));
        assert_eq!(leap.local_hm(2), (1, 59));
    }

    #[test]
    fn bcd_round_trip() {
        for v in 0..=99 {
            assert_eq!(from_bcd(to_bcd(v)), v);
        }
    }
}
