// USB transfer mode:
// - BOOX Picco (ESP32-S3): native USB Mass Storage Class (BOT/SCSI) over USB0 OTG.
//   Unmounts FAT cleanly, exposes the SD card directly as a removable USB drive,
//   then soft-disconnects, restores USB-Serial-JTAG PHY routing, and remounts FAT.
// - XTEink X4 (ESP32-C3): framed CRC-32 USB-Serial transfer over USB_SERIAL_JTAG
//   (ESP32-C3 lacks USB-OTG hardware). Paired with `tools/pulp-usb.py`.

use core::fmt::Write as FmtWrite;

use embassy_time::{Duration, Instant, Timer};
use esp_hal::delay::Delay;

use crate::board::action::{Action, ActionEvent, ButtonMapper};
use crate::board::{Epd, SCREEN_H, SCREEN_W};
use crate::drivers::sdcard::SdStorage;
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::kernel::tasks;
#[cfg(feature = "x4")]
use crate::ui::ButtonFeedback;
#[cfg(feature = "x4")]
use crate::ui::LARGE_MARGIN;
use crate::ui::{Alignment, BitmapLabel, CONTENT_TOP, Region, StackFmt};

use super::upload::UploadExit;

#[cfg(feature = "x4")]
const HEADING_X: u16 = LARGE_MARGIN;
#[cfg(feature = "x4")]
const HEADING_W: u16 = SCREEN_W - HEADING_X * 2;

const BODY_X: u16 = 24;
const BODY_W: u16 = SCREEN_W - BODY_X * 2;
const BODY_LINE_GAP: u16 = 10;
const FOOTER_Y: u16 = SCREEN_H - 60;

struct ScreenCtx<'a> {
    epd: &'a mut Epd,
    strip: &'a mut StripBuffer,
    delay: &'a mut Delay,
    ui_font_idx: u8,
    #[cfg(feature = "x4")]
    bumps: &'a ButtonFeedback,
}

async fn render_screen(
    screen: &mut ScreenCtx<'_>,
    lines: &[&str],
    footer: Option<&str>,
    full_refresh: bool,
) {
    let heading = fonts::heading_font(screen.ui_font_idx);
    let body = fonts::body_font(screen.ui_font_idx);
    let heading_h = heading.line_height;
    let body_h = body.line_height;
    let body_stride = body_h + BODY_LINE_GAP;

    #[cfg(feature = "x4")]
    let heading_region = Region::new(HEADING_X, CONTENT_TOP + 12, HEADING_W, heading_h);

    let body_area_top = CONTENT_TOP + 12 + heading_h + 40;
    let body_area_bottom = FOOTER_Y.saturating_sub(20);
    let body_area_h = body_area_bottom.saturating_sub(body_area_top);
    let total_body_h = if lines.is_empty() {
        0
    } else {
        (lines.len() as u16 - 1) * body_stride + body_h
    };
    let body_start_y = body_area_top + body_area_h.saturating_sub(total_body_h) / 2;
    let footer_region = Region::new(BODY_X, FOOTER_Y, BODY_W, body_h);

    #[cfg(feature = "x4")]
    let bumps = screen.bumps;
    let draw = |s: &mut StripBuffer| {
        #[cfg(feature = "x4")]
        BitmapLabel::new(heading_region, "USB Mode", heading)
            .alignment(Alignment::CenterLeft)
            .draw(s)
            .unwrap();
        #[cfg(feature = "picco")]
        crate::apps::widgets::touch_ui::header_with_font(s, "USB Mode", "", true, heading);

        for (i, line) in lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let y = body_start_y + (i as u16) * body_stride;
            let region = Region::new(BODY_X, y, BODY_W, body_h);
            BitmapLabel::new(region, line, body)
                .alignment(Alignment::Center)
                .draw(s)
                .unwrap();
        }

        if let Some(text) = footer {
            BitmapLabel::new(footer_region, text, body)
                .alignment(Alignment::Center)
                .draw(s)
                .unwrap();
        }

        #[cfg(feature = "x4")]
        bumps.draw(s);
        #[cfg(feature = "picco")]
        crate::apps::widgets::touch_ui::home_bar(s);
    };

    let ok = if full_refresh {
        screen
            .epd
            .full_refresh_async(screen.strip, screen.delay, &draw)
            .await
    } else {
        screen
            .epd
            .partial_refresh_async(screen.strip, screen.delay, 0, 0, SCREEN_W, SCREEN_H, &draw)
            .await
    };

    if !ok {
        screen.epd.recover(screen.delay);
        let _ = screen
            .epd
            .full_refresh_async(screen.strip, screen.delay, &draw)
            .await;
    }
}

fn check_exit_input(mapper: &mut ButtonMapper) -> Option<UploadExit> {
    while let Some(hw) = tasks::try_next_input() {
        if hw.requests_sleep() {
            return Some(UploadExit::Sleep);
        }
        #[cfg(feature = "picco")]
        if let crate::drivers::input::Event::Touch(touch) = hw {
            if crate::drivers::touch::goes_home(touch) {
                return Some(UploadExit::Home);
            }
            if let crate::drivers::touch::TouchEvent::Tap { x, y } = touch
                && crate::apps::widgets::touch_layout::contains(
                    crate::apps::widgets::touch_layout::BACK,
                    x,
                    y,
                )
            {
                return Some(UploadExit::Back);
            }
            continue;
        }
        if matches!(
            mapper.map_event(hw),
            Some(ActionEvent::Press(Action::Back) | ActionEvent::LongPress(Action::Back))
        ) {
            return Some(UploadExit::Back);
        }
    }
    None
}

fn format_bytes(out: &mut StackFmt<40>, label: &str, bytes: u64) {
    if bytes >= 1024 * 1024 {
        let mb10 = (bytes * 10) / (1024 * 1024);
        let _ = write!(out, "{}: {}.{} MB", label, mb10 / 10, mb10 % 10);
    } else if bytes >= 1024 {
        let _ = write!(out, "{}: {} KB", label, bytes / 1024);
    } else {
        let _ = write!(out, "{}: {} B", label, bytes);
    }
}

#[cfg(feature = "picco")]
mod picco_msc {
    use super::*;
    use esp_hal::otg_fs::{Usb, UsbBus};
    use usb_device::bus::UsbBusAllocator;
    use usb_device::prelude::*;

    use crate::drivers::sdcard::SdBlockStore;
    use crate::drivers::usb_msc::{MscEngine, Phase, SECTOR_SIZE, UsbMscClass};

    // Exclusive to run_usb_mode (non-reentrant special mode); dropped before return.
    static mut EP_MEMORY: [u32; 1024] = [0; 1024];

    #[inline]
    fn reset_data0_pid(ep_idx: usize, is_in: bool) {
        if (1..=6).contains(&ep_idx) {
            if is_in {
                esp_hal::peripherals::USB0::regs()
                    .in_ep(ep_idx - 1)
                    .diepctl()
                    .modify(|_, w| w.setd0pid().set_bit());
            } else {
                esp_hal::peripherals::USB0::regs()
                    .out_ep(ep_idx - 1)
                    .doepctl()
                    .modify(|_, w| w.setd0pid().set_bit());
            }
        }
    }

    fn disconnect_and_restore_serial_phy() {
        // Soft-disconnect USB-OTG pull-up so host sees a clean unplug, then
        // route the internal PHY back to USB_SERIAL_JTAG so espflash/logs work
        // again without resetting the board.
        esp_hal::peripherals::USB0::regs()
            .dctl()
            .modify(|_, w| w.sftdiscon().set_bit());
        esp_hal::delay::Delay::new().delay_millis(25);
        esp_hal::peripherals::LPWR::regs().usb_conf().modify(|_, w| {
            w.sw_hw_usb_phy_sel().clear_bit();
            w.sw_usb_phy_sel().clear_bit()
        });
        esp_hal::peripherals::USB_WRAP::regs()
            .otg_conf()
            .modify(|_, w| w.phy_sel().set_bit());
    }

    pub(super) async fn run(
        screen: &mut ScreenCtx<'_>,
        sd: &mut SdStorage,
        swap_buttons: bool,
    ) -> UploadExit {
        let mut mapper = ButtonMapper::new();
        mapper.set_swap(swap_buttons);
        let Some(card) = sd.take_card() else {
            render_screen(
                screen,
                &["No SD card detected.", "", "Insert an SD card and retry."],
                Some("Tap < to go back"),
                true,
            )
            .await;
            loop {
                if let Some(exit) = check_exit_input(&mut mapper) {
                    return exit;
                }
                Timer::after_millis(20).await;
            }
        };

        render_screen(
            screen,
            &[
                "Connect Picco to your computer",
                "with a USB-C cable.",
                "",
                "Waiting for host...",
            ],
            Some("Eject on computer or tap <"),
            true,
        )
        .await;

        let store = SdBlockStore::new(card);
        let engine = match MscEngine::new(store) {
            Ok(e) => e,
            Err(store) => {
                let _ = sd.remount_card(store.into_card());
                render_screen(
                    screen,
                    &["SD card size read failed."],
                    Some("Tap < to go back"),
                    true,
                )
                .await;
                loop {
                    if let Some(exit) = check_exit_input(&mut mapper) {
                        return exit;
                    }
                    Timer::after_millis(20).await;
                }
            }
        };

        let size_mb = (engine.num_blocks() as u64 * SECTOR_SIZE as u64) / (1024 * 1024);

        // Safety: USB0/GPIO19/GPIO20 are unused by any other driver; this mode
        // is exclusive and tears down USB-OTG + restores USB_SERIAL_JTAG on exit.
        let usb = Usb::new(
            unsafe { esp_hal::peripherals::USB0::steal() },
            unsafe { esp_hal::peripherals::GPIO20::steal() },
            unsafe { esp_hal::peripherals::GPIO19::steal() },
        );
        // Safety: run_usb_mode is non-reentrant; all references into EP_MEMORY
        // are dropped before returning.
        let ep_mem: &'static mut [u32] = unsafe {
            let ptr = core::ptr::addr_of_mut!(EP_MEMORY);
            (*ptr).fill(0);
            &mut *ptr
        };
        let usb_bus: UsbBusAllocator<_> = UsbBus::new(usb, ep_mem);

        let mut msc = UsbMscClass::new(&usb_bus, engine);
        let mut usb_dev = UsbDeviceBuilder::new(&usb_bus, UsbVidPid(0x303A, 0x4005))
            .strings(&[StringDescriptors::default()
                .manufacturer("Pulp OS")
                .product("Pulp SD Card")
                .serial_number("PULP0001")])
            .expect("usb descriptors")
            .device_class(0x00)
            .max_power(500)
            .expect("usb max_power")
            .build();

        let ep_in_idx = msc.ep_in_index();
        let ep_out_idx = msc.ep_out_index();
        let mut shown_connected = false;
        let mut last_ui_read = 0u64;
        let mut last_ui_write = 0u64;
        let mut last_ui_refresh = Instant::now();
        let mut last_usb_activity = Instant::now();
        let exit_reason;

        loop {
            let mut moved = false;
            // Tight burst poll while host is actively reading/writing sectors.
            for _ in 0..512 {
                let polled = usb_dev.poll(&mut [&mut msc]);
                let (serviced, unstall_in, unstall_out) = msc.service(usb_dev.bus());
                if unstall_in {
                    reset_data0_pid(ep_in_idx, true);
                }
                if unstall_out {
                    reset_data0_pid(ep_out_idx, false);
                }
                if polled || serviced {
                    moved = true;
                } else if msc.engine().phase() == Phase::Idle {
                    break;
                }
            }
            if moved {
                last_usb_activity = Instant::now();
            }

            if let Some(exit) = check_exit_input(&mut mapper) {
                exit_reason = exit;
                break;
            }

            if msc.engine().ejected {
                // Give host ~150 ms to read the final CSW before disconnecting.
                let flush_until = Instant::now() + Duration::from_millis(150);
                while Instant::now() < flush_until {
                    let _ = usb_dev.poll(&mut [&mut msc]);
                    let (_, ui, uo) = msc.service(usb_dev.bus());
                    if ui {
                        reset_data0_pid(ep_in_idx, true);
                    }
                    if uo {
                        reset_data0_pid(ep_out_idx, false);
                    }
                    embassy_futures::yield_now().await;
                }
                exit_reason = UploadExit::Back;
                break;
            }

            let connected = msc.engine().host_seen;
            let r_bytes = msc.engine().bytes_read;
            let w_bytes = msc.engine().bytes_written;
            let now = Instant::now();

            // Never freeze USB polling with an ~700 ms e-ink refresh while the
            // host is actively reading/writing sectors; wait for a quiet gap.
            let usb_quiet = now.duration_since(last_usb_activity) >= Duration::from_millis(800);
            let state_changed = connected && !shown_connected;
            let stats_changed = connected
                && (r_bytes != last_ui_read || w_bytes != last_ui_write)
                && now.duration_since(last_ui_refresh) >= Duration::from_secs(2);

            if usb_quiet && (state_changed || stats_changed) {
                shown_connected = true;
                last_ui_read = r_bytes;
                last_ui_write = w_bytes;
                last_ui_refresh = now;

                let mut cap = StackFmt::<40>::new();
                let _ = write!(cap, "Mounted ({} MB)", size_mb);
                let mut r_line = StackFmt::<40>::new();
                let mut w_line = StackFmt::<40>::new();
                format_bytes(&mut r_line, "Read", r_bytes);
                format_bytes(&mut w_line, "Written", w_bytes);
                render_screen(
                    screen,
                    &[
                        cap.as_str(),
                        "",
                        r_line.as_str(),
                        w_line.as_str(),
                        "",
                        "Copy books to the SD root.",
                    ],
                    Some("Eject on computer or tap <"),
                    false,
                )
                .await;
            }

            // Never sleep 1 ms while a SCSI command is in flight or USB was
            // recently active — sleeping 1 ms caps USB FS to ~64 KB/s.
            let usb_active = moved
                || msc.engine().phase() != Phase::Idle
                || now.duration_since(last_usb_activity) < Duration::from_millis(150);
            if usb_active {
                embassy_futures::yield_now().await;
            } else {
                Timer::after_millis(1).await;
            }
        }

        // Clean disconnect before dropping USB peripheral + remounting FAT.
        disconnect_and_restore_serial_phy();
        drop(usb_dev);
        let card = msc.into_store().into_card();
        drop(usb_bus);

        render_screen(
            screen,
            &["USB disconnected.", "", "Remounting SD card..."],
            None,
            false,
        )
        .await;

        let ok = sd.remount_card(card);
        if ok {
            let _ = crate::drivers::storage::ensure_pulp_dir(sd);
        }
        log::info!("usb: exited MSC mode (remount={})", ok);
        exit_reason
    }
}

#[cfg(feature = "x4")]
mod x4_serial {
    use super::*;
    use crate::apps::upload::{finalize_upload, sanitize_83};
    use crate::drivers::storage::{self, DirEntry, StreamFile};
    use crate::drivers::usb_serial_proto::{
        FrameDecoder, MAX_FRAME, MAX_PAYLOAD, OP_DELETE, OP_ERR, OP_GET_CHUNK, OP_LIST, OP_OK,
        OP_PING, OP_PUT_BEGIN, OP_PUT_CHUNK, OP_PUT_END, encode_frame,
    };
    use alloc::boxed::Box;
    use esp_hal::usb_serial_jtag::UsbSerialJtag;

    const TEMP_USB_NAME: &str = "PULPUSB.TMP";
    const MAX_USB_FILE_BYTES: u32 = 16 * 1024 * 1024;

    struct PutState {
        target: [u8; 13],
        target_len: u8,
        expected_size: u32,
        written: u32,
        active: bool,
    }

    impl PutState {
        const fn new() -> Self {
            Self {
                target: [0; 13],
                target_len: 0,
                expected_size: 0,
                written: 0,
                active: false,
            }
        }

        fn target_str(&self) -> &str {
            core::str::from_utf8(&self.target[..self.target_len as usize]).unwrap_or("")
        }
    }

    fn send_reply(
        serial: &mut UsbSerialJtag<'_, esp_hal::Blocking>,
        opcode: u8,
        seq: u8,
        payload: &[u8],
        tx_buf: &mut [u8; MAX_FRAME],
    ) {
        let Some(n) = encode_frame(opcode, seq, payload, tx_buf) else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        for chunk in tx_buf[..n].chunks(64) {
            for &b in chunk {
                while serial.write_byte_nb(b).is_err() {
                    if Instant::now() >= deadline {
                        return;
                    }
                }
            }
            if chunk.len() < 64 {
                let _ = serial.flush_tx_nb();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_frame<'a>(
        opcode: u8,
        seq: u8,
        payload: &[u8],
        sd: &'a SdStorage,
        put: &mut PutState,
        put_file: &mut Option<StreamFile<'a>>,
        serial: &mut UsbSerialJtag<'_, esp_hal::Blocking>,
        tx_buf: &mut [u8; MAX_FRAME],
        resp_buf: &mut [u8; MAX_PAYLOAD],
        bytes_in: &mut u64,
        bytes_out: &mut u64,
        last_file: &mut StackFmt<24>,
    ) -> bool {
        let mut ui_dirty = false;
        match opcode {
            OP_PING => {
                send_reply(serial, OP_OK, seq, b"PULP-X4", tx_buf);
            }
            OP_LIST => {
                let mut entries = [DirEntry::EMPTY; 48];
                match storage::list_root_files(sd, &mut entries) {
                    Ok(count) => {
                        let mut pos = 0usize;
                        for entry in &entries[..count] {
                            let name = entry.name_str().as_bytes();
                            let need = 1 + name.len() + 4;
                            if pos + need > resp_buf.len() {
                                break;
                            }
                            resp_buf[pos] = name.len() as u8;
                            pos += 1;
                            resp_buf[pos..pos + name.len()].copy_from_slice(name);
                            pos += name.len();
                            resp_buf[pos..pos + 4].copy_from_slice(&entry.size.to_le_bytes());
                            pos += 4;
                        }
                        send_reply(serial, OP_OK, seq, &resp_buf[..pos], tx_buf);
                    }
                    Err(_) => send_reply(serial, OP_ERR, seq, b"list failed", tx_buf),
                }
            }
            OP_PUT_BEGIN => {
                *put_file = None;
                put.active = false;
                if payload.len() < 5 {
                    send_reply(serial, OP_ERR, seq, b"bad put_begin", tx_buf);
                    return false;
                }
                let size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                if size == 0 || size > MAX_USB_FILE_BYTES {
                    send_reply(serial, OP_ERR, seq, b"invalid size", tx_buf);
                    return false;
                }
                let (name_buf, name_len) = sanitize_83(&payload[4..]);
                let name_str = core::str::from_utf8(&name_buf[..name_len as usize]).unwrap_or("");
                if name_str.is_empty() || name_str == TEMP_USB_NAME {
                    send_reply(serial, OP_ERR, seq, b"invalid filename", tx_buf);
                    return false;
                }
                let _ = storage::delete_file(sd, TEMP_USB_NAME);
                match StreamFile::open_root_create(sd, TEMP_USB_NAME) {
                    Ok(f) => {
                        *put_file = Some(f);
                        put.target = name_buf;
                        put.target_len = name_len;
                        put.expected_size = size;
                        put.written = 0;
                        put.active = true;
                        send_reply(serial, OP_OK, seq, name_str.as_bytes(), tx_buf);
                    }
                    Err(_) => send_reply(serial, OP_ERR, seq, b"open temp failed", tx_buf),
                }
            }
            OP_PUT_CHUNK => {
                if !put.active || payload.len() < 4 {
                    send_reply(serial, OP_ERR, seq, b"no active put", tx_buf);
                    return false;
                }
                let offset = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let data = &payload[4..];
                if offset != put.written {
                    send_reply(serial, OP_ERR, seq, b"offset mismatch", tx_buf);
                    return false;
                }
                if put.written.saturating_add(data.len() as u32) > put.expected_size {
                    send_reply(serial, OP_ERR, seq, b"overflow", tx_buf);
                    return false;
                }
                if let Some(ref mut f) = *put_file {
                    if f.write(data).is_err() {
                        *put_file = None;
                        put.active = false;
                        let _ = storage::delete_file(sd, TEMP_USB_NAME);
                        send_reply(serial, OP_ERR, seq, b"sd write failed", tx_buf);
                        return false;
                    }
                    put.written += data.len() as u32;
                    *bytes_in += data.len() as u64;
                    send_reply(serial, OP_OK, seq, &[], tx_buf);
                } else {
                    send_reply(serial, OP_ERR, seq, b"file closed", tx_buf);
                }
            }
            OP_PUT_END => {
                *put_file = None;
                if !put.active || put.written != put.expected_size {
                    put.active = false;
                    let _ = storage::delete_file(sd, TEMP_USB_NAME);
                    send_reply(serial, OP_ERR, seq, b"incomplete put", tx_buf);
                    return false;
                }
                put.active = false;
                let target = put.target_str();
                match finalize_upload(sd, TEMP_USB_NAME, target) {
                    Ok(()) => {
                        *last_file = StackFmt::new();
                        let _ = write!(last_file, "Saved {}", target);
                        ui_dirty = true;
                        send_reply(serial, OP_OK, seq, target.as_bytes(), tx_buf);
                    }
                    Err(msg) => send_reply(serial, OP_ERR, seq, msg.as_bytes(), tx_buf),
                }
            }
            OP_GET_CHUNK => {
                if payload.len() < 7 {
                    send_reply(serial, OP_ERR, seq, b"bad get_chunk", tx_buf);
                    return false;
                }
                let offset = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let max_len = (u16::from_le_bytes([payload[4], payload[5]]) as usize)
                    .min(MAX_PAYLOAD - 4);
                let Ok(name) = core::str::from_utf8(&payload[6..]) else {
                    send_reply(serial, OP_ERR, seq, b"bad utf8", tx_buf);
                    return false;
                };
                match storage::file_size(sd, name) {
                    Ok(total) => {
                        resp_buf[0..4].copy_from_slice(&total.to_le_bytes());
                        if offset >= total || max_len == 0 {
                            send_reply(serial, OP_OK, seq, &resp_buf[..4], tx_buf);
                        } else {
                            match storage::read_file_chunk(
                                sd,
                                name,
                                offset,
                                &mut resp_buf[4..4 + max_len],
                            ) {
                                Ok(n) => {
                                    *bytes_out += n as u64;
                                    send_reply(serial, OP_OK, seq, &resp_buf[..4 + n], tx_buf);
                                }
                                Err(_) => send_reply(serial, OP_ERR, seq, b"read failed", tx_buf),
                            }
                        }
                    }
                    Err(_) => send_reply(serial, OP_ERR, seq, b"not found", tx_buf),
                }
            }
            OP_DELETE => {
                let Ok(name) = core::str::from_utf8(payload) else {
                    send_reply(serial, OP_ERR, seq, b"bad utf8", tx_buf);
                    return false;
                };
                if name.is_empty() || name.len() > 12 || name == TEMP_USB_NAME {
                    send_reply(serial, OP_ERR, seq, b"invalid name", tx_buf);
                    return false;
                }
                match storage::delete_file(sd, name) {
                    Ok(()) => {
                        *last_file = StackFmt::new();
                        let _ = write!(last_file, "Deleted {}", name);
                        ui_dirty = true;
                        send_reply(serial, OP_OK, seq, &[], tx_buf);
                    }
                    Err(_) => send_reply(serial, OP_ERR, seq, b"delete failed", tx_buf),
                }
            }
            _ => send_reply(serial, OP_ERR, seq, b"unknown opcode", tx_buf),
        }
        ui_dirty
    }

    pub(super) async fn run(
        screen: &mut ScreenCtx<'_>,
        sd: &mut SdStorage,
        swap_buttons: bool,
    ) -> UploadExit {
        let mut mapper = ButtonMapper::new();
        mapper.set_swap(swap_buttons);
        if !sd.probe_ok() {
            render_screen(
                screen,
                &["No SD card detected.", "", "Insert an SD card and retry."],
                Some("Press Back to exit"),
                true,
            )
            .await;
            loop {
                if let Some(exit) = check_exit_input(&mut mapper) {
                    return exit;
                }
                Timer::after_millis(20).await;
            }
        }

        render_screen(
            screen,
            &[
                "USB transfer ready.",
                "",
                "Open hansmrtn.github.io/pulp-os",
                "to add or remove books.",
            ],
            Some("Press Back to exit"),
            true,
        )
        .await;

        // Silence kernel logger while sharing USB_SERIAL_JTAG so log lines
        // never interleave into binary transfer frames.
        let prev_log = log::max_level();
        // Safety: single-core ESP32-C3; no concurrent log level writers.
        unsafe { log::set_max_level_racy(log::LevelFilter::Off) };

        // Safety: USB_DEVICE is used exclusively during X4 USB-Serial mode;
        // logging is silenced until USB_DEVICE is dropped on exit.
        let mut serial =
            UsbSerialJtag::new(unsafe { esp_hal::peripherals::USB_DEVICE::steal() });
        let mut decoder = Box::new(FrameDecoder::new());
        let mut tx_buf = Box::new([0u8; MAX_FRAME]);
        let mut resp_buf = Box::new([0u8; MAX_PAYLOAD]);
        let mut put = PutState::new();
        let mut bytes_in = 0u64;
        let mut bytes_out = 0u64;
        let mut last_file = StackFmt::<24>::new();
        let mut last_ui_refresh = Instant::now();
        let mut ui_dirty = false;
        let exit_reason;

        // Keep StreamFile scoped so `sd` borrow ends cleanly on exit.
        {
            let mut put_file: Option<StreamFile<'_>> = None;
            loop {
                let mut got_byte = false;
                for _ in 0..256 {
                    match serial.read_byte() {
                        Ok(b) => {
                            got_byte = true;
                            if let Some(res) = decoder.push(b) {
                                match res {
                                    Ok(frame) => {
                                        if handle_frame(
                                            frame.opcode,
                                            frame.seq,
                                            frame.payload,
                                            sd,
                                            &mut put,
                                            &mut put_file,
                                            &mut serial,
                                            &mut tx_buf,
                                            &mut resp_buf,
                                            &mut bytes_in,
                                            &mut bytes_out,
                                            &mut last_file,
                                        ) {
                                            ui_dirty = true;
                                        }
                                    }
                                    Err(()) => {
                                        send_reply(&mut serial, OP_ERR, 0, b"crc error", &mut tx_buf);
                                    }
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }

                if let Some(exit) = check_exit_input(&mut mapper) {
                    exit_reason = exit;
                    break;
                }

                if ui_dirty && Instant::now().duration_since(last_ui_refresh) >= Duration::from_secs(1)
                {
                    ui_dirty = false;
                    last_ui_refresh = Instant::now();
                    let mut in_line = StackFmt::<40>::new();
                    let mut out_line = StackFmt::<40>::new();
                    format_bytes(&mut in_line, "Received", bytes_in);
                    format_bytes(&mut out_line, "Sent", bytes_out);
                    render_screen(
                        screen,
                        &[
                            "USB-Serial connected.",
                            "",
                            last_file.as_str(),
                            in_line.as_str(),
                            out_line.as_str(),
                        ],
                        Some("Press Back to exit"),
                        false,
                    )
                    .await;
                }

                if got_byte {
                    embassy_futures::yield_now().await;
                } else {
                    Timer::after_millis(2).await;
                }
            }
            drop(put_file);
        }

        if put.active {
            let _ = storage::delete_file(sd, TEMP_USB_NAME);
        }
        // Safety: single-core ESP32-C3; restores previous log level.
        unsafe { log::set_max_level_racy(prev_log) };
        log::info!(
            "usb-serial: exited (in={}B out={}B)",
            bytes_in,
            bytes_out
        );
        exit_reason
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_usb_mode(
    epd: &mut Epd,
    strip: &mut StripBuffer,
    delay: &mut Delay,
    sd: &mut SdStorage,
    ui_font_idx: u8,
    swap_buttons: bool,
    #[cfg(feature = "x4")] bumps: &ButtonFeedback,
) -> UploadExit {
    let mut screen = ScreenCtx {
        epd,
        strip,
        delay,
        ui_font_idx,
        #[cfg(feature = "x4")]
        bumps,
    };

    #[cfg(feature = "picco")]
    {
        picco_msc::run(&mut screen, sd, swap_buttons).await
    }

    #[cfg(feature = "x4")]
    {
        x4_serial::run(&mut screen, sd, swap_buttons).await
    }
}
