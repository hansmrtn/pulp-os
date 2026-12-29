// battery calibration
// both boards read the cell through 100K/100K divider (2:1); ADC 11dB attenuation
// gives 0..2500 mV; multiply by 2 for actual cell voltage

// voltage divider multiplier (100K/100K resistive divider)
pub const DIVIDER_MULT: u32 = 2;

// On battery at or below this, the device shuts down to protect the cell.
#[cfg(feature = "picco")]
pub const EMPTY_MV: Option<u16> = Some(3400);
// X4 cannot tell whether it is on external power, so it only reports.
#[cfg(feature = "x4")]
pub const EMPTY_MV: Option<u16> = None;

// piecewise-linear li-ion discharge curve, sorted descending by mV
#[cfg(feature = "x4")]
pub const DISCHARGE_CURVE: &[(u32, u8)] = &[
    (4200, 100),
    (4060, 90),
    (3980, 80),
    (3920, 70),
    (3870, 60),
    (3830, 50),
    (3790, 40),
    (3750, 30),
    (3700, 20),
    (3600, 10),
    (3400, 5),
    (3000, 0),
];

// Picco's cell and board, from the vendor firmware by way of FreeInk
#[cfg(feature = "picco")]
pub const DISCHARGE_CURVE: &[(u32, u8)] = &[
    (4305, 100),
    (4171, 90),
    (4065, 80),
    (3955, 70),
    (3876, 60),
    (3812, 50),
    (3764, 40),
    (3730, 30),
    (3697, 20),
    (3636, 10),
    (3565, 5),
    (3300, 0),
];
