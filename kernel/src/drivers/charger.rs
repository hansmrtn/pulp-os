// Picco battery charger: AW32001 or SGM41562, depending on the unit.
//
// Both boot with charging disabled and a 160 s watchdog that runs while USB
// power is present. When it expires the charger cuts system power for 4 s,
// which looks like a crash with the light going out. The chip's own charge
// voltage and current limits are left at their conservative defaults.
use super::battery::ChargeState;
use embedded_hal::i2c::I2c;

const AW32001: u8 = 0x49;
const SGM41562: u8 = 0x03;

const REG_POWER: u8 = 0x01;
const CHARGE_DISABLE: u8 = 0x08;
// AW32001 only; not confirmed for the SGM41562
const INPUT_DISABLE: u8 = 0x10;
const CUTOFF: u8 = 0x07;
const CUTOFF_3V03: u8 = 0x07;
const REG_TIMER: u8 = 0x05;
const WATCHDOG: u8 = 0x60;
const REG_STATUS: u8 = 0x08;
const REG_FAULT: u8 = 0x09;
const BATTERY_FAULT: u8 = 0x08;
const REG_CHIP_ID: u8 = 0x0a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Charger {
    address: u8,
}

impl Charger {
    pub fn detect<I: I2c>(bus: &mut I) -> Option<Self> {
        if matches!(read(bus, AW32001, REG_CHIP_ID), Ok(AW32001)) {
            return Some(Self { address: AW32001 });
        }
        read(bus, SGM41562, REG_TIMER)
            .is_ok()
            .then_some(Self { address: SGM41562 })
    }

    // Safe to repeat: writes only what is not already set. The watchdog goes
    // first because its expiry would undo the rest.
    //
    // The cutoff makes the charger itself disconnect the battery at 3.03 V
    // (2.76 V by default), so a hung or crashed system cannot ruin the cell.
    pub fn configure<I: I2c>(&self, bus: &mut I) -> Result<(), I::Error> {
        let power = if self.address == AW32001 {
            (CHARGE_DISABLE | INPUT_DISABLE | CUTOFF, CUTOFF_3V03)
        } else {
            (CHARGE_DISABLE, 0)
        };
        for (register, (mask, wanted)) in [(REG_TIMER, (WATCHDOG, 0)), (REG_POWER, power)] {
            let value = read(bus, self.address, register)?;
            let target = value & !mask | wanted;
            if value != target {
                bus.write(self.address, &[register, target])?;
                log::info!("Picco: charger {register:#04x}: {value:#04x} -> {target:#04x}");
            }
        }
        Ok(())
    }

    pub fn state<I: I2c>(&self, bus: &mut I) -> Result<ChargeState, I::Error> {
        let status = read(bus, self.address, REG_STATUS)?;
        if status & 0x02 == 0 {
            return Ok(ChargeState::OnBattery);
        }
        Ok(match (status >> 3) & 3 {
            1 | 2 => ChargeState::Charging,
            3 => ChargeState::Full,
            // the fault bit stays set until read, so it explains only why
            // charging is not running
            _ if read(bus, self.address, REG_FAULT)? & BATTERY_FAULT != 0 => {
                ChargeState::BatteryFault
            }
            _ => ChargeState::Idle,
        })
    }
}

fn read<I: I2c>(bus: &mut I, address: u8, register: u8) -> Result<u8, I::Error> {
    let mut value = [0];
    bus.write_read(address, &[register], &mut value)?;
    Ok(value[0])
}

#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::vec::Vec;
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, NoAcknowledgeSource, Operation};

    struct Bus {
        address: u8,
        registers: [u8; 14],
        writes: Vec<[u8; 2]>,
    }

    impl ErrorType for Bus {
        type Error = ErrorKind;
    }

    impl I2c for Bus {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), ErrorKind> {
            if address != self.address {
                return Err(ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address));
            }
            let mut register = 0;
            for operation in operations {
                match operation {
                    Operation::Write([reg]) => register = *reg as usize,
                    Operation::Write([reg, value]) => {
                        self.registers[*reg as usize] = *value;
                        self.writes.push([*reg, *value]);
                    }
                    Operation::Read(bytes) => bytes[0] = self.registers[register],
                    _ => unreachable!(),
                }
            }
            Ok(())
        }
    }

    // register values read from a Picco right after a watchdog power cut
    fn picco(address: u8) -> Bus {
        Bus {
            address,
            registers: [
                0x8f, 0xac, 0x0f, 0x91, 0xa3, 0x7a, 0xc0, 0x38, 0xe2, 0x60, 0x49, 0x43, 0, 0,
            ],
            writes: Vec::new(),
        }
    }

    #[test]
    fn stops_the_watchdog_then_enables_charging_and_the_battery_cutoff() {
        for (address, power) in [(AW32001, 0xa7), (SGM41562, 0xa4)] {
            let mut bus = picco(address);
            let charger = Charger::detect(&mut bus).unwrap();
            assert_eq!(charger.address, address);
            charger.configure(&mut bus).unwrap();
            assert_eq!(bus.writes, [[0x05, 0x1a], [0x01, power]]);
            charger.configure(&mut bus).unwrap();
            assert_eq!(bus.writes.len(), 2);
        }
    }

    // seen on another Picco: charging enabled, but its input switched off
    #[test]
    fn reconnects_a_disabled_input() {
        let mut bus = picco(AW32001);
        bus.registers[1] = 0x15;
        bus.registers[5] = 0x1a;
        let charger = Charger::detect(&mut bus).unwrap();
        charger.configure(&mut bus).unwrap();
        assert_eq!(bus.writes, [[0x01, 0x07]]);
    }

    #[test]
    fn decodes_states_seen_on_the_device() {
        for (status, fault, state) in [
            (0x72, 0x40, ChargeState::Charging),
            (0x72, 0x48, ChargeState::Charging),
            (0x62, 0x48, ChargeState::BatteryFault),
            (0x62, 0x40, ChargeState::Idle),
            (0x7a, 0x40, ChargeState::Full),
            (0x60, 0x40, ChargeState::OnBattery),
        ] {
            let mut bus = picco(AW32001);
            bus.registers[REG_STATUS as usize] = status;
            bus.registers[REG_FAULT as usize] = fault;
            let charger = Charger::detect(&mut bus).unwrap();
            assert_eq!(charger.state(&mut bus).unwrap(), state);
        }
    }

    #[test]
    fn absent_charger_is_not_written() {
        assert_eq!(Charger::detect(&mut picco(0x20)), None);
    }
}
