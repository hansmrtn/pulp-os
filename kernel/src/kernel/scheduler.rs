// scheduler: main event loop, render pipeline, housekeeping, sleep
//
// EPD and SD share a single SPI bus via CriticalSectionDevice;
// during normal operation, all SD I/O completes before render()
// touches the EPD; during the DU/GC waveform (~400ms), the EPD
// charge pump drives pixels with no SPI commands, so the bus is
// free for SD I/O - busy_wait_with_background exploits this
// window to run background caching and housekeeping
//
// handle_input and poll_housekeeping are synchronous; they return
// a bool flag when the caller should enter_sleep (which is async
// because it renders a sleep screen via the EPD)
//
// sd_card_sleep sends cmd0 before deep sleep to reduce sd card
// idle current from ~150 uA to ~10 uA

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_time::{Duration, Instant, Timer};
use log::info;

use super::app::{AppLayer, Redraw, Transition};
use crate::board::button::Button;
use crate::drivers::input::Event;
use crate::drivers::strip::{BUSY_TIMEOUT_MS, RenderState, StripBuffer};
use crate::kernel::tasks;

#[cfg(feature = "x4")]
use crate::board::{SCREEN_H, SCREEN_W};
#[cfg(feature = "x4")]
use crate::ui::Region;
use crate::ui::{free_stack_bytes, stack_high_water_mark};

use super::timing;

// Deep sleep until the power button is pressed. Also the last resort after an
// early panic, so it must not depend on any task or driver still working.
pub fn power_down() -> ! {
    #[cfg(feature = "x4")]
    use esp_hal::gpio::RtcPinWithResistors;
    use esp_hal::rtc_cntl::Rtc;
    #[cfg(feature = "picco")]
    use esp_hal::rtc_cntl::sleep::Ext0WakeupSource;
    #[cfg(feature = "x4")]
    use esp_hal::rtc_cntl::sleep::RtcioWakeupSource;
    use esp_hal::rtc_cntl::sleep::{RtcSleepConfig, WakeupLevel};

    #[cfg(feature = "picco")]
    crate::board::prepare_sleep();

    // safety: deep sleep never returns, the MCU resets on wake, so
    // these stolen peripherals cannot alias with their original
    // owners. LPWR is not used elsewhere; GPIO3 was previously
    // cloned into InputHw but we are about to halt the CPU
    let mut rtc = Rtc::new(unsafe { esp_hal::peripherals::LPWR::steal() });
    #[cfg(feature = "x4")]
    let mut wake_pin = unsafe { esp_hal::peripherals::GPIO3::steal() };
    #[cfg(feature = "x4")]
    let wakeup_pins: &mut [(&mut dyn RtcPinWithResistors, WakeupLevel)] =
        &mut [(&mut wake_pin, WakeupLevel::Low)];
    #[cfg(feature = "x4")]
    let rtcio = RtcioWakeupSource::new(wakeup_pins);
    #[cfg(feature = "picco")]
    let rtcio = Ext0WakeupSource::new(crate::board::arm_power_button(), WakeupLevel::Low);

    // custom sleep config: keep RTC FAST memory powered for session
    // persistence. this adds ~1-2µA to deep sleep current but enables
    // instant wake restoration without SD card I/O.
    let mut sleep_config = RtcSleepConfig::deep();
    sleep_config.set_rtc_fastmem_pd_en(false); // keep RTC FAST powered

    info!("mcu: entering deep sleep (power button to wake, RTC FAST retained)");
    rtc.sleep(&sleep_config, &[&rtcio]);

    // Deep sleep resets the MCU, so this runs only if it was refused.
    // Restart and try again later; spinning here would drain the battery.
    esp_hal::system::software_reset()
}

#[inline]
fn is_power_event(ev: Event) -> bool {
    matches!(
        ev,
        Event::Press(Button::Power) | Event::Release(Button::Power)
    )
}

async fn wait_panel_ready(epd: &mut crate::board::Epd, deadline: Instant) {
    #[cfg(feature = "picco")]
    {
        let rem = deadline.saturating_duration_since(Instant::now());
        let _ = embassy_time::with_timeout(rem, epd.wait_ready_async()).await;
    }
    #[cfg(feature = "x4")]
    while epd.is_busy() && Instant::now() < deadline {
        Timer::after(Duration::from_millis(2)).await;
    }
}

#[cfg(feature = "x4")]
fn partial_refresh_is_worthwhile(regions: &super::app::DirtyRegions) -> bool {
    let screen_area = (SCREEN_W as u32) * (SCREEN_H as u32);
    let mut transfer_area = 0u32;
    let mut union: Option<Region> = None;

    for region in regions.as_slice().iter().copied() {
        let aligned = region.align8();
        transfer_area = transfer_area.saturating_add(aligned.area());
        union = Some(match union {
            Some(current) => current.union(aligned),
            None => aligned,
        });
    }

    // A partial waveform has a fixed cost per region, while a full refresh
    // has a fixed panel cost. A single full-screen DU partial (~500 ms) is
    // still ~10x faster than a full GC refresh (~4.8 s), so only promote
    // when many separate regions would exceed a full refresh.
    let partial_cost = (regions.as_slice().len() as u32)
        .saturating_mul(screen_area)
        .saturating_add(transfer_area);
    let full_cost = screen_area.saturating_mul(4);
    let _ = union;
    partial_cost < full_cost
}

impl super::Kernel {
    // one-time boot: load caches, settings, render the home screen
    // if waking from deep sleep with valid RTC session, restore it
    pub async fn boot<A: AppLayer>(&mut self, app_mgr: &mut A) {
        use super::rtc_session;

        let boot_started = Instant::now();
        info!(
            "boot: reset reason {:?}",
            esp_hal::rtc_cntl::reset_reason(esp_hal::system::Cpu::ProCpu)
        );
        info!("boot: wake cause {:?}", esp_hal::rtc_cntl::wakeup_cause());

        let rtc_session_data = rtc_session::load();
        if let Some(ref session) = rtc_session_data {
            info!("boot: RTC session valid (seq {})", session.sequence());
        } else {
            info!("boot: no RTC session (power-on or first boot)");
        }

        {
            let mut handle = self.handle();
            app_mgr.load_eager_settings(&mut handle);
            app_mgr.load_initial_state(&mut handle);
        }

        tasks::set_idle_timeout(app_mgr.sleep_timeout());
        self.log_stats();

        // try to restore session from RTC memory
        let restored = if let Some(session) = rtc_session_data {
            app_mgr.restore_resume_data(session.payload(), &mut self.handle())
        } else {
            false
        };

        if !restored {
            app_mgr.enter_initial(&mut self.handle());
        }

        {
            let draw = |s: &mut StripBuffer| app_mgr.draw(s);
            if !self
                .epd
                .full_refresh_async(self.strip, &mut self.delay, &draw)
                .await
            {
                log::error!("display: boot refresh timed out, recovering");
                self.epd.recover(&mut self.delay);
                if !self
                    .epd
                    .full_refresh_async(self.strip, &mut self.delay, &draw)
                    .await
                {
                    log::error!("display: boot refresh recovery failed");
                }
            }
        }
        self.total_full_refreshes += 1;
        let _ = app_mgr.take_redraw();

        info!(
            "perf: boot-to-first-frame {}ms",
            Instant::now().duration_since(boot_started).as_millis()
        );
        info!("ui ready.");
    }

    // event-driven main loop; never returns
    //
    // sleeps purely on input, housekeeping signals, and real deadlines
    // (coalesce / warm-rail timeout) when idle; only ticks at TICK_MS while
    // active multi-step background work is running.
    pub async fn run<A: AppLayer>(&mut self, app_mgr: &mut A) -> ! {
        loop {
            if app_mgr.needs_special_mode() {
                if self.handle_special_mode(app_mgr).await {
                    self.sleep_with_session(app_mgr, "sleep requested").await;
                }
                continue;
            }

            let hw_event = if app_mgr.ctx_mut().render_ready() {
                tasks::try_next_input()
            } else if app_mgr.has_background_work() {
                match select(
                    tasks::next_input(),
                    Timer::after(Duration::from_millis(timing::TICK_MS)),
                )
                .await
                {
                    Either::First(ev) => Some(ev),
                    Either::Second(()) => None,
                }
            } else {
                #[allow(unused_mut)]
                let mut deadline = app_mgr.ctx_mut().redraw_deadline();
                #[cfg(feature = "picco")]
                if let Some(rails_at) = self.epd.rails_deadline() {
                    deadline = Some(deadline.map_or(rails_at, |d| d.min(rails_at)));
                }
                let wait_deadline = async {
                    match deadline {
                        Some(at) => Timer::at(at).await,
                        None => core::future::pending::<()>().await,
                    }
                };
                match select3(
                    tasks::next_input(),
                    tasks::WAKE_SCHEDULER.wait(),
                    wait_deadline,
                )
                .await
                {
                    Either3::First(ev) => Some(ev),
                    Either3::Second(()) | Either3::Third(()) => None,
                }
            };
            self.loop_wakes = self.loop_wakes.saturating_add(1);

            if let Some(ev) = hw_event {
                if matches!(ev, Event::LongPress(_)) {
                    info!("scheduler: received {:?}", ev);
                }
                if self.handle_input(ev, app_mgr) {
                    self.sleep_with_session(app_mgr, "sleep requested").await;
                    continue;
                }
            }

            if app_mgr.needs_special_mode() {
                continue;
            }

            // SPI bus sharing invariant
            //
            // the EPD and SD card share a single SPI2 bus via
            // CriticalSectionDevice (RefCell under the hood).
            //
            //   1. background SD I/O runs here, before EPD access;
            //      interruptible by input so the user can navigate
            //      away during long-running caching operations
            //   2. poll_housekeeping may do SD I/O, also before render
            //   3. render() touches the EPD; during the waveform window
            //      busy_wait_with_background runs SD I/O because the
            //      EPD charge pump is driving pixels with no SPI commands
            //   4. no SD I/O outside these three sites
            //
            // when input arrives during run_background, the background
            // future is dropped. this is safe: partial chapter cache
            // writes leave ch_cached=false so the chapter is recached
            // on the next attempt
            let bg_input = {
                let mut handle = self.handle();
                match select(app_mgr.run_background(&mut handle), tasks::next_input()).await {
                    Either::First(()) => None,
                    Either::Second(ev) => Some(ev),
                }
            };

            if let Some(ev) = bg_input {
                if self.handle_input(ev, app_mgr) {
                    self.sleep_with_session(app_mgr, "sleep requested").await;
                    continue;
                }

                if app_mgr.needs_special_mode() {
                    continue;
                }
            }

            #[cfg(feature = "picco")]
            if self.epd.rails_idle() && !self.epd.power_off_async().await {
                self.recover_display(app_mgr, "idle power-off");
            }

            if self.poll_housekeeping(app_mgr) {
                self.sleep_with_session(app_mgr, "idle timeout").await;
                continue;
            }

            if app_mgr.ctx_mut().render_ready() {
                let redraw = app_mgr.take_redraw();
                if self.render(app_mgr, redraw).await {
                    self.sleep_with_session(app_mgr, "sleep requested").await;
                    continue;
                }
            }
        }
    }

    // delegate to app layer for modes that bypass normal dispatch
    // (e.g. wifi upload); kernel passes hardware resources through
    async fn handle_special_mode<A: AppLayer>(&mut self, app_mgr: &mut A) -> bool {
        let transition = app_mgr
            .run_special_mode(&mut self.epd, self.strip, &mut self.delay, &mut self.sd)
            .await;

        self.sd_ok = self.sd.probe_ok();
        app_mgr.apply_transition(transition, &mut self.handle());
        if app_mgr.take_sleep_request() {
            return true;
        }
        app_mgr.request_full_redraw();
        // time spent in the special mode does not count as idle
        let _ = tasks::IDLE_SLEEP_DUE.try_take();
        false
    }

    // returns true if caller should call enter_sleep
    //
    // note: the original async version called enter_sleep inline
    // on power-long-press and then fell through to dispatch_event
    // if sleep_deep somehow returned; this version correctly returns
    // early so the caller can enter_sleep and continue the loop
    fn handle_input<A: AppLayer>(&mut self, hw_event: Event, app_mgr: &mut A) -> bool {
        let _ = tasks::IDLE_SLEEP_DUE.try_take();

        if hw_event.requests_sleep() {
            info!("handle_input: {:?}, triggering sleep", hw_event);
            return true;
        }

        let suppressed_before = app_mgr.suppress_deferred_input();
        let transition = self.dispatch_input(hw_event, app_mgr);
        if app_mgr.take_sleep_request() {
            return true;
        }
        let power = is_power_event(hw_event);

        if transition != Transition::None {
            app_mgr.apply_transition(transition, &mut self.handle());
            // don't consume hold for power button - we still want LongPress for sleep
            if !power {
                tasks::request_hold_reset();
            }
        } else if app_mgr.suppress_deferred_input() != suppressed_before {
            // quick menu opened/closed; don't consume hold for power button
            if !power {
                tasks::request_hold_reset();
            }
        }

        false
    }

    fn dispatch_input<A: AppLayer>(&mut self, event: Event, app_mgr: &mut A) -> Transition<A::Id> {
        #[cfg(feature = "picco")]
        let (started, dirty, suppressed) = (
            Instant::now(),
            app_mgr.has_redraw(),
            app_mgr.suppress_deferred_input(),
        );
        let transition = app_mgr.dispatch_event(event);
        #[cfg(feature = "picco")]
        if self.input_started.is_none()
            && (transition != Transition::None
                || (!dirty && app_mgr.has_redraw())
                || suppressed != app_mgr.suppress_deferred_input())
        {
            self.input_started = Some(started);
        }
        transition
    }

    // shared housekeeping body: battery, sd probe, bookmark flush, stats
    fn poll_housekeeping_inner<A: AppLayer>(&mut self, app_mgr: &mut A) {
        if let Some(reading) = tasks::BATTERY.try_take() {
            self.battery = reading;
        }
        if let Some(clock) = tasks::CLOCK_UTC.try_take() {
            self.clock_utc = clock;
        }

        if tasks::SD_CHECK_DUE.try_take().is_some() {
            let was_ok = self.sd_ok;
            self.sd_ok = self.sd.probe_ok();
            if self.sd_ok != was_ok {
                if self.sd_ok {
                    info!("sd: health probe recovered");
                } else {
                    log::error!("sd: health probe failed; writes will report errors");
                }
            }
        }

        if tasks::BOOKMARK_FLUSH_DUE.try_take().is_some() {
            let mut handle = self.handle();
            app_mgr.housekeeping(&mut handle);
        }

        if tasks::STATUS_DUE.try_take().is_some() {
            self.log_stats();
            tasks::set_idle_timeout(app_mgr.sleep_timeout());
        }
    }

    // returns true if idle sleep is due
    fn poll_housekeeping<A: AppLayer>(&mut self, app_mgr: &mut A) -> bool {
        self.poll_housekeeping_inner(app_mgr);
        tasks::IDLE_SLEEP_DUE.try_take().is_some()
    }

    // Show whatever the app marked dirty. Returns true if sleep was requested
    // while the panel was refreshing.
    async fn render<A: AppLayer>(&mut self, app_mgr: &mut A, redraw: Redraw) -> bool {
        let started = Instant::now();
        #[cfg(feature = "picco")]
        let input_origin = self.input_started.take().unwrap_or(started);
        #[cfg(feature = "x4")]
        let input_origin = started;

        let (shown, sleep_requested) = self.refresh(app_mgr, redraw).await;
        if let Some(kind) = shown {
            self.display_failures = 0;
            let now = Instant::now();
            info!(
                "perf: display {} {}ms (input {}ms)",
                kind,
                now.duration_since(started).as_millis(),
                now.duration_since(input_origin).as_millis()
            );
        }
        sleep_requested
    }

    // partial refreshes use a fast waveform (~400 ms); after ghost_clear_every
    // of them, a full refresh (~1.6 s) clears ghosting
    #[inline(never)]
    async fn refresh<A: AppLayer>(
        &mut self,
        app_mgr: &mut A,
        redraw: Redraw,
    ) -> (Option<&'static str>, bool) {
        let regions = match redraw {
            Redraw::None => return (None, false),
            Redraw::Full => return self.full_refresh(app_mgr).await,
            Redraw::Partial(regions) => regions,
        };
        // Picco always transfers the complete frame, so one pass covers all regions.
        #[cfg(feature = "picco")]
        let regions = match regions.union_all() {
            Some(region) => super::app::DirtyRegions::from_region(region),
            None => return (None, false),
        };
        #[cfg(feature = "x4")]
        if !partial_refresh_is_worthwhile(&regions) {
            info!("display: promoted partial to full (area/cost)");
            return self.full_refresh(app_mgr).await;
        }

        let mut shown = None;
        let mut sleep_requested = false;
        for (idx, region) in regions.as_slice().iter().copied().enumerate() {
            // Never flash the whole screen in the middle of a drag or tap.
            #[cfg(feature = "picco")]
            let feedback = crate::drivers::ssd2677::is_feedback_area(region.area());
            #[cfg(feature = "x4")]
            let feedback = false;
            if !feedback && self.partial_refreshes >= app_mgr.ghost_clear_every() {
                info!("display: promoted partial to full (ghosting clear)");
                let (shown, sleep) = self.full_refresh(app_mgr).await;
                return (shown, sleep_requested | sleep);
            }

            let region = region.align8();
            let Some(_rs) = self.start_partial(app_mgr, region) else {
                if self.epd.needs_initial_refresh() {
                    info!("display: promoted partial to full (panel state unknown)");
                    let (shown, sleep) = self.full_refresh(app_mgr).await;
                    return (shown, sleep_requested | sleep);
                }
                break;
            };

            #[cfg(feature = "picco")]
            let allow_bg = !self.epd.has_pending_gray();
            #[cfg(feature = "x4")]
            let allow_bg = true;
            let (mut deferred, sleep, timed_out) =
                self.busy_wait_with_background(app_mgr, allow_bg).await;
            sleep_requested |= sleep;
            if timed_out {
                self.recover_display(app_mgr, "partial refresh");
                self.apply_deferred(app_mgr, deferred);
                return (None, sleep_requested);
            }
            self.total_partial_refreshes += 1;
            if !feedback {
                self.partial_refreshes += 1;
            }
            shown = Some("partial");

            #[cfg(feature = "picco")]
            let skip_finish =
                !self.epd.has_pending_gray() && (deferred.is_some() || app_mgr.has_redraw());
            #[cfg(feature = "x4")]
            let skip_finish = deferred.is_some() || app_mgr.has_redraw();
            let interrupted = deferred.is_some() || app_mgr.has_redraw();
            self.red_stale = interrupted;
            if !skip_finish {
                #[cfg(feature = "x4")]
                self.epd
                    .partial_phase3_sync(self.strip, &_rs, &|s: &mut StripBuffer| app_mgr.draw(s));
                let (late, sleep) = self.finish_refresh(app_mgr, sleep_requested).await;
                deferred = deferred.or(late);
                sleep_requested |= sleep;
            }

            if interrupted || deferred.is_some() || app_mgr.has_redraw() {
                // Another frame is due; have it cover what this one left undone.
                let first = if interrupted { idx } else { idx + 1 };
                for rest in &regions.as_slice()[first..] {
                    app_mgr.ctx_mut().mark_dirty(*rest);
                }
                self.apply_deferred(app_mgr, deferred);
                break;
            }
        }
        (shown, sleep_requested)
    }

    #[inline(never)]
    async fn full_refresh<A: AppLayer>(&mut self, app_mgr: &mut A) -> (Option<&'static str>, bool) {
        if !self.epd.power_off_async().await {
            log::error!("display: power-off before full refresh failed, recovering");
            self.epd.recover(&mut self.delay);
        }
        self.log_stats();

        let started = {
            let draw = |s: &mut StripBuffer| app_mgr.draw(s);
            #[cfg(feature = "picco")]
            {
                self.epd
                    .start_full_update(self.strip, &mut self.delay, &draw)
            }
            #[cfg(feature = "x4")]
            {
                self.epd
                    .write_full_frame(self.strip, &mut self.delay, &draw);
                self.epd.start_full_update();
                true
            }
        };
        self.total_full_refreshes += 1;
        if !started {
            self.recover_display(app_mgr, "full refresh start");
            return (None, false);
        }

        #[cfg(feature = "picco")]
        let allow_bg = !self.epd.has_pending_gray();
        #[cfg(feature = "x4")]
        let allow_bg = true;
        let (mut deferred, mut sleep_requested, timed_out) =
            self.busy_wait_with_background(app_mgr, allow_bg).await;
        if timed_out {
            self.recover_display(app_mgr, "full refresh");
            self.apply_deferred(app_mgr, deferred);
            return (None, sleep_requested);
        }
        self.epd.finish_full_update();
        self.reset_partial_count();

        let (late, sleep) = self.finish_refresh(app_mgr, sleep_requested).await;
        sleep_requested |= sleep;
        deferred = deferred.or(late);
        self.apply_deferred(app_mgr, deferred);
        (Some("full"), sleep_requested)
    }

    fn start_partial<A: AppLayer>(
        &mut self,
        app_mgr: &A,
        r: crate::ui::Region,
    ) -> Option<RenderState> {
        let draw = |s: &mut StripBuffer| app_mgr.draw(s);
        let delay = &mut self.delay;
        #[cfg(feature = "picco")]
        return self
            .epd
            .partial_phase1_bw(self.strip, r.x, r.y, r.w, r.h, delay, &draw);
        #[cfg(feature = "x4")]
        {
            let rs = if self.red_stale {
                self.epd
                    .partial_phase1_bw_inv_red(self.strip, r.x, r.y, r.w, r.h, delay, &draw)
            } else {
                self.epd
                    .partial_phase1_bw(self.strip, r.x, r.y, r.w, r.h, delay, &draw)
            }?;
            self.epd.partial_start_du(&rs);
            Some(rs)
        }
    }

    // Last step of every refresh: add gray text edges, then drop the panel
    // rails. After small feedback the rails stay up briefly; run() drops them.
    async fn finish_refresh<A: AppLayer>(
        &mut self,
        app_mgr: &mut A,
        skip_gray: bool,
    ) -> (Option<Transition<A::Id>>, bool) {
        #[allow(unused_mut)]
        let mut outcome = (None, false);
        #[cfg(feature = "picco")]
        if self.epd.has_pending_gray() && !skip_gray {
            let mut failed = !self.epd.start_gray_update();
            if !failed {
                let (deferred, sleep, timed_out) =
                    self.busy_wait_with_background(app_mgr, false).await;
                outcome = (deferred, sleep);
                failed = timed_out;
            }
            if failed {
                self.recover_display(app_mgr, "gray pass");
                return outcome;
            }
        }
        #[cfg(feature = "picco")]
        if self.epd.keep_powered() {
            return outcome;
        }
        #[cfg(feature = "x4")]
        let _ = skip_gray;
        if !self.epd.power_off_async().await {
            self.recover_display(app_mgr, "power-off");
        }
        outcome
    }

    // Reset the panel and redraw everything. A panel that keeps failing is
    // left alone until the next user action so input stays responsive.
    fn recover_display<A: AppLayer>(&mut self, app_mgr: &mut A, what: &str) {
        log::error!("display: {} failed, recovering", what);
        self.epd.recover(&mut self.delay);
        self.red_stale = false;
        self.display_failures = self.display_failures.saturating_add(1);
        if self.display_failures < 3 {
            app_mgr.ctx_mut().request_full_redraw();
        }
    }

    fn apply_deferred<A: AppLayer>(
        &mut self,
        app_mgr: &mut A,
        transition: Option<Transition<A::Id>>,
    ) {
        if let Some(transition) = transition {
            app_mgr.apply_transition(transition, &mut self.handle());
        }
    }

    // Collect input and run background work while the panel is refreshing.
    //
    // No SPI commands are sent during a waveform, so the bus is free for SD
    // I/O. The background future is dropped when the panel is done or input
    // arrives; apps see display_busy() and hold back work that could not
    // finish in that window. The first transition wins.
    //
    // Returns (deferred_transition, sleep_requested, timed_out).
    #[inline(never)]
    async fn busy_wait_with_background<A: AppLayer>(
        &mut self,
        app_mgr: &mut A,
        allow_background: bool,
    ) -> (Option<Transition<A::Id>>, bool, bool) {
        let mut deferred: Option<Transition<A::Id>> = None;
        let mut sleep_requested = false;
        let deadline = Instant::now() + Duration::from_millis(BUSY_TIMEOUT_MS);
        let tick = Duration::from_millis(timing::TICK_MS);

        while self.epd.is_busy() {
            if Instant::now() >= deadline {
                return (deferred, sleep_requested, true);
            }

            let event = if allow_background {
                let mut handle =
                    super::KernelHandle::new(&self.sd, self.sd_ok, self.battery, self.clock_utc)
                        .while_display_busy();
                let work = async {
                    app_mgr.run_background(&mut handle).await;
                    // idle background work returns at once; let other tasks run
                    Timer::after(tick).await;
                };
                match select3(
                    tasks::next_input(),
                    wait_panel_ready(&mut self.epd, deadline),
                    work,
                )
                .await
                {
                    Either3::First(event) => Some(event),
                    _ => None,
                }
            } else {
                match select(
                    tasks::next_input(),
                    wait_panel_ready(&mut self.epd, deadline),
                )
                .await
                {
                    Either::First(event) => Some(event),
                    Either::Second(()) => None,
                }
            };

            if let Some(hw_event) = event {
                let _ = tasks::IDLE_SLEEP_DUE.try_take();

                // sleep once the panel is done
                if hw_event.requests_sleep() {
                    info!(
                        "busy_wait: {:?} during waveform, will sleep after",
                        hw_event
                    );
                    sleep_requested = true;
                    continue;
                }

                let suppressed_before = app_mgr.suppress_deferred_input();
                #[cfg(feature = "picco")]
                let dispatch = !sleep_requested
                    && deferred.is_none()
                    && (!suppressed_before
                        || matches!(hw_event, Event::Touch(_) | Event::FrontlightChanged(_)));
                #[cfg(feature = "x4")]
                let dispatch = !sleep_requested && !suppressed_before;
                if dispatch {
                    let transition = self.dispatch_input(hw_event, app_mgr);
                    sleep_requested |= app_mgr.take_sleep_request();
                    let navigated = transition != Transition::None && deferred.is_none();
                    if navigated {
                        deferred = Some(transition);
                    }
                    if (navigated || app_mgr.suppress_deferred_input() != suppressed_before)
                        && !is_power_event(hw_event)
                    {
                        tasks::request_hold_reset();
                    }
                }
            }

            self.poll_housekeeping_inner(app_mgr);
        }

        (deferred, sleep_requested, false)
    }

    // save session to RTC memory and enter deep sleep; call this
    // instead of enter_sleep directly to ensure session state is persisted
    async fn sleep_with_session<A: AppLayer>(&mut self, app_mgr: &mut A, reason: &str) {
        use super::rtc_session;

        let mut payload = [0u8; rtc_session::RTC_PAYLOAD_CAP];
        if let Some(len) = app_mgr.save_resume_data(&mut payload) {
            if let Some(sequence) = rtc_session::save(&payload[..len]) {
                info!("session: saved {} bytes to RTC (seq {})", len, sequence);
            } else {
                rtc_session::clear();
                info!("session: resume payload too large, RTC session cleared");
            }
        } else {
            rtc_session::clear();
            info!("session: no resume payload, RTC session cleared");
        }

        {
            let mut handle = self.handle();
            app_mgr.prepare_sleep(&mut handle);
        }

        self.enter_sleep(reason, app_mgr.is_inverted()).await;
    }

    // Started on an empty battery: say so and go straight back to sleep.
    #[cfg(feature = "picco")]
    pub async fn sleep_empty(&mut self) -> ! {
        self.enter_sleep("battery empty at boot", false).await
    }

    // flush bookmarks, render sleep screen, enter MCU deep sleep;
    // on real hardware this never returns (wake = full MCU reset)
    //
    // uses a custom sleep config that keeps RTC FAST memory powered
    // so session state survives the sleep cycle (~1-2µA extra)
    async fn enter_sleep(&mut self, reason: &str, inverted: bool) -> ! {
        use embedded_graphics::mono_font::MonoTextStyle;
        use embedded_graphics::mono_font::ascii::FONT_9X18;
        use embedded_graphics::pixelcolor::BinaryColor;
        use embedded_graphics::prelude::*;
        use embedded_graphics::text::Text;

        let clock_seed = self.clock_utc.map_or(0u64, |t| {
            ((t.year as u64) << 40)
                | ((t.month as u64) << 32)
                | ((t.day as u64) << 24)
                | ((t.hour as u64) << 16)
                | ((t.minute as u64) << 8)
                | (t.second as u64)
        });
        let seed = clock_seed ^ Instant::now().as_micros();
        let seq = super::rtc_session::saved_sequence();

        let text = if self.battery.is_empty() {
            "Battery empty - connect a charger"
        } else {
            "(sleep)"
        };
        info!("{}: entering sleep...", reason);

        self.sd_card_sleep();

        let sleep_ok = {
            let draw = |s: &mut StripBuffer| {
                super::sleep_art::draw(seed, seq, s);
                let style = MonoTextStyle::new(&FONT_9X18, BinaryColor::On);
                let x = 240 - text.len() as i32 * 9 / 2;
                let _ = Text::new(text, Point::new(x, 784), style).draw(s);
                if inverted {
                    s.invert();
                }
            };
            #[cfg(feature = "picco")]
            {
                self.epd
                    .full_bw_refresh_async(self.strip, &mut self.delay, &draw)
                    .await
            }
            #[cfg(feature = "x4")]
            {
                self.epd
                    .full_refresh_async(self.strip, &mut self.delay, &draw)
                    .await
            }
        };
        if !sleep_ok {
            log::error!("display: sleep-screen refresh timed out");
        }
        info!("display: sleep screen rendered");

        self.epd.enter_deep_sleep();
        info!("display: deep sleep mode 1");

        // Let go first, or the press would wake the device again. Bounded:
        // a stuck button must not keep everything powered.
        let released = Instant::now() + Duration::from_secs(5);
        while crate::board::power_button_is_low() && Instant::now() < released {
            Timer::after_millis(10).await;
        }

        #[cfg(feature = "picco")]
        {
            tasks::PREPARE_INPUT_SLEEP.signal(());
            if !matches!(
                embassy_time::with_timeout(
                    Duration::from_millis(1000),
                    tasks::INPUT_SLEEP_READY.wait(),
                )
                .await,
                Ok(true)
            ) {
                log::warn!("Picco: peripheral sleep preparation failed");
            }
        }

        power_down()
    }

    // send cmd0 to put sd card into idle/sleep state;
    // reduces sd current from ~150 µa to ~10 µa during deep sleep.
    // call after all sd i/o is done and before epd sleep-screen render
    fn sd_card_sleep(&self) {
        self.sd.flush_and_close();

        critical_section::with(|cs| {
            let bus_ref = crate::board::SPI_BUS_REF.borrow(cs).get();
            let mut cs_pin = crate::board::SD_CS_SLEEP.borrow_ref_mut(cs);

            if let (Some(bus_ref), Some(pin)) = (bus_ref, cs_pin.as_mut()) {
                let mut bus: core::cell::RefMut<'_, _> = bus_ref.borrow(cs).borrow_mut();
                // 80 clocks cs high (sd spec: card ready for command)
                let _ = bus.write(&[0xFF; 10]);
                let _ = embedded_hal::digital::OutputPin::set_low(pin);
                // cmd0 (GO_IDLE_STATE) with valid crc
                let _ = bus.write(&[0x40, 0x00, 0x00, 0x00, 0x00, 0x95]);
                let _ = bus.write(&[0xFF]);
                let _ = embedded_hal::digital::OutputPin::set_high(pin);
            }
        });
    }

    pub fn log_stats(&self) {
        let stats = esp_alloc::HEAP.stats();
        let uptime = super::uptime_secs();
        let mins = (uptime / 60) % 60;
        let hrs = uptime / 3600;

        info!(
            "stats: heap {}/{}K peak {}K | stack free {}K hwm {}K | bat {:?}% {}.{:02}V {:?} | up {}:{:02} | SD:{} | rf p:{} f:{} | wakes:{}",
            stats.current_usage / 1024,
            stats.size / 1024,
            stats.max_usage / 1024,
            free_stack_bytes() / 1024,
            stack_high_water_mark() / 1024,
            self.battery.percent(),
            self.battery.millivolts / 1000,
            (self.battery.millivolts % 1000) / 10,
            self.battery.charge,
            hrs,
            mins,
            if self.sd_ok { "ok" } else { "--" },
            self.total_partial_refreshes,
            self.total_full_refreshes,
            self.loop_wakes,
        );
    }
}
