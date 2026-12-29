pulp-os -- bare-metal no_std Rust e-reader OS for XTEink X4 and BOOX Picco

architecture
    strip rendering
        480x800 pages draw in 12 strips of 40 rows through a 4 KB buffer
        instead of a 48 KB framebuffer. fits in ~172 KB DRAM on ESP32-C3
        with 64 KB reclaimed from the bootloader.

    static kernel boundary
        apps talk to KernelHandle with static enum dispatch on Embassy
        and esp-rtos. no dyn Trait and no direct peripheral access.

    board split
        kernel/src/board/caps.rs holds layout bounds, memory budgets,
        and hardware flags. X4 shares one SPI bus between SSD1677 and SD
        via CriticalSectionDevice. Picco uses separate SPI buses, touch,
        I2C frontlight, PCF8563 RTC, and 4 MB PSRAM.

    4-gray on Picco
        five B/W and grayscale planes in 240 KB PSRAM diff partial
        updates on the SSD2677, with a single-pass 4-gray full waveform
        for covers and text and a fast B/W waveform for sleep.

    streaming epub
        smol-epub parses ZIP/OPF/HTML and decodes JPEG, PNG, and GIF
        straight from SD, caching chapter tables and scaled covers on
        card.

    procedural sleep art
        fixed-point no_std vector curves draw straight into each strip
        on lock with zero framebuffer, seeded from the RTC clock and
        sleep counter across seven generative families.

    sleep and power
        reading state stays in .rtc_fast.persistent across deep sleep.
        on Picco the AW32001 charger driver disables the 160 s watchdog,
        enables charging, and sets a 3.03 V hardware cutoff.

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

notes
    never enable -C force-frame-pointers on Xtensa, LLVM emits unaligned
    stack adjustments around wide calls.

    hardware references --
        https://github.com/crosspoint-reader/crosspoint-reader
        https://github.com/Free-Ink/freeink-sdk
