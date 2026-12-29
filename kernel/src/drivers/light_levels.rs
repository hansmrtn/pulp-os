#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightLevels {
    pub brightness: u8,
    pub warmth: u8,
}

impl Default for LightLevels {
    fn default() -> Self {
        Self {
            brightness: 50,
            warmth: 50,
        }
    }
}

impl LightLevels {
    pub fn channels(self) -> [u8; 4] {
        if self.brightness == 0 {
            return [0; 4];
        }
        let b = self.brightness.min(100) as u64 - 1;
        let step = (81 * 1024 * 1024 * b * b * b / (99 * 99 * 99)).isqrt() as usize;
        let warm = self.warmth.min(100) as usize * 9 * 1024 / 100;
        let (bi, wi) = (step / 1024, warm / 1024);
        let (bf, wf) = ((step % 1024) as u32, (warm % 1024) as u32);
        let mut result = [0; 4];
        for (channel, value) in result.iter_mut().enumerate() {
            let a = CALIBRATION[wi][bi][channel] as u32;
            let b = CALIBRATION[wi][(bi + 1).min(9)][channel] as u32;
            let c = CALIBRATION[(wi + 1).min(9)][bi][channel] as u32;
            let d = CALIBRATION[(wi + 1).min(9)][(bi + 1).min(9)][channel] as u32;
            *value = ((a * (1024 - bf) * (1024 - wf)
                + b * bf * (1024 - wf)
                + c * (1024 - bf) * wf
                + d * bf * wf
                + 524_288)
                / 1_048_576) as u8;
        }
        result
    }
}

// Recovered Picco calibration: cool/warm PWM, then five-bit current limits.
// Data: Free-Ink/freeink-sdk dae6a49, src/hal/FrontlightManager.cpp.
const CALIBRATION: [[[u8; 4]; 10]; 10] = [
    [
        [1, 0, 24, 0],
        [14, 0, 31, 0],
        [34, 0, 31, 0],
        [55, 0, 31, 0],
        [75, 0, 31, 0],
        [95, 0, 31, 0],
        [116, 0, 31, 0],
        [136, 0, 31, 0],
        [157, 0, 31, 0],
        [177, 0, 31, 0],
    ],
    [
        [1, 1, 19, 0],
        [10, 3, 31, 1],
        [30, 1, 31, 8],
        [50, 1, 31, 19],
        [71, 8, 31, 31],
        [91, 28, 31, 31],
        [112, 48, 31, 31],
        [132, 69, 31, 31],
        [152, 89, 31, 31],
        [173, 110, 31, 31],
    ],
    [
        [1, 3, 17, 2],
        [5, 1, 31, 10],
        [25, 1, 31, 22],
        [46, 12, 31, 31],
        [66, 32, 31, 31],
        [86, 53, 31, 31],
        [107, 73, 31, 31],
        [127, 94, 31, 31],
        [148, 114, 31, 31],
        [168, 134, 31, 31],
    ],
    [
        [1, 2, 14, 7],
        [1, 1, 29, 18],
        [20, 6, 31, 31],
        [40, 27, 31, 31],
        [61, 47, 31, 31],
        [81, 67, 31, 31],
        [101, 88, 31, 31],
        [122, 108, 31, 31],
        [142, 129, 31, 31],
        [162, 149, 31, 31],
    ],
    [
        [2, 1, 10, 12],
        [1, 1, 23, 26],
        [13, 16, 31, 31],
        [34, 37, 31, 31],
        [54, 57, 31, 31],
        [74, 78, 31, 31],
        [95, 98, 31, 31],
        [115, 118, 31, 31],
        [136, 139, 31, 31],
        [156, 159, 31, 31],
    ],
    [
        [1, 2, 7, 16],
        [1, 4, 17, 31],
        [5, 24, 31, 31],
        [26, 45, 31, 31],
        [46, 65, 31, 31],
        [66, 86, 31, 31],
        [87, 106, 31, 31],
        [107, 126, 31, 31],
        [128, 147, 31, 31],
        [148, 167, 31, 31],
    ],
    [
        [3, 1, 3, 21],
        [2, 11, 11, 31],
        [1, 31, 25, 31],
        [15, 51, 31, 31],
        [36, 72, 31, 31],
        [56, 92, 31, 31],
        [76, 113, 31, 31],
        [97, 133, 31, 31],
        [117, 153, 31, 31],
        [138, 174, 31, 31],
    ],
    [
        [2, 1, 0, 26],
        [2, 16, 5, 31],
        [2, 37, 14, 31],
        [1, 57, 31, 31],
        [21, 77, 31, 31],
        [42, 98, 31, 31],
        [62, 118, 31, 31],
        [82, 138, 31, 31],
        [103, 159, 31, 31],
        [123, 179, 31, 31],
    ],
    [
        [1, 1, 0, 26],
        [1, 21, 0, 31],
        [1, 41, 4, 31],
        [1, 62, 12, 31],
        [1, 82, 26, 31],
        [17, 102, 31, 31],
        [37, 123, 31, 31],
        [58, 143, 31, 31],
        [78, 164, 31, 31],
        [98, 184, 31, 31],
    ],
    [
        [0, 5, 0, 31],
        [0, 25, 0, 31],
        [0, 46, 0, 31],
        [0, 66, 0, 31],
        [0, 86, 0, 31],
        [0, 107, 0, 31],
        [0, 127, 0, 31],
        [0, 147, 0, 31],
        [0, 167, 0, 31],
        [0, 184, 0, 31],
    ],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_and_temperature_endpoints_disable_the_other_channel() {
        assert_eq!(LightLevels::default().channels(), [33, 44, 31, 31]);
        assert_eq!(
            LightLevels {
                brightness: 0,
                warmth: 50
            }
            .channels(),
            [0; 4]
        );
        assert_eq!(
            LightLevels {
                brightness: 100,
                warmth: 0
            }
            .channels(),
            [177, 0, 31, 0]
        );
        assert_eq!(
            LightLevels {
                brightness: 100,
                warmth: 100
            }
            .channels(),
            [0, 184, 0, 31]
        );
    }

    #[test]
    fn interpolated_output_stays_within_calibration_and_current_limits() {
        for warmth in 0..=100 {
            for brightness in 1..=100 {
                let [cool, warm, ci, wi] = LightLevels { brightness, warmth }.channels();
                assert!(cool <= 177 && warm <= 184 && ci <= 31 && wi <= 31);
                assert!(ci > 0 || wi > 0);
            }
        }
        assert_eq!(
            LightLevels {
                brightness: 255,
                warmth: 255
            }
            .channels(),
            LightLevels {
                brightness: 100,
                warmth: 100
            }
            .channels()
        );
    }
}
