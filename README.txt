pulp-os -- e-reader firmware for the XTEink X4 and BOOX Picco

bare-metal e-reader operating system for XTEink X4 and BOOX Picco.
written in Rust, no std. strip-based rendering and static app
dispatch. async runtime via Embassy on esp-rtos.

hardware (XTEink X4)
    mcu         ESP32-C3, single-core RISC-V RV32IMC, 160 MHz
    ram         400 KB DRAM; ~172 KB heap (108 KB main + 64 KB reclaimed)
    display     800x480 SSD1677 mono e-paper, DMA-backed SPI, portrait
    storage     microSD over shared SPI bus (400 kHz probe, 20 MHz run)
    input       2 ADC ladders (GPIO1, GPIO2) + power button (GPIO3 IRQ)
    battery     li-ion via ADC, 100K/100K divider on GPIO0

    pin map:
      GPIO0   battery ADC          GPIO6   EPD BUSY
      GPIO1   button row 1 ADC     GPIO7   SPI MISO
      GPIO2   button row 2 ADC     GPIO8   SPI SCK
      GPIO3   power button         GPIO10  SPI MOSI
      GPIO4   EPD DC               GPIO12  SD CS (raw register GPIO)
      GPIO5   EPD RST              GPIO21  EPD CS

    EPD and SD share SPI2, arbitrated by CriticalSectionDevice.

building
    requires stable Rust >= 1.88 and the riscv32imc-unknown-none-elf
    target. rust-toolchain.toml handles both automatically.

        cargo build --release
        espflash flash --monitor --chip esp32c3 target/...

    or:

        cargo run --release

    BOOX Picco (SE0400NQW47 / SSD2677 panel):
      ESP32-S3, octal PSRAM, digital page buttons and direct touch UI.
      Requires the Espressif Xtensa Rust toolchain (espup install).

        source ~/export-esp.sh
        cargo +esp build --config .cargo/picco.toml --release --locked --no-default-features \
          --features picco --target xtensa-esp32s3-none-elf
        espflash save-image --chip esp32s3 --flash-mode dio \
          --flash-size 16mb --flash-freq 80mhz \
          --partition-table partitions-picco.csv --target-app-partition app \
          target/xtensa-esp32s3-none-elf/release/pulp-os target/picco.bin
        espflash write-bin --chip esp32s3 --port /dev/cu.usbmodem1101 \
          0xE0000 target/picco.bin

      Use your device's serial port. Back up flash before first installation
      and confirm its layout matches partitions-picco.csv. Write only the
      app at 0xE0000; this preserves the vendor bootloader, partition table,
      NVS and recovery. Do not use the X4 cargo run/whole-image flash command.

      Swipe down from the top edge for the compact pull-down shade (draggable
      Light and Warmth sliders with minimal icons plus quick actions). Swipe
      up from the bottom edge for Home, including while a dialog or upload
      screen is open. There is no bottom toolbar. While reading, tap
      left/right to turn pages or the centre to open the pull-down shade with
      book font, theme and chapter controls; swipes also turn pages. Files,
      Bookmarks and Contents use plain text rows and swipe paging with
      immediate tap/press feedback. Hold a book in Files for Read, Clear
      cache or Delete; deletion is confirmed.

      Drag anywhere on the Light and Warmth slider tracks (or tap -/+) for
      live frontlight and visual knob feedback. Tap outside or swipe up to
      dismiss. Settings uses plain text steppers and toggles, including
      optional native 4-level grayscale anti-aliasing using the SE0400NQW47
      stock gray overlay waveform (glyph metrics are unchanged). Small touch
      feedback uses the fast stock mode-3 waveform. Opening an EPUB shows its title, author, cached cover
      preview when available, and an actively refreshing ASCII progress bar
      without blocking the first readable page. Side buttons remain page-turn
      fallbacks; hold/release Power to sleep. Home shows the battery level
      and says when it is not charging or has a fault.

      The slide switch remains the frontlight master: down enables it,
      up disables it. Brightness zero also turns it off. Preferences are
      persisted and restored on boot/wake; sleep always turns
      the frontlight off. Sliders work while the switch is off, ready for
      the next time it is enabled.

      The charger boots with charging off and a 160 s watchdog that cuts
      system power on USB. drivers/charger.rs clears both at boot and
      rechecks every 30 s; the chip's default limits (4.2 V, 128 mA) stay.

      Battery protection, in order: at 3.4 V on battery Pulp says so and
      sleeps, and will not start until a charger is connected; at 3.03 V the AW32001
      disconnects the battery itself, even if the firmware has hung.
      The power button needs the RTC pull-up during deep sleep
      (board::arm_power_button); without it the pin floats and can wake the
      device again at once. X4 cannot detect external power, so it has no
      low-battery shutdown.

      NOT YET TESTED ON HARDWARE: sleep current, staying asleep, button
      wake and both battery limits. Check these on a healthy battery
      before relying on them.

      SD uses SPI mode on its SDMMC-wired pins, separate from display SPI.
      The first 256 KB of PSRAM holds the retained B/W and 4-gray display
      planes, and 4 MB of PSRAM extends the allocator for EPUB chapters and
      images. IMU and
      external RTC are not exposed. Other Picco panel variants are not
      supported.

      Hardware/protocol references:
        https://github.com/crosspoint-reader/crosspoint-reader
        https://github.com/Free-Ink/freeink-sdk/tree/dae6a49a6fcfa1709a090c25ed4e691e8df4316d

    dependencies:
      embedded-sdmmc    async FAT filesystem over SD/SPI, locked git fork
      smol-epub         no_std epub/zip/html/image processing (sibling dir)

features
    txt reader      lazy page-indexed, read-ahead prefetch,
                    proportional font wrapping
    epub reader     ZIP/OPF/HTML-strip pipeline, chapter cache on SD,
                    proportional fonts with bold/italic/heading styles,
                    inline PNG/JPEG/GIF, signature-based format detection,
                    fitted 1-bit bitmaps and multiple images per page,
                    TOC browser (NCX or inline), chapter navigation
    file browser    paginated SD listing, background EPUB title
                    scanner (resolves titles from OPF metadata)
    bookmarks       16-slot LRU in RAM, flushed to SD every 30 s;
                    home screen bookmarks browser sorted by recency
    wifi upload     HTTP file upload + mDNS (pulp.local), bounded to
                    8 MiB per file with sanitized 8.3 names;
                    drag-and-drop web UI with delete support. A six-digit
                    PIN is displayed on-device for each upload session;
                    exit upload mode when done
    fonts           regular/bold/italic TTFs rasterised at build time
                    via fontdue; five sizes, book and UI independently
                    configurable; optional native 4-level grayscale
                    anti-aliasing on Picco, with unchanged font metrics
    display         X4 partial DU refresh; Picco retained differential
                    refresh with fast mode-3 UI updates and native
                    4-level gray AA overlay; periodic full refresh
    quick controls  Picco touch sheet; X4 per-app quick-action menu
    settings        sleep timeout, ghost clear interval,
                    book/UI font sizes, reading layout, wifi credentials;
                    Picco frontlight and anti-aliasing preferences
    sleep           idle timeout + power long-press; EPD deep sleep
                    (~3 uA) + ESP32-C3 deep sleep (~5 uA); GPIO3 wake on X4,
                    power-button wake on Picco

physical controls (X4; Picco primarily uses touch)
    Prev / Next         scroll or turn page
    PrevJump / NextJump page skip (files: full page; reader: chapter)
    Select              open item
    Back                go back; long-press goes home
    Power (short)       open quick-action menu
    Power (long)        deep sleep

runtime
    embassy async executor on esp-rtos. core task roles:

    main            event loop: input dispatch, app work, rendering
    input_task      10 ms ADC poll, debounce, battery read (30 s)
    housekeeping    status bar (5 s), SD check (30 s), bookmark flush (30 s)
    idle_timeout    configurable idle timer, signals deep sleep
    worker_task     background CPU-heavy work (HTML strip, image decode)

    Picco additionally handles touch and switch-controlled frontlight.
    CPU sleeps (WFI) whenever all tasks are waiting.

directory layout
    kernel/                 pulp-kernel workspace crate (zero app imports)
      src/
        lib.rs              crate root, re-exports
        kernel/
          mod.rs            Kernel struct, resource ownership
          app.rs            AppLayer protocol, transitions, redraw state
          scheduler.rs      main loop, render pipeline, sleep
          handle.rs         KernelHandle storage boundary
          tasks.rs          spawned Embassy tasks
          work_queue.rs     background image work with generation cancellation
          rtc_session.rs    retained sleep/resume payload
          timing.rs         scheduler and input timing constants
          wake.rs           uptime helper (Embassy monotonic clock)
        board/              board support (pin map, SPI wiring, button layout)
          mod.rs            Board::init, peripheral splitting
          action.rs         ActionEvent (semantic button actions)
          battery.rs        voltage-to-percentage mapping
          button.rs         physical button enum, ButtonMapper
          layout.rs         button-to-action table
          raw_gpio.rs       register-level GPIO for SD CS
        drivers/            hardware drivers
          mod.rs            driver re-exports
          ssd1677.rs        EPD display driver, 3-phase partial refresh
          strip.rs          4 KB strip buffer, rotation, glyph blitting
          sdcard.rs         SD card init and SPI wiring
          storage.rs        FAT filesystem operations and cursors
          input.rs          ADC button polling, debounce, repeat
          battery.rs        ADC battery voltage sampling
        ui/                 font-independent primitives
          mod.rs            Region, Alignment, stack measurement
          stack_fmt.rs      no_alloc formatting (StackFmt)
          statusbar.rs      status bar rendering
          widget.rs         regions, alignment, progress/loading helpers

    src/                    distro / app layer
      bin/main.rs           entry point, hardware init, boot
      lib.rs                crate root
      ui/
        mod.rs              app-side UI helpers
      fonts/
        mod.rs              font size tiers, FontSet lookups
        bitmap.rs           build-time bitmap + 4-gray AA font data
      apps/
        mod.rs              AppId enum, type aliases binding kernel generics
        manager.rs          AppLayer impl, with_app! dispatch, lifecycle
        home.rs             launcher menu + bookmarks browser
        files.rs            SD file browser + background title scanner
        settings.rs         settings UI
        upload.rs           wifi upload server
        reader/
          mod.rs            state machine, lifecycle, draw, quick actions
          paging.rs         text wrapping, page navigation, load/prefetch
          epubs.rs          ZIP/OPF parsing and chapter-cache state machine
          images.rs         image detection, decode dispatch, dithering
          opening.rs        Picco cover/title opening feedback and progress
        widgets/
          mod.rs            widget re-exports
          bitmap_label.rs   proportional text label (uses fonts/)
          quick_menu.rs     power-button overlay menu
          button_feedback.rs  X4 button press visual feedback
          touch_layout.rs   shared Picco geometry and hit testing
          touch_ui.rs       minimalist Picco text/ASCII headers and helpers
          control_input.rs  pull-down shade geometry and touch actions
          controls.rs       Picco compact pull-down shade + draggable sliders
          icons.rs          minimal 16x16 1-bit UI icons
          book_options.rs   hold actions and delete confirmation

    build.rs                fontdue TTF rasterisation at compile time
    assets/fonts/           TTF files (regular, bold, italic)
    assets/upload.html      web UI for wifi upload mode

design notes
    kernel / app split. the kernel crate (kernel/) has zero imports
    from apps/ or fonts/. the scheduler is generic over AppLayer;
    it never names a concrete app. AppId is defined by the distro,
    not the kernel -- the kernel only knows AppIdType::HOME.

    no dyn dispatch. with_app!() macro matches AppId, expands to
    concrete calls per app struct. all monomorphised; no vtable,
    no Box.

    strip rendering. 12 x 40-row strips (4 KB each) instead of a
    48 KB framebuffer. draw callback fires per strip during SPI
    transfer. blit_1bpp_270 fast path walks physical memory linearly
    for the portrait rotation. windowed mode for partial refresh.

    3-phase partial refresh. write BW RAM, kick DU waveform, collect
    input during ~400 ms refresh, then sync RED RAM. phase3 skipped
    during rapid navigation (RED marked stale; next partial uses
    inv_red recovery). full GC promoted after configurable number
    of partials to clear ghosting.

    SPI bus sharing. on X4, EPD and SD share one SPI2 bus. all SD I/O
    completes before any EPD render pass. while a waveform runs the bus
    is idle, so busy_wait_with_background() collects input and keeps
    background work going. violating the ordering panics (RefCell
    double-borrow), never corrupts.

    chapter cache. chapters stream through files that stay open, and each is
    written at the end of the last complete one, so an interrupted attempt
    is overwritten. nothing long starts while a waveform is running.

    page index. laid out ahead with estimated image sizes; when a page turns
    out differently the rest is laid out again, so text is never skipped.

    stack alignment (Picco). do not force frame pointers on Xtensa; see
    .cargo/config.toml.

    panics. printed over USB, then the device restarts. a panic in the
    first 10 s powers down until the power button is pressed: restarting
    would loop and halting would run the battery flat.

    poll_once. embedded-sdmmc's async API wraps blocking SPI+DMA
    that never pends. poll_once drives every future to completion
    in a single poll, avoiding task spawn overhead.

    KernelHandle. apps never touch hardware. KernelHandle borrows
    the Kernel for one lifecycle method and exposes file I/O, dir
    cache, bookmarks. every async method does sync work then
    yield_now() for executor fairness.

    smol-epub sync bridge. smol-epub I/O uses closures, not async.
    with_sync_reader() provides a scoped closure that completes
    all storage access before returning -- no borrows across await.

    heavy statics. large structs (ReaderApp ~28 KB, DirCache ~10 KB,
    StripBuffer ~4 KB) live in ConstStaticCell / StaticCell so the
    async future stays ~200 B.

    nav stack. Launcher<Id> holds a 4-deep stack. transitions
    (Push/Pop/Replace/Home) drive on_suspend / on_enter / on_resume
    lifecycle. Push degrades to Replace when stack is full.

    dirty-region tracking. apps call ctx.mark_dirty(region); regions
    are unioned per frame. partial DU or full GC issued accordingly.

    work queue. dedicated embassy task for CPU-heavy work (HTML strip,
    image decode). generation-based cancellation: bump a counter and
    drain channels; worker checks generation before and after
    processing. channel capacity 1 for back-pressure.

    input. ADC ladders at 100 Hz, 4-sample oversampling, 15 ms
    debounce, 1 s long-press, 150 ms repeat. ButtonMapper translates
    physical buttons to semantic actions. apps never see hardware.

    fonts. build.rs rasterises TTFs via fontdue into 1-bit bitmaps
    at five sizes (xsmall through xlarge), three styles (regular,
    bold, italic). ASCII direct-indexed, extended unicode binary-
    searched. book and UI sizes independently hot-swappable.

    boot console. kernel renders text during hardware init using
    built-in FONT_6X13 mono font. works with zero fontdue, zero
    TTFs. if the SD card is missing, user still sees boot progress.

    bookmarks. 16-slot LRU, RAM-resident, binary format on SD.
    flushed every 30 s if dirty, plus on sleep. lookup by fnv1a
    hash + case-insensitive name comparison.

    settings. key=value text in _PULP/SETTINGS.TXT. parsed at boot,
    saved on change. font size changes propagate to all apps.

    wifi upload. bypasses normal dispatch. HTTP server on port 80,
    mDNS on 5353 (pulp.local), six-digit physical PIN pairing, bounded
    multipart upload with 8.3 filename sanitisation. radio torn down
    before returning to app loop.

    memory budget. ~172 KB heap for epub text and image decode
    (alloc::vec). everything else is static or stack. ~56 KB stack,
    painted 0xDEAD_BEEF at boot, high-water mark logged every 5 s.

    forkable kernel. designed to be extracted as a standalone crate.
    a fork defines its own AppId, implements AppLayer, brings its
    own fonts and apps, writes a main.rs. the kernel provides
    drivers, scheduling, storage, bookmarks, config, and a working
    EPD with mono boot console.

license
    MIT
