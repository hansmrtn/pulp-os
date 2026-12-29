pulp-os -- bare-metal no_std Rust e-reader OS for XTEink X4 and BOOX Picco

architecture
    480x800 pages draw in 12 strips of 40 rows through a 4 KB buffer
    instead of a 48 KB framebuffer, fitting in ~172 KB DRAM on ESP32-C3
    with 64 KB reclaimed from the bootloader.

    apps talk to KernelHandle with static enum dispatch on Embassy and
    esp-rtos, with no dyn Trait and no direct peripheral access. the
    idle scheduler blocks on input, worker/task signals, and display or
    sleep deadlines rather than polling on a fixed tick. SD I/O runs
    synchronously through embedded-sdmmc with single-cursor reads.

    kernel/src/board/caps.rs holds layout bounds, memory budgets, and
    hardware flags. X4 shares one SPI bus between SSD1677 and SD via
    CriticalSectionDevice, with a 4-way button keyboard for Wi-Fi/NTP
    and a persistent RTC clock across sleep. Picco uses separate SPI
    buses, touch, I2C frontlight, PCF8563 RTC, and 8 MB PSRAM.

    on Picco, five B/W and grayscale planes in 240 KB PSRAM diff partial
    updates on the SSD2677, with a single-pass 4-gray full waveform for
    covers and text and a fast B/W waveform for sleep. proportional
    reader text full-justifies wrapped body lines with Bresenham
    remainder spread and a per-space river cap.

    smol-epub parses ZIP/OPF/HTML and decodes JPEG, PNG, and GIF
    straight from SD, writing 1-bit on X4 and direct 2-bpp 4-gray on
    Picco for covers, opening previews, and inline images. on lock,
    fixed-point no_std vector curves draw straight into each strip with
    zero framebuffer, seeded from the RTC clock and sleep counter across
    seven generative families.

    reading state stays in .rtc_fast.persistent across deep sleep. on
    Picco the AW32001 charger driver disables the 160 s watchdog,
    enables charging, and sets a 3.03 V hardware cutoff.

    Settings -> USB Mode exposes the SD card directly as a removable USB
    Mass Storage drive on Picco (ESP32-S3 USB-OTG, restoring Serial/JTAG
    and remounting FAT on eject). on X4 (ESP32-C3 lacks USB-OTG), USB
    Mode transfers books over USB-Serial via the web app (or
    tools/pulp-usb.py).

web flasher
    https://hansmrtn.github.io/pulp-os/
    pure-Rust WebAssembly WebSerial flasher (X4 merged at 0x0, Picco
    app-only at 0xE0000 with chip-ID check) and X4 USB book manager.

building and flashing
    XTEink X4
        cargo build --release --locked
        espflash flash --monitor --chip esp32c3 \
            target/riscv32imc-unknown-none-elf/release/pulp-os

    BOOX Picco
        flash app-only at 0xE0000 to keep the vendor bootloader, NVS,
        and recovery intact. back up flash first and do not use
        cargo run.

        source ~/export-esp.sh
        cargo +esp build --config .cargo/picco.toml --release --locked \
            --no-default-features --features picco \
            --target xtensa-esp32s3-none-elf
        espflash save-image --chip esp32s3 --flash-mode dio \
            --flash-size 16mb --flash-freq 80mhz \
            --partition-table partitions-picco.csv \
            --target-app-partition app \
            target/xtensa-esp32s3-none-elf/release/pulp-os \
            target/picco.bin
        espflash write-bin --chip esp32s3 --port /dev/cu.usbmodem1101 \
            0xE0000 target/picco.bin

testing
    pure kernel and app logic runs natively on host via host-tests/
    without esp-hal.

        HOST=$(rustc -vV | awk '/^host:/{print $2}')
        cargo test --manifest-path host-tests/Cargo.toml \
            --target "$HOST" --features picco
        cargo test --manifest-path host-tests/Cargo.toml \
            --target "$HOST" --no-default-features --features x4

notes
    never enable -C force-frame-pointers on Xtensa, LLVM emits unaligned
    stack adjustments around wide calls.

    hardware references --
        https://github.com/crosspoint-reader/crosspoint-reader
        https://github.com/Free-Ink/freeink-sdk
