// hardware init, construct Kernel + AppManager, boot, run

#![no_std]
#![no_main]

use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::delay::Delay;
#[cfg(feature = "x4")]
use esp_hal::interrupt::software::SoftwareInterruptControl;
use esp_hal::ram;
use esp_hal::timer::timg::TimerGroup;
use log::info;

use pulp_os::apps::Launcher;
use pulp_os::apps::files::FilesApp;
use pulp_os::apps::home::HomeApp;
use pulp_os::apps::manager::AppManager;
use pulp_os::apps::reader::ReaderApp;
use pulp_os::apps::settings::SettingsApp;
#[cfg(feature = "x4")]
use pulp_os::apps::widgets::ButtonFeedback;
use pulp_os::apps::widgets::QuickMenu;
use pulp_os::board::action::ButtonMapper;
use pulp_os::board::{Board, speed_up_spi};
#[cfg(feature = "picco")]
use pulp_os::drivers::battery::EmptyDetector;
use pulp_os::drivers::input::InputDriver;
use pulp_os::drivers::sdcard::SdStorage;
use pulp_os::drivers::storage;
use pulp_os::drivers::strip::StripBuffer;
use pulp_os::kernel::Kernel;
use pulp_os::kernel::tasks;
use pulp_os::kernel::work_queue;
use pulp_os::state::AppServices;
use pulp_os::ui::paint_stack;
use static_cell::{ConstStaticCell, StaticCell};

esp_bootloader_esp_idf::esp_app_desc!();

// Called by esp-backtrace after it has printed a panic. Restarting beats a
// frozen screen, except right after boot where it would only loop. Then it
// powers down: halting would run the battery flat.
#[unsafe(no_mangle)]
fn custom_halt() -> ! {
    if esp_hal::time::Instant::now()
        .duration_since_epoch()
        .as_secs()
        >= 10
    {
        esp_hal::system::software_reset();
    }
    // the saved session may be what crashed; do not try it again
    pulp_os::kernel::rtc_session::clear();
    pulp_os::kernel::scheduler::power_down()
}

// heavy statics: kept out of the async future to keep it ~200 B

static STRIP: ConstStaticCell<StripBuffer> = ConstStaticCell::new(StripBuffer::new());
static READER: ConstStaticCell<ReaderApp> = ConstStaticCell::new(ReaderApp::new());
static LAUNCHER: ConstStaticCell<Launcher> = ConstStaticCell::new(Launcher::new());
static QUICK_MENU: ConstStaticCell<QuickMenu> = ConstStaticCell::new(QuickMenu::new());
#[cfg(feature = "x4")]
static BUMPS: ConstStaticCell<ButtonFeedback> = ConstStaticCell::new(ButtonFeedback::new());
static SERVICES: ConstStaticCell<AppServices> = ConstStaticCell::new(AppServices::new());

static HOME: StaticCell<HomeApp> = StaticCell::new();
static FILES: StaticCell<FilesApp> = StaticCell::new();
static SETTINGS: StaticCell<SettingsApp> = StaticCell::new();

#[esp_rtos::main]
async fn main(spawner: embassy_executor::Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    paint_stack();
    // 108 KB main DRAM heap; leaves ~56 KB for stack
    esp_alloc::heap_allocator!(size: 110_592);
    // reclaim ~64 KB from 2nd-stage bootloader; net internal heap ~172 KB
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64_000);
    #[cfg(feature = "picco")]
    {
        // PSRAM extends the heap so books and images do not exhaust internal
        // RAM. Its first part belongs to the display.
        use pulp_os::board::DISPLAY_PSRAM;
        const PSRAM_HEAP: usize = 4 * 1024 * 1024;
        let (start, len) = esp_hal::psram::psram_raw_parts(&peripherals.PSRAM);
        if len >= DISPLAY_PSRAM + PSRAM_HEAP {
            // Safety: the region is mapped, unused and handed over only once.
            unsafe {
                esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
                    start.add(DISPLAY_PSRAM),
                    PSRAM_HEAP,
                    esp_alloc::MemoryCapability::External.into(),
                ));
            }
        }
    }

    info!("booting...");

    // Safety: TIMG0 and SW_INTERRUPT are cloned here and consumed by
    // esp_rtos::start. They are never used again after this point.
    // Board::init (which takes ownership of `peripherals`) does not
    // touch TIMG0 or SW_INTERRUPT, see the pin ownership table in
    // board/mod.rs for the full split.
    let timg0 = TimerGroup::new(unsafe { peripherals.TIMG0.clone_unchecked() });
    #[cfg(feature = "x4")]
    let sw_ints =
        SoftwareInterruptControl::new(unsafe { peripherals.SW_INTERRUPT.clone_unchecked() });
    #[cfg(feature = "x4")]
    esp_rtos::start(timg0.timer0, sw_ints.software_interrupt0);
    #[cfg(feature = "picco")]
    esp_rtos::start(timg0.timer0);

    // Peripherals move into Board::init, which splits them across
    // init_input (ADC pins, GPIO3, IO_MUX) and init_spi_peripherals
    // (SPI2, DMA, display + SD GPIOs). each peripheral is used in
    // exactly one place, see the ownership table in board/mod.rs.
    let board = Board::init(peripherals);

    let mut epd = board.display.epd;
    let mut delay = Delay::new();
    epd.init(&mut delay);

    speed_up_spi();

    let sd = match board.storage.sd_card {
        Some(card) => SdStorage::mount(card).await,
        None => SdStorage::empty(),
    };

    let sd_ok = sd.probe_ok();
    if sd_ok {
        if let Err(e) = storage::ensure_pulp_dir_async(&sd).await {
            log::warn!("ensure_pulp_dir: {:?}", e);
        }
    }

    let mut input = InputDriver::new(board.input);
    let battery = input.read_battery();
    #[cfg(feature = "picco")]
    let battery_empty = (0..EmptyDetector::READINGS).all(|_| input.read_battery().is_empty());

    let mut kernel = Kernel::new(sd, epd, STRIP.take(), delay, sd_ok, battery);
    #[cfg(feature = "picco")]
    kernel.set_clock_utc(input.read_clock_utc());

    #[cfg(feature = "picco")]
    if battery_empty {
        tasks::INPUT_SLEEP_READY.signal(input.prepare_sleep());
        kernel.sleep_empty().await;
    }

    let mut app_mgr = AppManager::new(
        LAUNCHER.take(),
        SERVICES.take(),
        HOME.init(HomeApp::new()),
        FILES.init(FilesApp::new()),
        READER.take(),
        SETTINGS.init(SettingsApp::new()),
        QUICK_MENU.take(),
        #[cfg(feature = "x4")]
        BUMPS.take(),
        ButtonMapper::new(),
    );

    kernel.boot(&mut app_mgr).await;

    // register the image decoder so the kernel's worker task can
    // decode book images without depending on smol-epub directly
    work_queue::register_image_decoder(|data, max_w, max_h| {
        let raw = smol_epub::decode_image_fit(data, max_w, max_h);
        raw.map(|img| work_queue::DecodedImage {
            width: img.width,
            height: img.height,
            data: img.data,
            stride: img.stride,
        })
    });

    spawner
        .spawn(tasks::input_task(input))
        .expect("spawn input_task");
    spawner
        .spawn(tasks::housekeeping_task())
        .expect("spawn housekeeping_task");
    spawner
        .spawn(tasks::idle_timeout_task())
        .expect("spawn idle_timeout_task");
    spawner
        .spawn(work_queue::worker_task())
        .expect("spawn worker_task");
    info!("kernel ready.");

    kernel.run(&mut app_mgr).await
}
