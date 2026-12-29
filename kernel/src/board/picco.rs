// Picco pin assignments follow CrossPoint's pinned FreeInk board profile.
use core::cell::{Cell, RefCell};
use critical_section::Mutex;
use embedded_hal_bus::spi::CriticalSectionDevice;
use esp_hal::{
    Blocking,
    analog::adc::{Adc, AdcCalCurve, AdcConfig, AdcPin, Attenuation},
    delay::Delay,
    dma::{DmaRxBuf, DmaTxBuf},
    gpio::{
        Input, InputConfig, Level, Output, OutputConfig, Pull, RtcFunction, RtcPin,
        RtcPinWithResistors,
    },
    i2c::master::{Config as I2cConfig, I2c},
    peripherals::{ADC1, GPIO1, Peripherals},
    spi,
    time::Rate,
};
use log::info;
use static_cell::StaticCell;

use crate::drivers::battery::ChargeState;
use crate::drivers::charger::Charger;
use crate::drivers::ssd2677::PLANES_BYTES;

// Start of PSRAM kept for the display's retained frame; the heap begins after it.
pub const DISPLAY_PSRAM: usize = PLANES_BYTES.next_multiple_of(64 * 1024);

pub type SpiBus = spi::master::SpiDmaBus<'static, Blocking>;
pub type SharedSpiDevice = CriticalSectionDevice<'static, SpiBus, Output<'static>, Delay>;
pub type SdSpiDevice = SharedSpiDevice;
pub type Epd = DisplayDriver<SharedSpiDevice, Output<'static>, Output<'static>, Input<'static>>;

static EPD_BUS: StaticCell<Mutex<RefCell<SpiBus>>> = StaticCell::new();
static SD_BUS: StaticCell<Mutex<RefCell<SpiBus>>> = StaticCell::new();
pub(crate) static SPI_BUS_REF: Mutex<Cell<Option<&'static Mutex<RefCell<SpiBus>>>>> =
    Mutex::new(Cell::new(None));
pub(crate) static SD_CS_SLEEP: Mutex<RefCell<Option<Output<'static>>>> =
    Mutex::new(RefCell::new(None));
static POWER_BTN: Mutex<RefCell<Option<Input<'static>>>> = Mutex::new(RefCell::new(None));
static RAILS: Mutex<RefCell<Option<(Output<'static>, Output<'static>)>>> =
    Mutex::new(RefCell::new(None));

pub fn power_button_is_low() -> bool {
    critical_section::with(|cs| POWER_BTN.borrow_ref(cs).as_ref().is_some_and(Input::is_low))
}

pub struct InputHw {
    pub adc: Adc<'static, ADC1<'static>, Blocking>,
    pub battery: AdcPin<GPIO1<'static>, ADC1<'static>, AdcCalCurve<ADC1<'static>>>,
    up: Input<'static>,
    down: Input<'static>,
    confirm: Input<'static>,
    peripherals: PiccoPeripherals,
}

impl InputHw {
    pub fn read_button(&mut self) -> Option<Button> {
        if self.up.is_low() {
            Some(Button::VolUp)
        } else if self.down.is_low() {
            Some(Button::VolDown)
        } else if self.confirm.is_low() {
            Some(Button::Confirm)
        } else {
            None
        }
    }

    // Called with every battery reading, so a charger that reset itself is
    // caught well inside its 160 s watchdog.
    pub fn service_charger(&mut self) -> ChargeState {
        self.peripherals.service_charger()
    }

    pub fn poll_touch(&mut self) -> Option<crate::drivers::touch::TouchEvent> {
        self.peripherals.poll_touch()
    }

    pub fn poll_frontlight(&mut self) -> Option<bool> {
        if self.peripherals.sleeping {
            return None;
        }
        let now = esp_hal::time::Instant::now()
            .duration_since_epoch()
            .as_millis();
        let switch_on = if self.peripherals.switch_inverts {
            true
        } else {
            self.peripherals.switch.is_low()
        };
        self.peripherals
            .frontlight
            .poll(&mut self.peripherals.bus, switch_on, now)
    }

    pub fn poll_switch(&mut self) -> Option<bool> {
        if self.peripherals.sleeping || !self.peripherals.switch_inverts {
            return None;
        }
        let now = esp_hal::time::Instant::now()
            .duration_since_epoch()
            .as_millis();
        let on = self
            .peripherals
            .invert_switch
            .update(self.peripherals.switch.is_low(), now);
        if self.peripherals.last_invert_switch != Some(on) {
            self.peripherals.last_invert_switch = Some(on);
            Some(on)
        } else {
            None
        }
    }

    pub fn set_switch_inverts(&mut self, inverts: bool) {
        if self.peripherals.switch_inverts != inverts {
            self.peripherals.switch_inverts = inverts;
            if inverts {
                let on = self.peripherals.switch.is_low();
                self.peripherals.invert_switch =
                    crate::drivers::frontlight_switch::SwitchDebouncer::new(on);
                // Leave last_invert_switch synced to current position so enabling
                // the setting doesn't unexpectedly flip the screen until toggled.
                self.peripherals.last_invert_switch = Some(on);
            }
        }
    }

    pub fn set_frontlight(&mut self, levels: crate::drivers::light_levels::LightLevels) {
        self.peripherals.frontlight.set_levels(levels);
    }

    pub fn read_clock_utc(&mut self) -> Option<crate::drivers::rtc_clock::ClockTime> {
        crate::drivers::rtc_clock::read_utc(&mut self.peripherals.bus)
    }

    pub fn write_clock_utc(&mut self, time: crate::drivers::rtc_clock::ClockTime) {
        if let Err(e) = crate::drivers::rtc_clock::write_utc(&mut self.peripherals.bus, time) {
            log::warn!("Picco: RTC write failed: {:?}", e);
        }
    }

    // The light stays lit through deep sleep unless told otherwise, so a
    // single bus error must not leave it draining the battery.
    pub fn prepare_sleep(&mut self) -> bool {
        let p = &mut self.peripherals;
        p.sleeping = true;
        let light_ok = (0..5).any(|_| p.frontlight.off(&mut p.bus).is_ok());
        let touch_ok = (0..3).any(|_| p.bus.write(0x24u8, &[5, 0, 1, 8]).is_ok());
        light_ok && touch_ok
    }
}

struct PiccoPeripherals {
    bus: I2c<'static, Blocking>,
    irq: Input<'static>,
    _reset: Output<'static>,
    tracker: crate::drivers::touch::TouchTracker,
    enabled: bool,
    switch: Input<'static>,
    frontlight: crate::drivers::frontlight::Frontlight,
    switch_inverts: bool,
    invert_switch: crate::drivers::frontlight_switch::SwitchDebouncer,
    last_invert_switch: Option<bool>,
    sleeping: bool,
    charge_state: Option<ChargeState>,
}

impl PiccoPeripherals {
    fn service_charger(&mut self) -> ChargeState {
        let Some(charger) = Charger::detect(&mut self.bus) else {
            log::warn!("Picco: no charger found");
            return ChargeState::Unknown;
        };
        let state = charger
            .configure(&mut self.bus)
            .and_then(|()| charger.state(&mut self.bus))
            .unwrap_or_else(|error| {
                log::warn!("Picco: charger I2C error: {:?}", error);
                ChargeState::Unknown
            });
        if self.charge_state != Some(state) {
            info!("Picco: charger {:?}", state);
            self.charge_state = Some(state);
        }
        state
    }

    fn read_report(&mut self, buf: &mut [u8; 128]) -> Option<usize> {
        let mut header = [0; 2];
        self.bus.read(0x24u8, &mut header).ok()?;
        let len = u16::from_le_bytes(header) as usize;
        if !(2..=buf.len()).contains(&len) {
            return None;
        }
        self.bus.read(0x24u8, &mut buf[..len]).ok()?;
        Some(len)
    }

    fn wait_report(&mut self, buf: &mut [u8; 128]) -> Option<usize> {
        let delay = Delay::new();
        for _ in 0..500 {
            if self.irq.is_low() {
                return self.read_report(buf);
            }
            delay.delay_millis(1);
        }
        None
    }

    fn init(&mut self) {
        let delay = Delay::new();
        self._reset.set_high();
        delay.delay_millis(1);
        self._reset.set_low();
        delay.delay_millis(10);
        self._reset.set_high();
        delay.delay_millis(50);
        let mut buf = [0; 128];
        for _ in 0..4 {
            if self.irq.is_low() {
                delay.delay_millis(100);
                self.read_report(&mut buf);
            }
        }
        if self.bus.write(0x24u8, &[1, 0]).is_err() {
            log::warn!("Picco: touch controller unavailable");
            return;
        }
        let mode = self
            .wait_report(&mut buf)
            .filter(|len| *len >= 3)
            .map(|_| buf[2]);
        if mode == Some(0xff) {
            let command = [1, 0x3b, 0, 0];
            let mut crc = 0xffffu16;
            for byte in command {
                crc ^= (byte as u16) << 8;
                for _ in 0..8 {
                    crc = if crc & 0x8000 != 0 {
                        (crc << 1) ^ 0x1021
                    } else {
                        crc << 1
                    };
                }
            }
            let packet = [
                4,
                0,
                11,
                0,
                0x40,
                0,
                1,
                0x3b,
                0,
                0,
                crc as u8,
                (crc >> 8) as u8,
                0x17,
            ];
            if self.bus.write(0x24u8, &packet).is_err() || self.wait_report(&mut buf).is_none() {
                log::warn!("Picco: touch application launch failed");
                return;
            }
        } else if mode != Some(0xf7) {
            log::warn!("Picco: unexpected touch mode {:?}", mode);
            return;
        }
        self.enabled = self.bus.write(0x24u8, &[5, 0, 0, 8]).is_ok();
        self.wait_report(&mut buf);
        info!("Picco: touch enabled={}", self.enabled);
    }

    fn poll_touch(&mut self) -> Option<crate::drivers::touch::TouchEvent> {
        if !self.enabled || self.sleeping {
            return None;
        }
        let now = esp_hal::time::Instant::now()
            .duration_since_epoch()
            .as_millis();
        if let Some(event) = self.tracker.expire(now) {
            return Some(event);
        }
        let mut buf = [0; 128];
        for _ in 0..16 {
            if !self.irq.is_low() {
                break;
            }
            // Retry a failed read on the next poll; each one can block on I2C.
            let Some(len) = self.read_report(&mut buf) else {
                break;
            };
            if let Some(event) = self.tracker.update(&buf[..len], now) {
                return Some(event);
            }
        }
        self.tracker.hold(now)
    }
}

pub struct DisplayHw {
    pub epd: Epd,
}

pub struct StorageHw {
    pub sd_card: Option<SyncSdCard>,
}

pub struct Board {
    pub input: InputHw,
    pub display: DisplayHw,
    pub storage: StorageHw,
}

impl Board {
    pub fn init(p: Peripherals) -> Self {
        // Program the output before releasing the vendor's retained pad hold.
        let latch_pin = unsafe { p.GPIO4.clone_unchecked() };
        let rail_pin = unsafe { p.GPIO0.clone_unchecked() };
        let latch = Output::new(p.GPIO4, Level::High, OutputConfig::default());
        let rail = Output::new(p.GPIO0, Level::Low, OutputConfig::default());
        latch_pin.rtcio_pad_hold(false);
        rail_pin.rtcio_pad_hold(false);
        critical_section::with(|cs| RAILS.borrow_ref_mut(cs).replace((latch, rail)));

        let input_cfg = InputConfig::default().with_pull(Pull::Up);
        // Deep sleep leaves the button on the RTC pad; hand it back.
        p.GPIO2.rtc_set_config(true, false, RtcFunction::Rtc);
        let power = Input::new(p.GPIO2, input_cfg);
        critical_section::with(|cs| POWER_BTN.borrow_ref_mut(cs).replace(power));
        let mut adc_cfg = AdcConfig::new();
        let battery =
            adc_cfg.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(p.GPIO1, Attenuation::_11dB);
        let switch = Input::new(p.GPIO6, input_cfg);
        let switch_on = switch.is_low();
        let mut peripherals = PiccoPeripherals {
            bus: I2c::new(
                p.I2C0,
                I2cConfig::default().with_frequency(Rate::from_khz(400)),
            )
            .unwrap()
            .with_sda(p.GPIO7)
            .with_scl(p.GPIO8),
            irq: Input::new(p.GPIO11, input_cfg),
            _reset: Output::new(p.GPIO10, Level::High, OutputConfig::default()),
            tracker: crate::drivers::touch::TouchTracker::default(),
            enabled: false,
            switch,
            frontlight: crate::drivers::frontlight::Frontlight::new(switch_on),
            switch_inverts: false,
            invert_switch: crate::drivers::frontlight_switch::SwitchDebouncer::new(switch_on),
            last_invert_switch: Some(switch_on),
            sleeping: false,
            charge_state: None,
        };
        peripherals.service_charger();
        peripherals.init();
        let input = InputHw {
            adc: Adc::new(p.ADC1, adc_cfg),
            battery,
            up: Input::new(p.GPIO21, input_cfg),
            down: Input::new(p.GPIO9, input_cfg),
            confirm: Input::new(p.GPIO5, input_cfg),
            peripherals,
        };

        // SD's CMD/D0/D3 pins are MOSI/MISO/CS in the card's SPI mode.
        // Display and SD have separate physical buses on Picco.
        let sd_cs = Output::new(
            unsafe { p.GPIO43.clone_unchecked() },
            Level::High,
            OutputConfig::default(),
        );
        let sd_cs_sleep = Output::new(p.GPIO43, Level::High, OutputConfig::default());
        critical_section::with(|cs| SD_CS_SLEEP.borrow_ref_mut(cs).replace(sd_cs_sleep));
        let _d1 = Input::new(p.GPIO39, input_cfg);
        let _d2 = Input::new(p.GPIO44, input_cfg);
        let slow = spi::master::Config::default().with_frequency(Rate::from_khz(400));
        let mut sd_spi = spi::master::Spi::new(p.SPI3, slow)
            .unwrap()
            .with_sck(p.GPIO41)
            .with_mosi(p.GPIO42)
            .with_miso(p.GPIO40);
        let _ = sd_spi.write(&[0xFF; 10]);
        let (rx, rx_desc, tx, tx_desc) = esp_hal::dma_buffers!(4096);
        let sd_bus = sd_spi.with_dma(p.DMA_CH1).with_buffers(
            DmaRxBuf::new(rx_desc, rx).unwrap(),
            DmaTxBuf::new(tx_desc, tx).unwrap(),
        );
        let sd_ref = SD_BUS.init(Mutex::new(RefCell::new(sd_bus)));
        critical_section::with(|cs| SPI_BUS_REF.borrow(cs).set(Some(sd_ref)));
        let sd_device = CriticalSectionDevice::new(sd_ref, sd_cs, Delay::new()).unwrap();
        let sd_card = SdStorage::init_card(sd_device);

        let fast = spi::master::Config::default().with_frequency(Rate::from_mhz(SPI_FREQ_MHZ));
        let epd_spi = spi::master::Spi::new(p.SPI2, fast)
            .unwrap()
            .with_sck(p.GPIO48)
            .with_mosi(p.GPIO47);
        // Display SPI is TX-only (no MISO); keep RX DMA minimal to save ~4 KB DRAM.
        let (rx, rx_desc, tx, tx_desc) = esp_hal::dma_buffers!(4, 4096);
        let epd_bus = epd_spi.with_dma(p.DMA_CH0).with_buffers(
            DmaRxBuf::new(rx_desc, rx).unwrap(),
            DmaTxBuf::new(tx_desc, tx).unwrap(),
        );
        let epd_ref = EPD_BUS.init(Mutex::new(RefCell::new(epd_bus)));
        let epd_cs = Output::new(p.GPIO18, Level::High, OutputConfig::default());
        let epd_device = CriticalSectionDevice::new(epd_ref, epd_cs, Delay::new()).unwrap();
        let (psram, psram_len) = esp_hal::psram::psram_raw_parts(&p.PSRAM);
        assert!(psram_len >= DISPLAY_PSRAM, "Picco display needs PSRAM");
        // Safety: this range is never given to the allocator (see main.rs).
        let planes = unsafe { core::slice::from_raw_parts_mut(psram, PLANES_BYTES) };
        let epd = DisplayDriver::new(
            epd_device,
            Output::new(p.GPIO17, Level::High, OutputConfig::default()),
            Output::new(p.GPIO16, Level::High, OutputConfig::default()),
            Input::new(p.GPIO15, InputConfig::default()),
            planes,
        );
        info!("Picco: display SPI2, SD SPI3, digital buttons");
        Self {
            input,
            display: DisplayHw { epd },
            storage: StorageHw { sd_card },
        }
    }
}

pub fn speed_up_spi() {
    let fast = spi::master::Config::default().with_frequency(Rate::from_mhz(SPI_FREQ_MHZ));
    critical_section::with(|cs| {
        if let Some(bus) = SPI_BUS_REF.borrow(cs).get() {
            bus.borrow(cs).borrow_mut().apply_config(&fast).unwrap();
            info!("SD SPI: 400kHz -> {}MHz", SPI_FREQ_MHZ);
        }
    });
}

pub(crate) fn prepare_sleep() {
    critical_section::with(|cs| {
        // try_borrow: this also runs from the panic handler
        if let Ok(mut rails) = RAILS.borrow(cs).try_borrow_mut()
            && let Some((latch, rail)) = rails.as_mut()
        {
            latch.set_high();
            rail.set_high();
        }
    });
    unsafe {
        esp_hal::peripherals::GPIO4::steal().rtcio_pad_hold(true);
        esp_hal::peripherals::GPIO0::steal().rtcio_pad_hold(true);
    }
}

// Move the power button to the RTC pad, the only part of the chip that stays
// awake. The pull-up used while running does not work there: without its own,
// the pin floats low, reads as pressed, and ends every sleep at once.
pub(crate) fn arm_power_button() -> esp_hal::peripherals::GPIO2<'static> {
    let pin = unsafe { esp_hal::peripherals::GPIO2::steal() };
    pin.rtc_set_config(true, true, RtcFunction::Rtc);
    pin.rtcio_pulldown(false);
    pin.rtcio_pullup(true);
    pin
}
