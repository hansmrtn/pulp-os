use super::frontlight_switch::SwitchDebouncer;
use super::light_levels::LightLevels;
use embedded_hal::i2c::I2c;

const ADDRESS: u8 = 0x38;

pub struct Frontlight {
    switch: SwitchDebouncer,
    levels: LightLevels,
    applied: Option<(bool, LightLevels)>,
    retry_at: u64,
}

#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::vec::Vec;
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    struct Bus {
        registers: [u8; 128],
        writes: Vec<[u8; 2]>,
        fail_next: bool,
    }

    impl Default for Bus {
        fn default() -> Self {
            Self {
                registers: [0; 128],
                writes: Vec::new(),
                fail_next: false,
            }
        }
    }

    impl ErrorType for Bus {
        type Error = ErrorKind;
    }

    impl I2c for Bus {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, ADDRESS);
            if core::mem::take(&mut self.fail_next) {
                return Err(ErrorKind::Other);
            }
            let mut register = 0;
            for operation in operations {
                match operation {
                    Operation::Write(bytes) => {
                        register = bytes[0] as usize;
                        for &value in &bytes[1..] {
                            self.registers[register] = value;
                            self.writes.push([register as u8, value]);
                            register += 1;
                        }
                    }
                    Operation::Read(bytes) => {
                        for byte in bytes.iter_mut() {
                            *byte = self.registers[register];
                            register += 1;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn switch_is_master_and_off_preferences_apply_on_enable() {
        let mut bus = Bus::default();
        let mut light = Frontlight::new(false);
        assert_eq!(light.poll(&mut bus, false, 0), Some(false));
        let writes = bus.writes.len();
        let levels = LightLevels {
            brightness: 80,
            warmth: 75,
        };
        light.set_levels(levels);
        assert_eq!(light.poll(&mut bus, false, 50), None);
        assert_eq!(bus.writes.len(), writes);
        assert_eq!(light.poll(&mut bus, true, 100), None);
        assert_eq!(light.poll(&mut bus, true, 130), Some(true));
        assert_eq!(bus.registers[3..7], levels.channels());
        light.poll(&mut bus, false, 200);
        assert_eq!(light.poll(&mut bus, false, 230), Some(false));
        assert_eq!(bus.registers[0] & 0x96, 0x80);
    }

    #[test]
    fn live_updates_are_throttled_without_reconfiguring_and_sleep_restores_levels() {
        let mut bus = Bus::default();
        let mut light = Frontlight::new(true);
        assert_eq!(light.poll(&mut bus, true, 0), Some(true));
        let levels = LightLevels {
            brightness: 70,
            warmth: 100,
        };
        light.set_levels(levels);
        let writes = bus.writes.len();
        light.poll(&mut bus, true, 39);
        assert_eq!(bus.writes.len(), writes);
        light.poll(&mut bus, true, 40);
        assert_eq!(bus.registers[3..7], levels.channels());
        assert_eq!(
            bus.writes.iter().filter(|write| write[0] == 0x50).count(),
            1
        );
        assert_eq!(bus.registers[0] & 6, 2);
        light.off(&mut bus).unwrap();
        assert_eq!(bus.registers[0] & 0x96, 0x80);
        assert_eq!(light.poll(&mut bus, true, 100), Some(true));
        assert_eq!(bus.registers[3..7], levels.channels());
        assert_eq!(
            bus.writes.iter().filter(|write| write[0] == 0x50).count(),
            2
        );
    }

    #[test]
    fn zero_brightness_stays_off_and_failed_writes_retry_latest_preferences() {
        let mut bus = Bus::default();
        let mut light = Frontlight::new(true);
        light.set_levels(LightLevels {
            brightness: 0,
            warmth: 50,
        });
        assert_eq!(light.poll(&mut bus, true, 0), Some(false));
        assert_eq!(bus.registers[0] & 0x96, 0x80);
        let levels = LightLevels {
            brightness: 60,
            warmth: 10,
        };
        light.set_levels(levels);
        bus.fail_next = true;
        assert_eq!(light.poll(&mut bus, true, 50), None);
        let writes = bus.writes.len();
        assert_eq!(light.poll(&mut bus, true, 1049), None);
        assert_eq!(bus.writes.len(), writes);
        assert_eq!(light.poll(&mut bus, true, 1050), Some(true));
        assert_eq!(bus.registers[3..7], levels.channels());
    }
}

impl Frontlight {
    pub fn new(on: bool) -> Self {
        Self {
            switch: SwitchDebouncer::new(on),
            levels: LightLevels::default(),
            applied: None,
            retry_at: 0,
        }
    }

    pub fn set_levels(&mut self, levels: LightLevels) {
        self.levels = LightLevels {
            brightness: levels.brightness.min(100),
            warmth: levels.warmth.min(100),
        };
    }

    pub fn poll<I: I2c>(&mut self, bus: &mut I, switch_on: bool, now_ms: u64) -> Option<bool> {
        let on = self.switch.update(switch_on, now_ms) && self.levels.brightness > 0;
        let was_on = self.applied.map(|(on, _)| on);
        if self.applied == Some((on, self.levels)) || (!on && was_on == Some(false)) {
            return None;
        }
        if now_ms < self.retry_at {
            return None;
        }
        if let Err(error) = Self::apply(bus, on, self.levels, was_on == Some(true)) {
            log::warn!("Picco: frontlight I2C error: {:?}", error);
            self.applied = None;
            self.retry_at = now_ms.saturating_add(1000);
            return None;
        }
        self.applied = Some((on, self.levels));
        self.retry_at = now_ms.saturating_add(40);
        if was_on != Some(on) {
            log::info!("Picco: frontlight {}", if on { "on" } else { "off" });
            Some(on)
        } else {
            None
        }
    }

    pub fn off<I: I2c>(&mut self, bus: &mut I) -> Result<(), I::Error> {
        Self::apply(bus, false, self.levels, false)?;
        self.applied = Some((false, self.levels));
        Ok(())
    }

    fn update<I: I2c>(bus: &mut I, register: u8, mask: u8, value: u8) -> Result<(), I::Error> {
        let mut current = [0];
        bus.write_read(ADDRESS, &[register], &mut current)?;
        bus.write(ADDRESS, &[register, (current[0] & !mask) | (value & mask)])
    }

    fn apply<I: I2c>(
        bus: &mut I,
        on: bool,
        levels: LightLevels,
        configured: bool,
    ) -> Result<(), I::Error> {
        if !on {
            Self::update(bus, 0, 0x14, 0)?;
            Self::update(bus, 0, 0x0b, 0)?;
            return Self::update(bus, 0, 0x80, 0x80);
        }
        if !configured {
            Self::update(bus, 0, 0x80, 0)?;
            esp_hal::delay::Delay::new().delay_millis(2);
            bus.write(ADDRESS, &[0x50, 3])?;
            Self::update(bus, 1, 7, 0)?;
            bus.write(ADDRESS, &[2, 0x38])?;
        }
        let [cool, warm, ci, wi] = levels.channels();
        bus.write(ADDRESS, &[3, cool])?;
        bus.write(ADDRESS, &[4, warm])?;
        Self::update(bus, 5, 0x1f, ci)?;
        Self::update(bus, 6, 0x1f, wi)?;
        Self::update(bus, 0, 0x14, if cool > 0 && ci > 0 { 4 } else { 0 })?;
        Self::update(bus, 0, 0x0b, if warm > 0 && wi > 0 { 2 } else { 0 })
    }
}
