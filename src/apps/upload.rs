// wifi upload server: HTTP file upload + mDNS (pulp.local)

use alloc::string::String;
use core::fmt::Write as FmtWrite;

use embassy_futures::select::{Either, select};
use embassy_net::IpListenEndpoint;
use embassy_net::tcp::TcpSocket;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Write as AsyncWrite;
use esp_hal::delay::Delay;
use esp_radio::wifi::{ClientConfig, Config, ModeConfig};
use log::info;

use crate::board::action::{Action, ActionEvent, ButtonMapper};
use crate::board::{Epd, SCREEN_H, SCREEN_W};
use crate::drivers::sdcard::SdStorage;
use crate::drivers::storage;
use crate::drivers::strip::StripBuffer;
use crate::fonts;
use crate::fonts::bitmap::BitmapFont;
use crate::kernel::tasks;
use crate::state::settings::WifiConfig;
#[cfg(feature = "x4")]
use crate::ui::ButtonFeedback;
#[cfg(feature = "x4")]
use crate::ui::LARGE_MARGIN;
use crate::ui::{Alignment, BitmapLabel, CONTENT_TOP, Region, stack_fmt};
pub(super) enum UploadExit {
    Back,
    #[cfg(feature = "picco")]
    Home,
    Sleep,
}

#[cfg(feature = "x4")]
const HEADING_X: u16 = LARGE_MARGIN;
#[cfg(feature = "x4")]
const HEADING_W: u16 = SCREEN_W - HEADING_X * 2;

const BODY_X: u16 = 24;
const BODY_W: u16 = SCREEN_W - BODY_X * 2;
const BODY_LINE_GAP: u16 = 10;
const FOOTER_Y: u16 = SCREEN_H - 60;

const HTTP_200_HTML: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n";
const HTTP_200_JSON: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
const HTTP_200_TEXT: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
const HTTP_500_TEXT: &[u8] =
    b"HTTP/1.0 500 Internal Server Error\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
const HTTP_400_TEXT: &[u8] =
    b"HTTP/1.0 400 Bad Request\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
const HTTP_413_TEXT: &[u8] =
    b"HTTP/1.0 413 Content Too Large\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
const HTTP_401_TEXT: &[u8] =
    b"HTTP/1.0 401 Unauthorized\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n";
const HTTP_404: &[u8] = b"HTTP/1.0 404 Not Found\r\nConnection: close\r\n\r\nNot Found";

const UPLOAD_PAGE: &[u8] = include_bytes!("../../assets/upload.html");

const MDNS_PORT: u16 = 5353;

// "pulp.local" in DNS wire format: length-prefixed labels + NUL
const HOSTNAME_WIRE: [u8; 12] = [
    4, b'p', b'u', b'l', b'p', //
    5, b'l', b'o', b'c', b'a', b'l', //
    0,
];

const MDNS_RESPONSE_LEN: usize = 38;

const MAX_BOUNDARY_LEN: usize = 120;
const WORK_BUF_SIZE: usize = 2048;
const MAX_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
const MAX_UPLOAD_BODY_BYTES: usize = MAX_UPLOAD_BYTES + 4 * 1024;
const TEMP_UPLOAD_NAME: &str = "PULPUP.TMP";
const BACKUP_UPLOAD_NAME: &str = "PULPBAK.TMP";

// TCP buffer sizes

const TCP_RX_BUF_SIZE: usize = 2048;
const TCP_TX_BUF_SIZE: usize = 1536;

const HTTP_HEADER_BUF_SIZE: usize = 1024;

const DIR_LIST_MAX: usize = 64;

// HTTP timing
const HTTP_TIMEOUT_SECS: u64 = 30;
const HTTP_SESSION_TIMEOUT_SECS: u64 = 15 * 60;
const ACCEPT_RETRY_MS: u64 = 200;

const SOCKET_CLOSE_DELAY_MS: u64 = 50;

const MDNS_BIND_RETRY_MS: u64 = 100;

enum ServerEvent {
    Nothing,
    Uploaded { name: [u8; 13], name_len: u8 },
    UploadFailed,
    Deleted { name: [u8; 13], name_len: u8 },
    DeleteFailed,
}

async fn show_error_and_exit(
    epd: &mut Epd,
    strip: &mut StripBuffer,
    delay: &mut Delay,
    heading: &'static BitmapFont,
    body: &'static BitmapFont,
    lines: &[&str],
    #[cfg(feature = "x4")] bumps: &ButtonFeedback,
) -> UploadExit {
    render_screen(
        epd,
        strip,
        delay,
        heading,
        body,
        lines,
        Some("Press BACK to exit"),
        #[cfg(feature = "x4")]
        bumps,
        false,
    )
    .await;
    drain_until_back().await
}

pub(super) async fn run_upload_mode(
    wifi: esp_hal::peripherals::WIFI<'static>,
    epd: &mut Epd,
    strip: &mut StripBuffer,
    delay: &mut Delay,
    sd: &SdStorage,
    ui_font_size_idx: u8,
    #[cfg(feature = "x4")] bumps: &ButtonFeedback,
    wifi_cfg: &WifiConfig,
) -> UploadExit {
    #[cfg(feature = "x4")]
    let heading = fonts::heading_font(ui_font_size_idx);
    #[cfg(feature = "picco")]
    let heading = fonts::heading_font(ui_font_size_idx.min(2));
    #[cfg(feature = "x4")]
    let body = fonts::chrome_font();
    #[cfg(feature = "picco")]
    let body = fonts::body_font(ui_font_size_idx.clamp(1, 2));

    if !wifi_cfg.has_credentials() {
        return show_error_and_exit(
            epd,
            strip,
            delay,
            heading,
            body,
            &[
                "No WiFi credentials!",
                "Set wifi_ssid in",
                "_PULP/SETTINGS.TXT",
            ],
            #[cfg(feature = "x4")]
            bumps,
        )
        .await;
    }

    let ssid = wifi_cfg.ssid();
    let password = wifi_cfg.password();

    {
        let mut msg_buf = [0u8; 64];
        let msg_len = stack_fmt(&mut msg_buf, |w| {
            let _ = write!(w, "Connecting to '{}'...", ssid);
        });
        let msg = core::str::from_utf8(&msg_buf[..msg_len]).unwrap_or("Connecting...");
        render_screen(
            epd,
            strip,
            delay,
            heading,
            body,
            &[msg],
            None,
            #[cfg(feature = "x4")]
            bumps,
            true,
        )
        .await;
    }

    let radio = match esp_radio::init() {
        Ok(r) => r,
        Err(e) => {
            info!("upload: radio init failed: {:?}", e);
            return show_error_and_exit(
                epd,
                strip,
                delay,
                heading,
                body,
                &["Radio init failed!"],
                #[cfg(feature = "x4")]
                bumps,
            )
            .await;
        }
    };

    let (mut wifi_ctrl, interfaces) = match esp_radio::wifi::new(&radio, wifi, Config::default()) {
        Ok(pair) => pair,
        Err(e) => {
            info!("upload: wifi::new failed: {:?}", e);
            return show_error_and_exit(
                epd,
                strip,
                delay,
                heading,
                body,
                &["WiFi init failed!"],
                #[cfg(feature = "x4")]
                bumps,
            )
            .await;
        }
    };

    let client_cfg = ClientConfig::default()
        .with_ssid(String::from(ssid))
        .with_password(String::from(password));

    if let Err(e) = wifi_ctrl.set_config(&ModeConfig::Client(client_cfg)) {
        info!("upload: set_config failed: {:?}", e);
        return show_error_and_exit(
            epd,
            strip,
            delay,
            heading,
            body,
            &["WiFi config error!"],
            #[cfg(feature = "x4")]
            bumps,
        )
        .await;
    }

    if let Err(e) = wifi_ctrl.start_async().await {
        info!("upload: start failed: {:?}", e);
        return show_error_and_exit(
            epd,
            strip,
            delay,
            heading,
            body,
            &["WiFi start failed!"],
            #[cfg(feature = "x4")]
            bumps,
        )
        .await;
    }

    info!("upload: wifi started, connecting to '{}'", ssid);

    let connection = match select(wifi_ctrl.connect_async(), drain_until_back()).await {
        Either::First(result) => result,
        Either::Second(exit) => {
            let _ = wifi_ctrl.stop_async().await;
            return exit;
        }
    };
    if let Err(e) = connection {
        info!("upload: connect failed: {:?}", e);
        let _ = wifi_ctrl.stop_async().await;
        return show_error_and_exit(
            epd,
            strip,
            delay,
            heading,
            body,
            &["Connection failed!"],
            #[cfg(feature = "x4")]
            bumps,
        )
        .await;
    }

    info!("upload: connected to '{}'", ssid);
    let upload_pin = esp_hal::rng::Rng::new().random() % 1_000_000;

    let net_config = embassy_net::Config::dhcpv4(Default::default());
    let seed = {
        let rng = esp_hal::rng::Rng::new();
        (rng.random() as u64) << 32 | rng.random() as u64
    };

    let mut resources = embassy_net::StackResources::<4>::new();
    let (stack, mut runner) = embassy_net::new(interfaces.sta, net_config, &mut resources, seed);

    let got_ip = match select(
        runner.run(),
        select(stack.wait_config_up(), drain_until_back()),
    )
    .await
    {
        Either::Second(Either::First(_)) => Ok(()),
        Either::Second(Either::Second(exit)) => Err(exit),
        _ => unreachable!(),
    };

    if let Err(exit) = got_ip {
        info!("upload: user exited during DHCP");
        let _ = wifi_ctrl.stop_async().await;
        return exit;
    }

    let ip_octets: [u8; 4] = if let Some(cfg) = stack.config_v4() {
        cfg.address.address().octets()
    } else {
        [0, 0, 0, 0]
    };

    let mut ip_buf = [0u8; 48];
    let ip_len = stack_fmt(&mut ip_buf, |w| {
        let _ = write!(
            w,
            "({}.{}.{}.{})",
            ip_octets[0], ip_octets[1], ip_octets[2], ip_octets[3]
        );
    });
    let ip_str = core::str::from_utf8(&ip_buf[..ip_len]).unwrap_or("???");

    info!(
        "upload: serving at http://pulp.local/  ({})",
        core::str::from_utf8(&ip_buf[1..ip_len.saturating_sub(1)]).unwrap_or("?")
    );

    #[cfg(feature = "picco")]
    let ntp_ok = match select(runner.run(), sync_ntp(stack)).await {
        Either::Second(ok) => ok,
        _ => false,
    };
    #[cfg(feature = "x4")]
    let ntp_ok = false;

    let mut pin_buf = [0u8; 24];
    let pin_len = stack_fmt(&mut pin_buf, |w| {
        let _ = write!(w, "PIN: {:06}", upload_pin);
    });
    let pin_str = core::str::from_utf8(&pin_buf[..pin_len]).unwrap_or("PIN: ------");

    let status_line = if ntp_ok {
        "Clock synced via NTP"
    } else {
        "Press BACK to exit"
    };

    render_screen(
        epd,
        strip,
        delay,
        heading,
        body,
        &["http://pulp.local/", ip_str, pin_str],
        Some(status_line),
        #[cfg(feature = "x4")]
        bumps,
        false,
    )
    .await;

    let mut rx_buf = [0u8; TCP_RX_BUF_SIZE];
    let mut tx_buf = [0u8; TCP_TX_BUF_SIZE];

    let session = with_timeout(Duration::from_secs(HTTP_SESSION_TIMEOUT_SECS), async {
        loop {
            let inner_result = match select(
                runner.run(),
                select(
                    select(
                        serve_one_request(stack, &mut rx_buf, &mut tx_buf, sd, upload_pin),
                        mdns_respond_once(stack, ip_octets),
                    ),
                    drain_until_back(),
                ),
            )
            .await
            {
                Either::Second(Either::First(inner)) => inner,
                Either::Second(Either::Second(exit)) => break exit,
                _ => unreachable!(),
            };

            let event = match inner_result {
                Either::First(ev) => ev,
                Either::Second(()) => ServerEvent::Nothing,
            };

            match event {
                ServerEvent::Uploaded { name, name_len } => {
                    let fname = core::str::from_utf8(&name[..name_len as usize]).unwrap_or("???");
                    info!("upload: file saved as '{}'", fname);
                }
                ServerEvent::UploadFailed => {
                    info!("upload: file upload failed");
                }
                ServerEvent::Deleted { name, name_len } => {
                    let fname = core::str::from_utf8(&name[..name_len as usize]).unwrap_or("???");
                    info!("upload: deleted '{}'", fname);
                }
                ServerEvent::DeleteFailed => {
                    info!("upload: file delete failed");
                }
                ServerEvent::Nothing => {}
            }
        }
    })
    .await;
    if session.is_err() {
        info!("upload: session limit reached");
    }

    info!("upload: exiting, tearing down WiFi");
    let _ = wifi_ctrl.stop_async().await;
    session.unwrap_or(UploadExit::Back)
}

async fn send_and_close(socket: &mut TcpSocket<'_>, header: &[u8], body: &[u8]) {
    let _ = socket.write_all(header).await;
    let _ = socket.write_all(body).await;
    let _ = socket.flush().await;
    close_socket(socket).await;
}

async fn serve_one_request(
    stack: embassy_net::Stack<'_>,
    rx_buf: &mut [u8],
    tx_buf: &mut [u8],
    sd: &SdStorage,
    upload_pin: u32,
) -> ServerEvent {
    let mut socket = TcpSocket::new(stack, rx_buf, tx_buf);
    socket.set_timeout(Some(Duration::from_secs(HTTP_TIMEOUT_SECS)));

    if socket
        .accept(IpListenEndpoint {
            addr: None,
            port: 80,
        })
        .await
        .is_err()
    {
        Timer::after(Duration::from_millis(ACCEPT_RETRY_MS)).await;
        return ServerEvent::Nothing;
    }

    let mut hdr = [0u8; HTTP_HEADER_BUF_SIZE];
    let mut hdr_len = 0usize;

    loop {
        match socket.read(&mut hdr[hdr_len..]).await {
            Ok(0) => {
                close_socket(&mut socket).await;
                return ServerEvent::Nothing;
            }
            Ok(n) => {
                hdr_len += n;
                if hdr[..hdr_len].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
                if hdr_len >= hdr.len() {
                    let _ = socket
                        .write_all(b"HTTP/1.0 431 Headers Too Large\r\n\r\n")
                        .await;
                    close_socket(&mut socket).await;
                    return ServerEvent::Nothing;
                }
            }
            Err(_) => {
                close_socket(&mut socket).await;
                return ServerEvent::Nothing;
            }
        }
    }

    // the loop above only breaks when \r\n\r\n is found, so unwrap is safe
    let headers_end = find_subsequence(&hdr[..hdr_len], b"\r\n\r\n").unwrap();
    let body_offset = headers_end + 4;
    let initial_body = &hdr[body_offset..hdr_len];
    let headers = &hdr[..headers_end];

    let first_line_end = headers
        .iter()
        .position(|&b| b == b'\r')
        .unwrap_or(headers.len());
    let request_line = &headers[..first_line_end];

    let is_get = request_line.starts_with(b"GET ");
    let is_post = request_line.starts_with(b"POST ");

    let path = extract_path(request_line);

    if is_get && path == b"/" {
        send_and_close(&mut socket, HTTP_200_HTML, UPLOAD_PAGE).await;
        return ServerEvent::Nothing;
    }

    if is_get && path == b"/files" {
        if !request_authorized(headers, upload_pin) {
            send_and_close(&mut socket, HTTP_401_TEXT, b"PIN required").await;
            return ServerEvent::Nothing;
        }
        return handle_get_files(&mut socket, sd).await;
    }

    if is_post && path == b"/upload" {
        if !request_authorized(headers, upload_pin) {
            send_and_close(&mut socket, HTTP_401_TEXT, b"PIN required").await;
            return ServerEvent::UploadFailed;
        }
        return handle_post_upload(&mut socket, sd, headers, initial_body).await;
    }

    if is_post && path == b"/delete" {
        if !request_authorized(headers, upload_pin) {
            send_and_close(&mut socket, HTTP_401_TEXT, b"PIN required").await;
            return ServerEvent::DeleteFailed;
        }
        return handle_post_delete(&mut socket, sd, headers, initial_body).await;
    }

    send_and_close(&mut socket, HTTP_404, b"").await;
    ServerEvent::Nothing
}

async fn handle_get_files(socket: &mut TcpSocket<'_>, sd: &SdStorage) -> ServerEvent {
    let mut entries = [storage::DirEntry::EMPTY; DIR_LIST_MAX];
    let count = match storage::list_root_files(sd, &mut entries) {
        Ok(n) => n,
        Err(_) => {
            send_and_close(socket, HTTP_500_TEXT, b"File listing failed").await;
            return ServerEvent::Nothing;
        }
    };

    let _ = socket.write_all(HTTP_200_JSON).await;
    let _ = socket.write_all(b"[").await;
    let mut json_buf = [0u8; 80];
    for (i, e) in entries.iter().enumerate().take(count) {
        let len = stack_fmt(&mut json_buf, |w| {
            let _ = write!(w, "{{\"name\":\"{}\",\"size\":{}}}", e.name_str(), e.size);
            if i + 1 < count {
                let _ = w.write_str(",");
            }
        });
        let _ = socket.write_all(&json_buf[..len]).await;
    }
    let _ = socket.write_all(b"]").await;
    let _ = socket.flush().await;
    close_socket(socket).await;
    ServerEvent::Nothing
}

async fn handle_post_upload(
    socket: &mut TcpSocket<'_>,
    sd: &SdStorage,
    headers: &[u8],
    initial_body: &[u8],
) -> ServerEvent {
    let content_len = match extract_content_length(headers) {
        Some(0) | None => {
            send_and_close(socket, HTTP_400_TEXT, b"Content-Length required").await;
            return ServerEvent::UploadFailed;
        }
        Some(n) if n > MAX_UPLOAD_BODY_BYTES => {
            send_and_close(socket, HTTP_413_TEXT, b"Upload too large").await;
            return ServerEvent::UploadFailed;
        }
        Some(n) => n,
    };

    let boundary = match find_boundary(headers) {
        Some(b) => b,
        None => {
            send_and_close(socket, HTTP_400_TEXT, b"Missing multipart boundary").await;
            return ServerEvent::UploadFailed;
        }
    };

    match handle_upload(socket, sd, boundary, content_len, initial_body).await {
        Ok((name_buf, name_len)) => {
            send_and_close(socket, HTTP_200_TEXT, b"OK").await;
            ServerEvent::Uploaded {
                name: name_buf,
                name_len,
            }
        }
        Err(e) => {
            info!("upload: handle_upload error: {}", e);
            send_and_close(socket, HTTP_500_TEXT, e.as_bytes()).await;
            ServerEvent::UploadFailed
        }
    }
}

async fn handle_post_delete(
    socket: &mut TcpSocket<'_>,
    sd: &SdStorage,
    headers: &[u8],
    initial_body: &[u8],
) -> ServerEvent {
    let content_len = match extract_content_length(headers) {
        Some(n) if n > 0 && n <= 13 => n, // 8.3 filename max
        _ => {
            send_and_close(socket, HTTP_400_TEXT, b"Invalid Content-Length").await;
            return ServerEvent::DeleteFailed;
        }
    };
    let mut body = [0u8; 16];
    if initial_body.len() > content_len {
        send_and_close(socket, HTTP_400_TEXT, b"Request body too large").await;
        return ServerEvent::DeleteFailed;
    }
    let have = initial_body.len();
    body[..have].copy_from_slice(&initial_body[..have]);
    let mut body_len = have;

    while body_len < content_len {
        match socket.read(&mut body[body_len..content_len]).await {
            Ok(0) => break,
            Ok(n) => body_len += n,
            Err(_) => break,
        }
    }

    if body_len != content_len {
        send_and_close(socket, HTTP_400_TEXT, b"Incomplete request body").await;
        return ServerEvent::DeleteFailed;
    }

    let name = match core::str::from_utf8(&body[..body_len]) {
        Ok(s) => s.trim(),
        Err(_) => {
            send_and_close(socket, HTTP_500_TEXT, b"Invalid filename").await;
            return ServerEvent::DeleteFailed;
        }
    };

    if name.is_empty() || name.len() > 12 || matches!(name, TEMP_UPLOAD_NAME | BACKUP_UPLOAD_NAME) {
        send_and_close(socket, HTTP_500_TEXT, b"Invalid filename").await;
        return ServerEvent::DeleteFailed;
    }

    let mut name_buf = [0u8; 13];
    let name_bytes = name.as_bytes();
    name_buf[..name_bytes.len()].copy_from_slice(name_bytes);
    let name_len = name_bytes.len() as u8;

    match storage::delete_file(sd, name) {
        Ok(()) => {
            send_and_close(socket, HTTP_200_TEXT, b"OK").await;
            ServerEvent::Deleted {
                name: name_buf,
                name_len,
            }
        }
        Err(e) => {
            info!("upload: delete failed for '{}': {}", name, e);
            send_and_close(socket, HTTP_500_TEXT, b"delete failed").await;
            ServerEvent::DeleteFailed
        }
    }
}

async fn handle_upload(
    socket: &mut TcpSocket<'_>,
    sd: &SdStorage,
    boundary: &[u8],
    content_len: usize,
    initial_body: &[u8],
) -> Result<([u8; 13], u8), &'static str> {
    if boundary.len() > MAX_BOUNDARY_LEN {
        return Err("boundary too long");
    }
    if content_len == 0 || content_len > MAX_UPLOAD_BODY_BYTES || initial_body.len() > content_len {
        return Err("upload body too large");
    }

    let em_len = 4 + boundary.len();
    let mut end_marker_buf = [0u8; MAX_BOUNDARY_LEN + 4];
    end_marker_buf[0] = b'\r';
    end_marker_buf[1] = b'\n';
    end_marker_buf[2] = b'-';
    end_marker_buf[3] = b'-';
    end_marker_buf[4..em_len].copy_from_slice(boundary);
    let end_marker = &end_marker_buf[..em_len];

    let mut work = [0u8; WORK_BUF_SIZE];
    let init_len = initial_body.len().min(work.len());
    work[..init_len].copy_from_slice(&initial_body[..init_len]);
    let mut filled = init_len;

    let (file_name_buf, file_name_len) = loop {
        if let Some(pos) = find_subsequence(&work[..filled], b"\r\n\r\n") {
            let part_headers = &work[..pos];

            let raw_name = extract_filename(part_headers).ok_or("no filename in upload")?;
            let (name_buf, name_len) = sanitize_83(raw_name);
            if name_len == 0 {
                return Err("invalid filename");
            }

            // warn if sanitisation changed the name, two different
            // original names can map to the same 8.3 name, causing
            // the second upload to silently overwrite the first.
            if raw_name != &name_buf[..name_len as usize] {
                log::warn!(
                    "upload: sanitised '{}' -> '{}' (may overwrite existing file)",
                    core::str::from_utf8(raw_name).unwrap_or("?"),
                    core::str::from_utf8(&name_buf[..name_len as usize]).unwrap_or("?"),
                );
            }

            let file_start = pos + 4;
            work.copy_within(file_start..filled, 0);
            filled -= file_start;

            break (name_buf, name_len);
        }

        if filled >= work.len() {
            return Err("part headers too large");
        }

        let n = socket
            .read(&mut work[filled..])
            .await
            .map_err(|_| "read error")?;
        if n == 0 {
            return Err("connection closed during headers");
        }
        filled += n;
    };

    let name_str = core::str::from_utf8(&file_name_buf[..file_name_len as usize])
        .map_err(|_| "filename encoding error")?;

    if matches!(name_str, TEMP_UPLOAD_NAME | BACKUP_UPLOAD_NAME) {
        return Err("reserved filename");
    }
    if storage::file_size(sd, BACKUP_UPLOAD_NAME).is_ok() {
        return Err("previous upload rollback pending");
    }

    info!("upload: receiving file '{}'", name_str);

    let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
    storage::write_file(sd, TEMP_UPLOAD_NAME, &[]).map_err(|_| "write failed")?;

    // holdback last end_marker.len() bytes to detect boundary spanning two reads

    let mut total_written: u32 = 0;
    let mut total_received = initial_body.len();

    loop {
        if let Some(pos) = find_subsequence(&work[..filled], end_marker) {
            if pos > 0 {
                if (total_written as usize).saturating_add(pos) > MAX_UPLOAD_BYTES {
                    let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
                    return Err("file too large");
                }
                storage::append_root_file(sd, TEMP_UPLOAD_NAME, &work[..pos]).map_err(|_| {
                    let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
                    "write failed"
                })?;
                total_written += pos as u32;
            }
            finalize_upload(sd, TEMP_UPLOAD_NAME, name_str)?;
            info!("upload: complete, {} bytes written", total_written);
            return Ok((file_name_buf, file_name_len));
        }

        if filled > end_marker.len() {
            let safe = filled - end_marker.len();
            if (total_written as usize).saturating_add(safe) > MAX_UPLOAD_BYTES {
                let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
                return Err("file too large");
            }
            storage::append_root_file(sd, TEMP_UPLOAD_NAME, &work[..safe]).map_err(|_| {
                let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
                "write failed"
            })?;
            total_written += safe as u32;

            work.copy_within(safe..filled, 0);
            filled = end_marker.len();
        }

        if total_received >= content_len {
            let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
            return Err("upload incomplete");
        }
        let room = work.len() - filled;
        let remaining = content_len - total_received;
        let read_len = room.min(remaining);
        let n = socket
            .read(&mut work[filled..filled + read_len])
            .await
            .map_err(|_| {
                let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
                "read error during upload"
            })?;
        if n == 0 {
            let _ = storage::delete_file(sd, TEMP_UPLOAD_NAME);
            return Err("upload incomplete");
        }
        filled += n;
        total_received += n;
    }
}

fn finalize_upload(sd: &SdStorage, temp_name: &str, final_name: &str) -> Result<(), &'static str> {
    let had_existing = storage::file_size(sd, final_name).is_ok();

    if had_existing {
        if storage::file_size(sd, BACKUP_UPLOAD_NAME).is_ok() {
            let _ = storage::delete_file(sd, temp_name);
            return Err("previous upload rollback pending");
        }
        if let Err(e) = copy_root_file(sd, final_name, BACKUP_UPLOAD_NAME) {
            let _ = storage::delete_file(sd, temp_name);
            return Err(e);
        }
    }

    if let Err(e) = copy_root_file(sd, temp_name, final_name) {
        let _ = storage::delete_file(sd, temp_name);
        if had_existing {
            if restore_root_file(sd, BACKUP_UPLOAD_NAME, final_name).is_ok() {
                let _ = storage::delete_file(sd, BACKUP_UPLOAD_NAME);
            } else {
                log::error!(
                    "upload: rollback failed; preserving {} for manual recovery",
                    BACKUP_UPLOAD_NAME
                );
                return Err("rollback failed");
            }
        }
        return Err(e);
    }

    let _ = storage::delete_file(sd, temp_name);
    if had_existing {
        let _ = storage::delete_file(sd, BACKUP_UPLOAD_NAME);
    }
    Ok(())
}

fn copy_root_file(sd: &SdStorage, src_name: &str, dst_name: &str) -> Result<(), &'static str> {
    storage::write_file(sd, dst_name, &[]).map_err(|_| "write failed")?;

    let size = match storage::file_size(sd, src_name) {
        Ok(size) => size,
        Err(_) => {
            let _ = storage::delete_file(sd, dst_name);
            return Err("read failed");
        }
    };
    let mut offset = 0u32;
    let mut buf = [0u8; 1024];
    while offset < size {
        let want = (size - offset).min(buf.len() as u32) as usize;
        let n = match storage::read_file_chunk(sd, src_name, offset, &mut buf[..want]) {
            Ok(n) => n,
            Err(_) => {
                let _ = storage::delete_file(sd, dst_name);
                return Err("read failed");
            }
        };
        if n == 0 {
            let _ = storage::delete_file(sd, dst_name);
            return Err("read failed");
        }
        if storage::append_root_file(sd, dst_name, &buf[..n]).is_err() {
            let _ = storage::delete_file(sd, dst_name);
            return Err("write failed");
        }
        offset += n as u32;
    }

    Ok(())
}

fn restore_root_file(
    sd: &SdStorage,
    backup_name: &str,
    final_name: &str,
) -> Result<(), &'static str> {
    let _ = storage::delete_file(sd, final_name);
    copy_root_file(sd, backup_name, final_name)
}

fn extract_path(line: &[u8]) -> &[u8] {
    let start = match line.iter().position(|&b| b == b' ') {
        Some(p) => p + 1,
        None => return b"/",
    };

    let rest = &line[start..];
    let end = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());

    let path = &rest[..end];
    let qmark = path.iter().position(|&b| b == b'?').unwrap_or(path.len());
    &path[..qmark]
}

fn find_boundary(headers: &[u8]) -> Option<&[u8]> {
    let marker = b"boundary=";
    let pos = headers
        .windows(marker.len())
        .position(|w| w.eq_ignore_ascii_case(marker))?;
    let start = pos + marker.len();
    let rest = &headers[start..];

    if rest.is_empty() {
        return None;
    }

    if rest[0] == b'"' {
        let inner = &rest[1..];
        let end = inner.iter().position(|&b| b == b'"')?;
        if end == 0 {
            return None;
        }
        Some(&inner[..end])
    } else {
        let end = rest
            .iter()
            .position(|&b| b == b'\r' || b == b'\n' || b == b';' || b == b' ')
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        Some(&rest[..end])
    }
}

fn extract_filename(headers: &[u8]) -> Option<&[u8]> {
    let marker = b"filename=\"";
    let pos = headers
        .windows(marker.len())
        .position(|w| w.eq_ignore_ascii_case(marker))?;
    let start = pos + marker.len();
    let rest = &headers[start..];
    let end = rest.iter().position(|&b| b == b'"')?;
    if end == 0 {
        return None;
    }
    Some(&rest[..end])
}

fn sanitize_83(raw: &[u8]) -> ([u8; 13], u8) {
    let name = match raw.iter().rposition(|&b| b == b'/' || b == b'\\') {
        Some(p) => &raw[p + 1..],
        None => raw,
    };

    let (base_src, ext_src) = match name.iter().rposition(|&b| b == b'.') {
        Some(dot) => (&name[..dot], &name[dot + 1..]),
        None => (name, &[] as &[u8]),
    };

    let mut out = [0u8; 13];
    let mut pos: usize = 0;

    for &b in base_src.iter() {
        if pos >= 8 {
            break;
        }
        if is_valid_83_char(b) {
            out[pos] = b.to_ascii_uppercase();
            pos += 1;
        }
    }

    if pos == 0 {
        out[..6].copy_from_slice(b"UPLOAD");
        pos = 6;
    }

    if !ext_src.is_empty() {
        out[pos] = b'.';
        pos += 1;
        let ext_start = pos;
        for &b in ext_src.iter() {
            if pos - ext_start >= 3 {
                break;
            }
            if is_valid_83_char(b) {
                out[pos] = b.to_ascii_uppercase();
                pos += 1;
            }
        }

        if pos == ext_start {
            pos -= 1;
        }
    }

    (out, pos as u8)
}

fn is_valid_83_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'~' | b'!' | b'#' | b'$' | b'&')
}

fn extract_content_length(headers: &[u8]) -> Option<usize> {
    let marker = b"content-length:";
    let pos = headers
        .windows(marker.len())
        .position(|w| w.eq_ignore_ascii_case(marker))?;
    let start = pos + marker.len();
    let rest = &headers[start..];

    let trimmed = rest.iter().position(|&b| b != b' ' && b != b'\t')?;
    let rest = &rest[trimmed..];
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(rest.len());
    let mut value_end = end;
    while value_end > 0 && matches!(rest[value_end - 1], b' ' | b'\t') {
        value_end -= 1;
    }
    let digits = &rest[..value_end];
    if digits.is_empty() {
        return None;
    }
    let mut val: usize = 0;
    for &b in digits {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as usize)?;
    }
    Some(val)
}

async fn close_socket(socket: &mut TcpSocket<'_>) {
    Timer::after(Duration::from_millis(SOCKET_CLOSE_DELAY_MS)).await;
    socket.close();
    Timer::after(Duration::from_millis(SOCKET_CLOSE_DELAY_MS)).await;
    socket.abort();
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn request_authorized(headers: &[u8], expected: u32) -> bool {
    const HEADER: &[u8] = b"x-pulp-token:";
    let Some(pos) = headers
        .windows(HEADER.len())
        .enumerate()
        .find_map(|(index, window)| {
            (window.eq_ignore_ascii_case(HEADER) && (index == 0 || headers[index - 1] == b'\n'))
                .then_some(index)
        })
    else {
        return false;
    };

    let mut value = &headers[pos + HEADER.len()..];
    while value.first().is_some_and(|b| matches!(b, b' ' | b'\t')) {
        value = &value[1..];
    }
    let end = value
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(value.len());
    let value = &value[..end];
    if value.is_empty() || value.len() > 6 {
        return false;
    }

    let mut parsed = 0u32;
    for &byte in value {
        if !byte.is_ascii_digit() {
            return false;
        }
        let Some(next) = parsed
            .checked_mul(10)
            .and_then(|n| n.checked_add((byte - b'0') as u32))
        else {
            return false;
        };
        parsed = next;
    }
    parsed == expected
}

#[cfg(feature = "picco")]
pub(crate) async fn run_ntp_sync(
    epd: &mut Epd,
    strip: &mut StripBuffer,
    delay: &mut Delay,
    wifi: esp_hal::peripherals::WIFI<'static>,
    wifi_cfg: &WifiConfig,
    ui_font_size_idx: u8,
) -> UploadExit {
    let uf = fonts::UiFonts::for_size(ui_font_size_idx);
    let (heading, body) = (uf.heading, uf.body);
    let ssid = wifi_cfg.ssid();
    let password = wifi_cfg.password();
    if ssid.is_empty() {
        return UploadExit::Back;
    }

    let mut msg = [0u8; 64];
    let n = stack_fmt(&mut msg, |w| {
        let _ = write!(w, "Syncing clock via '{}'...", ssid);
    });
    render_screen(
        epd,
        strip,
        delay,
        heading,
        body,
        &[core::str::from_utf8(&msg[..n]).unwrap_or("Syncing clock...")],
        Some("Press BACK to skip"),
        true,
    )
    .await;

    let Ok(radio) = esp_radio::init() else {
        info!("ntp: radio init failed");
        return UploadExit::Back;
    };
    let Ok((mut wifi_ctrl, interfaces)) = esp_radio::wifi::new(&radio, wifi, Config::default())
    else {
        info!("ntp: wifi init failed");
        return UploadExit::Back;
    };
    let client_cfg = ClientConfig::default()
        .with_ssid(String::from(ssid))
        .with_password(String::from(password));
    if wifi_ctrl
        .set_config(&ModeConfig::Client(client_cfg))
        .is_err()
        || wifi_ctrl.start_async().await.is_err()
    {
        info!("ntp: wifi start failed");
        return UploadExit::Back;
    }

    let connected = match select(
        embassy_time::with_timeout(Duration::from_secs(15), wifi_ctrl.connect_async()),
        drain_until_back(),
    )
    .await
    {
        Either::First(Ok(Ok(()))) => true,
        Either::Second(exit) => {
            let _ = wifi_ctrl.stop_async().await;
            return exit;
        }
        _ => false,
    };

    if connected {
        let net_config = embassy_net::Config::dhcpv4(Default::default());
        let seed = {
            let rng = esp_hal::rng::Rng::new();
            (rng.random() as u64) << 32 | rng.random() as u64
        };
        let mut resources = embassy_net::StackResources::<4>::new();
        let (stack, mut runner) =
            embassy_net::new(interfaces.sta, net_config, &mut resources, seed);

        let got_ip = match select(
            runner.run(),
            select(
                embassy_time::with_timeout(Duration::from_secs(10), stack.wait_config_up()),
                drain_until_back(),
            ),
        )
        .await
        {
            Either::Second(Either::First(Ok(()))) => true,
            Either::Second(Either::Second(exit)) => {
                let _ = wifi_ctrl.stop_async().await;
                return exit;
            }
            _ => false,
        };

        if got_ip {
            let _ = select(runner.run(), sync_ntp(stack)).await;
        }
    }

    let _ = wifi_ctrl.stop_async().await;
    UploadExit::Back
}

#[cfg(feature = "picco")]
async fn sync_ntp(stack: embassy_net::Stack<'_>) -> bool {
    const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
    const SERVERS: [[u8; 4]; 2] = [[162, 159, 200, 1], [216, 239, 35, 0]];

    let mut rx_meta = [PacketMetadata::EMPTY; 2];
    let mut rx_buf = [0u8; 64];
    let mut tx_meta = [PacketMetadata::EMPTY; 2];
    let mut tx_buf = [0u8; 64];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx_buf, &mut tx_meta, &mut tx_buf);
    if socket.bind(0).is_err() {
        return false;
    }

    let mut req = [0u8; 48];
    req[0] = 0x23; // LI=0, VN=4, Mode=3 (client)
    let mut resp = [0u8; 48];

    for ip in SERVERS {
        let dest = embassy_net::IpEndpoint::new(
            embassy_net::IpAddress::v4(ip[0], ip[1], ip[2], ip[3]),
            123,
        );
        if socket.send_to(&req, dest).await.is_err() {
            continue;
        }
        if let Ok(Ok((n, _))) =
            embassy_time::with_timeout(Duration::from_secs(2), socket.recv_from(&mut resp)).await
            && n >= 48
        {
            let ntp_secs = u32::from_be_bytes([resp[40], resp[41], resp[42], resp[43]]) as u64;
            if ntp_secs > NTP_EPOCH_OFFSET {
                let utc = crate::drivers::rtc_clock::unix_to_utc(ntp_secs - NTP_EPOCH_OFFSET);
                info!(
                    "ntp: synced {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                    utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
                );
                tasks::SET_CLOCK_UTC.signal(utc);
                return true;
            }
        }
    }
    info!("ntp: sync timed out");
    false
}

async fn mdns_respond_once(stack: embassy_net::Stack<'_>, ip_octets: [u8; 4]) {
    let mut rx_meta = [PacketMetadata::EMPTY; 2];
    let mut rx_buf = [0u8; 512];
    let mut tx_meta = [PacketMetadata::EMPTY; 2];
    let mut tx_buf = [0u8; 512];

    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx_buf, &mut tx_meta, &mut tx_buf);

    if socket.bind(MDNS_PORT).is_err() {
        Timer::after(Duration::from_millis(MDNS_BIND_RETRY_MS)).await;
        return;
    }

    let mut pkt = [0u8; 256];
    let (n, _remote) = match socket.recv_from(&mut pkt).await {
        Ok(r) => r,
        Err(_) => return,
    };

    if !is_mdns_query_for_pulp(&pkt[..n]) {
        return;
    }

    info!("upload: mDNS query for pulp.local -- responding");

    let mut resp = [0u8; MDNS_RESPONSE_LEN];
    let len = build_mdns_response(&mut resp, ip_octets);

    let mdns_dest = embassy_net::IpEndpoint::new(
        embassy_net::IpAddress::Ipv4(embassy_net::Ipv4Address::new(224, 0, 0, 251)),
        MDNS_PORT,
    );
    let _ = socket.send_to(&resp[..len], mdns_dest).await;
}

fn is_mdns_query_for_pulp(pkt: &[u8]) -> bool {
    if pkt.len() < 28 {
        return false;
    }

    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if flags & 0x8000 != 0 {
        return false;
    }

    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    if qdcount < 1 {
        return false;
    }

    let qname = &pkt[12..24];
    if qname[0] != 4 || qname[5] != 5 || qname[11] != 0 {
        return false;
    }
    if !qname[1..5].eq_ignore_ascii_case(b"pulp") {
        return false;
    }
    if !qname[6..11].eq_ignore_ascii_case(b"local") {
        return false;
    }

    let qtype = u16::from_be_bytes([pkt[24], pkt[25]]);
    let qclass = u16::from_be_bytes([pkt[26], pkt[27]]) & 0x7FFF;

    (qtype == 1 || qtype == 255) && qclass == 1
}

fn build_mdns_response(buf: &mut [u8], ip: [u8; 4]) -> usize {
    let r = &mut buf[..MDNS_RESPONSE_LEN];

    r[0..2].copy_from_slice(&[0x00, 0x00]);
    r[2..4].copy_from_slice(&[0x84, 0x00]);
    r[4..6].copy_from_slice(&[0x00, 0x00]);
    r[6..8].copy_from_slice(&[0x00, 0x01]);
    r[8..10].copy_from_slice(&[0x00, 0x00]);
    r[10..12].copy_from_slice(&[0x00, 0x00]);

    r[12..24].copy_from_slice(&HOSTNAME_WIRE);
    r[24..26].copy_from_slice(&[0x00, 0x01]);
    r[26..28].copy_from_slice(&[0x80, 0x01]);
    r[28..32].copy_from_slice(&[0x00, 0x00, 0x00, 0x78]);
    r[32..34].copy_from_slice(&[0x00, 0x04]);
    r[34..38].copy_from_slice(&ip);

    MDNS_RESPONSE_LEN
}

async fn drain_until_back() -> UploadExit {
    let mapper = ButtonMapper::new();
    loop {
        let hw = tasks::next_input().await;
        if hw.requests_sleep() {
            return UploadExit::Sleep;
        }
        #[cfg(feature = "picco")]
        if let crate::drivers::input::Event::Touch(touch) = hw {
            if crate::drivers::touch::goes_home(touch) {
                return UploadExit::Home;
            }
            if let crate::drivers::touch::TouchEvent::Tap { x, y } = touch
                && crate::apps::widgets::touch_layout::contains(
                    crate::apps::widgets::touch_layout::BACK,
                    x,
                    y,
                )
            {
                return UploadExit::Back;
            }
        }
        let ev = mapper.map_event(hw);
        if matches!(
            ev,
            Some(ActionEvent::Press(Action::Back) | ActionEvent::LongPress(Action::Back))
        ) {
            return UploadExit::Back;
        }
    }
}

async fn render_screen(
    epd: &mut Epd,
    strip: &mut StripBuffer,
    delay: &mut Delay,
    heading: &'static BitmapFont,
    body: &'static BitmapFont,
    lines: &[&str],
    footer: Option<&str>,
    #[cfg(feature = "x4")] bumps: &ButtonFeedback,
    full_refresh: bool,
) {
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

    let draw = |s: &mut StripBuffer| {
        #[cfg(feature = "x4")]
        BitmapLabel::new(heading_region, "Upload", heading)
            .alignment(Alignment::CenterLeft)
            .draw(s)
            .unwrap();
        #[cfg(feature = "picco")]
        crate::apps::widgets::touch_ui::header_with_font(s, "Upload", "", true, heading);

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

        if let Some(_text) = footer {
            #[cfg(feature = "x4")]
            let text = _text;
            #[cfg(feature = "picco")]
            let text = "< Back to exit";
            BitmapLabel::new(footer_region, text, body)
                .alignment(Alignment::Center)
                .draw(s)
                .unwrap();
        }

        #[cfg(feature = "x4")]
        bumps.draw(s);
    };

    let ok = if full_refresh {
        epd.full_refresh_async(strip, delay, &draw).await
    } else {
        epd.partial_refresh_async(strip, delay, 0, 0, SCREEN_W, SCREEN_H, &draw)
            .await
    };

    if !ok {
        log::error!("upload: display refresh timed out, recovering");
        epd.recover(delay);
        let _ = epd.full_refresh_async(strip, delay, &draw).await;
    }
}
