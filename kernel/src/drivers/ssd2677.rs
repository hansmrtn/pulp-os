// SE0400NQW47 panel. The whole old/new frame is sent on every update; what each
// pixel does is decided in ssd2677_pixels.rs. Nothing here panics: a failed
// transfer or a stuck BUSY line marks the panel for recovery and a full redraw.
use super::{
    ssd1677::{BUSY_TIMEOUT_MS, HEIGHT, RenderState, Rotation, WIDTH},
    strip::{STRIP_COUNT, StripBuffer},
};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_graphics_core::geometry::{OriginDimensions, Size};
use embedded_hal::{
    digital::{InputPin, OutputPin},
    spi::SpiDevice,
};
use esp_hal::{delay::Delay, time::Instant};
#[path = "ssd2677_pixels.rs"]
mod pixels;
use pixels::{PLANE_BYTES, RetainedFrame, use_fast_feedback};
pub use pixels::{PLANES_BYTES, is_feedback_area};

// Pixel bytes encoded per SPI write (two bits per pixel on the wire).
const CHUNK: usize = 400;
// Rails stay up this long after small feedback so drags do not pay for a
// power cycle per step.
const RAILS_IDLE_MS: u64 = 1500;

// Panel timing/drive parameters documented by FreeInk's Ssd2677Luts.h.
const fn build_waveform(header5: u8, levels: [[u8; 2]; 6], phases: [u8; 8]) -> [u8; 535] {
    let mut lut = [0xff; 535];
    let header = [0, 0x78, 0x78, 0x78, 0x78, header5, 8];
    let mut i = 0;
    while i < 7 {
        lut[i] = header[i];
        i += 1;
    }
    let mut table = 0;
    while table < 6 {
        let offset = 7 + table * 88;
        lut[offset] = 0xef;
        lut[offset + 1] = levels[table][0];
        lut[offset + 2] = levels[table][1];
        i = 0;
        while i < 8 {
            lut[offset + 3 + i] = phases[i];
            i += 1;
        }
        table += 1;
    }
    i = 1;
    while i < 8 {
        lut[7 + i * 11 + 1] = 0x7f;
        i += 1;
    }
    lut
}

// Single-pass 4-gray full-screen waveform (BOOX build 2922 slot 4, FreeInk Ssd2677Luts.h).
// Wire codes: 00 = black, 01 = dark gray, 10 = light gray, 11 = white.
const fn build_image_waveform() -> [u8; 535] {
    let levels0: [[u8; 2]; 6] = [
        [0x7f, 0xff],
        [0xdc, 0xde],
        [0xdc, 0xfc],
        [0xdc, 0xfc],
        [0xfc, 0xde],
        [0xff, 0xff],
    ];
    let phases0: [u8; 8] = [0xbe, 0xbe, 0xbe, 0xef, 0xbd, 0xbd, 0x7f, 0xef];
    let levels1: [[u8; 2]; 6] = [
        [0x7f, 0xff],
        [0xfb, 0xfe],
        [0xf7, 0xff],
        [0xf7, 0xf7],
        [0xd5, 0xf7],
        [0xff, 0xff],
    ];
    let phases1: [u8; 8] = [0x2f, 0xef, 0xef, 0xef, 0xff, 0x7f, 0xff, 0xef];
    let mut lut = build_waveform(0x2c, levels0, phases0);
    let mut table = 0;
    while table < 6 {
        let offset = 7 + table * 88 + 11;
        lut[offset] = 0xef;
        lut[offset + 1] = levels1[table][0];
        lut[offset + 2] = levels1[table][1];
        let mut i = 0;
        while i < 8 {
            lut[offset + 3 + i] = phases1[i];
            i += 1;
        }
        table += 1;
    }
    lut
}

static IMAGE_WAVEFORM: [u8; 535] = build_image_waveform();

static FULL_WAVEFORM: [u8; 535] = build_waveform(
    0x10,
    [
        [0x7f, 0xff],
        [0xde, 0xff],
        [0xf7, 0xff],
        [0xfe, 0xff],
        [0xf3, 0xff],
        [0xff, 0xff],
    ],
    [0x2d, 0x2d, 0xff, 0xef, 0xff, 0xff, 0xff, 0xff],
);

static FAST_WAVEFORM: [u8; 535] = build_waveform(
    0x10,
    [
        [0x7f, 0xff],
        [0xff, 0xbf],
        [0xd5, 0xd5],
        [0xba, 0xba],
        [0xf7, 0xff],
        [0xff, 0xff],
    ],
    [0x3f, 0xef, 0x3f, 0xef, 0x3f, 0xbf, 0xef, 0xef],
);

// Stock mode 3 (11 frames, ~260 ms): used for small interactive UI changes
// (slider drags, tap highlights, loading bar updates).
static MODE3_WAVEFORM: [u8; 535] = build_waveform(
    0x10,
    [
        [0x7f, 0xff],
        [0xff, 0xff],
        [0xdf, 0xff],
        [0xfb, 0xff],
        [0xff, 0xff],
        [0xff, 0xff],
    ],
    [0x7d, 0xff, 0xff, 0xef, 0xff, 0xff, 0xff, 0xff],
);

// Stock mode 5 (9 frames, ~140 ms): native 4-level grayscale AA overlay.
// Code 01 = dark gray (3 white frames), code 10 = light gray (4 white frames),
// codes 00 / 11 = undriven.
static GRAY_WAVEFORM: [u8; 535] = build_waveform(
    0x2c,
    [
        [0x7f, 0xff],
        [0xff, 0xff],
        [0xd7, 0xff],
        [0xd5, 0xff],
        [0xff, 0xff],
        [0xff, 0xff],
    ],
    [0x7f, 0xef, 0xef, 0xef, 0xef, 0xef, 0xef, 0xef],
);

pub struct DisplayDriver<SPI, DC, RST, BUSY> {
    spi: SPI,
    dc: DC,
    rst: RST,
    busy: BUSY,
    frame: RetainedFrame,
    // the panel no longer matches the retained frame; only a full refresh is safe
    initial: bool,
    powered: bool,
    keep_power: bool,
    settle_until: Instant,
    rails_until: Instant,
}

impl<SPI, DC, RST, BUSY> DisplayDriver<SPI, DC, RST, BUSY>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin,
{
    pub fn new(spi: SPI, dc: DC, rst: RST, busy: BUSY, planes: &'static mut [u8]) -> Self {
        let now = Instant::now();
        Self {
            spi,
            dc,
            rst,
            busy,
            frame: RetainedFrame::new(planes),
            initial: true,
            powered: false,
            keep_power: false,
            settle_until: now,
            rails_until: now,
        }
    }

    // Every failure path ends here so callers only have to check one flag.
    fn fail(&mut self, what: &str) -> bool {
        log::error!("SSD2677: {} failed", what);
        self.initial = true;
        false
    }

    fn command(&mut self, command: u8, data: &[u8]) -> bool {
        let sent = self.dc.set_low().is_ok()
            && self.spi.write(&[command]).is_ok()
            && self.dc.set_high().is_ok()
            && (data.is_empty() || self.spi.write(data).is_ok());
        sent || self.fail("command")
    }

    fn wait_sync(&mut self) -> bool {
        let delay = Delay::new();
        delay.delay_millis(10);
        let deadline = Instant::now() + esp_hal::time::Duration::from_millis(BUSY_TIMEOUT_MS);
        while self.is_busy() {
            if Instant::now() >= deadline {
                return self.fail("BUSY wait");
            }
            delay.delay_millis(1);
        }
        true
    }

    pub fn init(&mut self, delay: &mut Delay) {
        self.powered = false;
        self.keep_power = false;
        let _ = self.rst.set_low();
        delay.delay_millis(10);
        let _ = self.rst.set_high();
        delay.delay_millis(40);
        const SETUP: [(u8, &[u8]); 11] = [
            (0x83, &[0, 0, 3, 0x1f, 0, 0xc8, 2, 0xa8, 1]),
            (0x01, &[7, 0xf0, 0x22, 0x20, 0x78, 0x22]),
            (0x06, &[0x0f, 0x8b, 0x93, 0xc1]),
            (0xe7, &[0xc1]),
            (0x50, &[0x77]),
            (0x62, &[0x98, 0x98, 0x98, 0x75, 0xca, 0xb2, 0x98, 0x7e]),
            (0xe0, &[0x10]),
            (0x65, &[0, 0, 0, 0]),
            (0x30, &[4]),
            (0x82, &[0x28]),
            (0xe9, &[1]),
        ];
        let mut ok = self.wait_sync() && self.command(0x00, &[0x27, 0x09]);
        delay.delay_millis(10);
        ok = ok
            && SETUP
                .iter()
                .all(|&(command, data)| self.command(command, data));
        if ok && self.wait_sync() {
            log::info!("Picco: SSD2677 initialized");
        }
    }

    fn power_on(&mut self) -> bool {
        if !self.powered {
            self.powered = self.command(0x04, &[]) && self.wait_sync();
        }
        self.powered
    }

    fn write_frame<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        draw: &F,
        full: bool,
    ) -> Option<usize> {
        if !self.command(0x10, &[]) {
            return None;
        }
        self.frame.begin();
        let mut packed = [0u8; CHUNK * 2];
        let mut changed_bytes = 0;
        for i in 0..STRIP_COUNT {
            strip.begin_strip(Rotation::Deg270, i);
            draw(strip);
            let offset = i as usize * strip.data().len();
            for (n, chunk) in strip.data().chunks(CHUNK).enumerate() {
                let at = n * CHUNK;
                let gray = strip.has_gray().then(|| {
                    let range = at..at + chunk.len();
                    (&strip.gray_hi()[range.clone()], &strip.gray_lo()[range])
                });
                let out = &mut packed[..chunk.len() * 2];
                changed_bytes += self.frame.pack(offset + at, chunk, gray, full, out);
                if self.spi.write(out).is_err() {
                    self.fail("frame transfer");
                    return None;
                }
            }
        }
        Some(changed_bytes)
    }

    // Load the waveform and start driving the frame already in panel RAM.
    fn start_update(&mut self, waveform: &[u8; 535]) -> bool {
        let started = self.command(0xe0, &[0x10])
            && self.command(0x20, waveform)
            && self.power_on()
            && self.command(0x12, &[0]);
        let now = Instant::now();
        self.settle_until = now + esp_hal::time::Duration::from_millis(10);
        self.rails_until = now + esp_hal::time::Duration::from_millis(RAILS_IDLE_MS);
        started
    }

    pub fn has_pending_gray(&self) -> bool {
        self.frame.gray_pending()
    }

    pub fn keep_powered(&self) -> bool {
        self.keep_power
    }

    // True once rails left up for small feedback should be switched off.
    pub fn rails_idle(&self) -> bool {
        self.powered && Instant::now() >= self.rails_until
    }

    pub fn start_gray_update(&mut self) -> bool {
        if !self.frame.gray_pending() || self.initial || !self.command(0x10, &[]) {
            return false;
        }
        let mut packed = [0u8; CHUNK * 2];
        for start in (0..PLANE_BYTES).step_by(CHUNK) {
            let len = CHUNK.min(PLANE_BYTES - start);
            let out = &mut packed[..len * 2];
            self.frame.pack_gray(start, out);
            if self.spi.write(out).is_err() {
                return self.fail("gray transfer");
            }
        }
        self.start_update(&GRAY_WAVEFORM)
    }

    pub fn is_busy(&mut self) -> bool {
        Instant::now() < self.settle_until || self.busy.is_low().unwrap_or(true)
    }

    pub fn needs_initial_refresh(&self) -> bool {
        self.initial
    }

    fn write_full_gray_frame<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        draw: &F,
    ) -> bool {
        if !self.command(0x10, &[]) {
            return false;
        }
        self.frame.begin();
        let mut packed = [0u8; CHUNK * 2];
        for i in 0..STRIP_COUNT {
            strip.begin_strip(Rotation::Deg270, i);
            draw(strip);
            let offset = i as usize * strip.data().len();
            for (n, chunk) in strip.data().chunks(CHUNK).enumerate() {
                let at = n * CHUNK;
                let gray = strip.has_gray().then(|| {
                    let range = at..at + chunk.len();
                    (&strip.gray_hi()[range.clone()], &strip.gray_lo()[range])
                });
                let out = &mut packed[..chunk.len() * 2];
                self.frame.pack_full_gray(offset + at, chunk, gray, out);
                if self.spi.write(out).is_err() {
                    return self.fail("frame transfer");
                }
            }
        }
        true
    }

    pub fn start_full_update<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        _delay: &mut Delay,
        draw: &F,
    ) -> bool {
        self.keep_power = false;
        self.write_full_gray_frame(strip, draw) && self.start_update(&IMAGE_WAVEFORM)
    }

    pub fn finish_full_update(&mut self) {
        self.initial = false;
    }

    // Writes and starts a partial update; None means a full refresh is needed.
    #[allow(clippy::too_many_arguments)]
    pub fn partial_phase1_bw<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        _delay: &mut Delay,
        draw: &F,
    ) -> Option<RenderState> {
        if self.initial {
            return None;
        }
        let changed = self.write_frame(strip, draw, false)?;
        let fast_ui = use_fast_feedback(w as u32 * h as u32, changed, self.frame.gray_pending());
        // Keep rails warm for RAILS_IDLE_MS (1.5s) across consecutive partials so
        // rapid page turns and taps skip ~95 ms of rail power-down/power-up overhead.
        // Scheduler drops rails automatically on idle timeout and before deep sleep.
        self.keep_power = true;
        let waveform = if fast_ui {
            &MODE3_WAVEFORM
        } else {
            &FAST_WAVEFORM
        };
        self.start_update(waveform).then_some(RenderState {
            px: x,
            py: y,
            pw: w,
            ph: h,
            left_mask: 0,
            right_mask: 0,
        })
    }

    pub fn enter_deep_sleep(&mut self) {
        if self.powered {
            let _ = self.command(0x02, &[0]) && self.wait_sync();
            self.powered = false;
        }
        let _ = self.command(0x07, &[0xa5]);
        self.initial = true;
    }

    pub fn recover(&mut self, delay: &mut Delay) {
        self.initial = true;
        self.frame.reset();
        self.init(delay);
    }
}

impl<SPI, DC, RST, BUSY> DisplayDriver<SPI, DC, RST, BUSY>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin + embedded_hal_async::digital::Wait,
{
    pub fn busy_pin(&mut self) -> &mut BUSY {
        &mut self.busy
    }

    pub async fn wait_ready_async(&mut self) {
        let now = Instant::now();
        if now < self.settle_until {
            let rem_ms = (self.settle_until - now).as_millis();
            if rem_ms > 0 {
                Timer::after(Duration::from_millis(rem_ms)).await;
            }
        }
        let _ = self.busy.wait_for_high().await;
    }

    async fn wait_async(&mut self) -> bool {
        Timer::after(Duration::from_millis(10)).await;
        let ready = with_timeout(
            Duration::from_millis(BUSY_TIMEOUT_MS),
            self.busy.wait_for_high(),
        )
        .await;
        matches!(ready, Ok(Ok(()))) || self.fail("BUSY wait")
    }

    async fn finish_async(&mut self) -> bool {
        if self.frame.gray_pending() && !(self.start_gray_update() && self.wait_async().await) {
            return false;
        }
        self.power_off_async().await
    }

    pub async fn full_refresh_async<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        delay: &mut Delay,
        draw: &F,
    ) -> bool {
        if !self.start_full_update(strip, delay, draw) || !self.wait_async().await {
            return false;
        }
        self.finish_full_update();
        self.finish_async().await
    }

    // Fast 1-bit B/W full refresh (~550 ms, no gray pass) for pure B/W screens like sleep.
    pub async fn full_bw_refresh_async<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        _delay: &mut Delay,
        draw: &F,
    ) -> bool {
        self.keep_power = false;
        let started =
            self.write_frame(strip, draw, true).is_some() && self.start_update(&FULL_WAVEFORM);
        if !started || !self.wait_async().await {
            return false;
        }
        self.finish_full_update();
        self.power_off_async().await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn partial_refresh_async<F: Fn(&mut StripBuffer)>(
        &mut self,
        strip: &mut StripBuffer,
        delay: &mut Delay,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        draw: &F,
    ) -> bool {
        if self.initial {
            return self.full_refresh_async(strip, delay, draw).await;
        }
        self.partial_phase1_bw(strip, x, y, w, h, delay, draw)
            .is_some()
            && self.wait_async().await
            && self.finish_async().await
    }

    pub async fn power_off_async(&mut self) -> bool {
        self.keep_power = false;
        if !self.powered {
            return true;
        }
        self.powered = false;
        self.command(0x02, &[0]) && self.wait_async().await
    }
}

impl<SPI, DC, RST, BUSY> OriginDimensions for DisplayDriver<SPI, DC, RST, BUSY> {
    fn size(&self) -> Size {
        Size::new(HEIGHT as u32, WIDTH as u32)
    }
}
