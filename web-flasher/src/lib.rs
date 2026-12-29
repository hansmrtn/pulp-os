//! Pure-Rust WebAssembly WebSerial flasher and X4 USB file transfer for pulp-os.

pub mod protocol;
pub mod usb_files;

#[cfg(target_arch = "wasm32")]
mod web {
    use crate::protocol::{
        self, CHIP_DETECT_MAGIC_REG, OP_FLASH_DEFL_BEGIN, OP_FLASH_DEFL_DATA, OP_FLASH_DEFL_END,
        OP_READ_REG, OP_SPI_ATTACH, OP_SPI_SET_PARAMS, OP_SYNC, OP_WRITE_REG, ROM_DEFL_BLOCK_SIZE,
        RomResponse, SlipDecoder, TargetBoard, WDT_WKEY,
    };
    use crate::usb_files::{
        self, CHUNK_SIZE, FrameDecoder, OP_DELETE, OP_ERR, OP_LIST, OP_OK, OP_PING, OP_PUT_BEGIN,
        OP_PUT_CHUNK, OP_PUT_END,
    };
    use js_sys::{Array, ArrayBuffer, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        ReadableStream, ReadableStreamDefaultReader, WritableStream, WritableStreamDefaultWriter,
    };

    fn js_err(msg: impl Into<String>) -> JsValue {
        JsValue::from_str(&msg.into())
    }

    async fn sleep_ms(ms: i32) {
        let p = Promise::new(&mut |resolve, _| {
            let win = web_sys::window().unwrap();
            let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        });
        let _ = JsFuture::from(p).await;
    }

    fn set_prop(obj: &Object, key: &str, val: JsValue) {
        let _ = Reflect::set(obj, &JsValue::from_str(key), &val);
    }

    async fn call_promise(obj: &JsValue, method: &str, args: &Array) -> Result<JsValue, JsValue> {
        let f = Reflect::get(obj, &JsValue::from_str(method))?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| js_err(format!("missing method {method}")))?;
        let ret = f.apply(obj, args)?;
        JsFuture::from(Promise::from(ret)).await
    }

    struct SerialConn {
        port: JsValue,
        reader: ReadableStreamDefaultReader,
        writer: WritableStreamDefaultWriter,
        /// Keeps at most one in-flight `reader.read()` promise so timeouts
        /// never abandon a read that would swallow the next response bytes.
        in_flight_read: Option<Promise>,
        buf: Vec<u8>,
        buf_pos: usize,
    }

    impl SerialConn {
        async fn open() -> Result<Self, JsValue> {
            let win = web_sys::window().ok_or_else(|| js_err("no window"))?;
            let nav = win.navigator();
            let serial = Reflect::get(&nav, &JsValue::from_str("serial"))?;
            if serial.is_undefined() || serial.is_null() {
                return Err(js_err(
                    "WebSerial requires Chrome, Edge, Brave, or Arc.",
                ));
            }
            let filters = Array::new();
            for vid in [0x303Au32, 0x10C4, 0x1A86, 0x0403] {
                let f = Object::new();
                set_prop(&f, "usbVendorId", JsValue::from_f64(vid as f64));
                filters.push(&f);
            }
            let req_opts = Object::new();
            set_prop(&req_opts, "filters", filters.into());
            let port = call_promise(&serial, "requestPort", &Array::of1(&req_opts)).await?;

            let open_opts = Object::new();
            set_prop(&open_opts, "baudRate", JsValue::from_f64(115_200.0));
            set_prop(&open_opts, "bufferSize", JsValue::from_f64(16_384.0));
            call_promise(&port, "open", &Array::of1(&open_opts)).await?;

            let readable: ReadableStream = Reflect::get(&port, &JsValue::from_str("readable"))?
                .dyn_into()
                .map_err(|_| js_err("port.readable unavailable"))?;
            let writable: WritableStream = Reflect::get(&port, &JsValue::from_str("writable"))?
                .dyn_into()
                .map_err(|_| js_err("port.writable unavailable"))?;

            let reader: ReadableStreamDefaultReader = readable
                .get_reader()
                .dyn_into()
                .map_err(|_| js_err("failed to lock reader"))?;
            let writer = writable.get_writer()?;

            Ok(Self {
                port,
                reader,
                writer,
                in_flight_read: None,
                buf: Vec::new(),
                buf_pos: 0,
            })
        }

        async fn set_signals(&self, dtr: bool, rts: bool) -> Result<(), JsValue> {
            let sig = Object::new();
            set_prop(&sig, "dataTerminalReady", JsValue::from_bool(dtr));
            set_prop(&sig, "requestToSend", JsValue::from_bool(rts));
            let _ = call_promise(&self.port, "setSignals", &Array::of1(&sig)).await;
            Ok(())
        }

        async fn set_dtr(&self, dtr: bool) -> Result<(), JsValue> {
            let sig = Object::new();
            set_prop(&sig, "dataTerminalReady", JsValue::from_bool(dtr));
            let _ = call_promise(&self.port, "setSignals", &Array::of1(&sig)).await;
            Ok(())
        }

        async fn set_rts(&self, rts: bool) -> Result<(), JsValue> {
            let sig = Object::new();
            set_prop(&sig, "requestToSend", JsValue::from_bool(rts));
            let _ = call_promise(&self.port, "setSignals", &Array::of1(&sig)).await;
            Ok(())
        }

        /// Espressif `UsbJtagSerialReset` sequence (matches `espflash` / `esptool`):
        /// transitions through `(DTR=1, RTS=1)` before `(DTR=0, RTS=1)` so the
        /// ESP32-C3 / ESP32-S3 USB-Serial-JTAG controller latches download mode.
        async fn reset_usb_jtag_bootloader(&mut self) -> Result<(), JsValue> {
            self.set_rts(false).await?;
            self.set_dtr(false).await?;
            sleep_ms(100).await;

            self.set_dtr(true).await?;
            self.set_rts(false).await?;
            sleep_ms(100).await;

            // Transition through (DTR=1, RTS=1) -> (DTR=0, RTS=1).
            self.set_rts(true).await?;
            self.set_dtr(false).await?;
            self.set_rts(true).await?;
            sleep_ms(100).await;

            self.set_dtr(false).await?;
            self.set_rts(false).await?;
            sleep_ms(120).await;
            self.drain_input(80).await;
            Ok(())
        }

        /// Classic UART-bridge reset fallback (CP2102/CH340 boards).
        async fn reset_classic_bootloader(&mut self) -> Result<(), JsValue> {
            self.set_signals(false, true).await?;
            sleep_ms(100).await;
            self.set_signals(true, false).await?;
            sleep_ms(50).await;
            self.set_signals(false, false).await?;
            sleep_ms(120).await;
            self.drain_input(80).await;
            Ok(())
        }

        async fn hard_reset(&self) -> Result<(), JsValue> {
            sleep_ms(50).await;
            self.set_dtr(false).await?;
            sleep_ms(50).await;
            self.set_rts(true).await?;
            self.set_dtr(false).await?;
            self.set_rts(true).await?;
            sleep_ms(100).await;
            self.set_rts(false).await?;
            Ok(())
        }

        async fn write_bytes(&self, data: &[u8]) -> Result<(), JsValue> {
            let arr = Uint8Array::from(data);
            JsFuture::from(self.writer.write_with_chunk(&arr)).await?;
            Ok(())
        }

        /// Read the next single byte before `deadline` (ms since epoch), reusing
        /// any still-pending `reader.read()` promise so bytes are never lost.
        async fn read_byte_until(&mut self, deadline: f64) -> Result<Option<u8>, JsValue> {
            loop {
                if self.buf_pos < self.buf.len() {
                    let b = self.buf[self.buf_pos];
                    self.buf_pos += 1;
                    return Ok(Some(b));
                }
                self.buf.clear();
                self.buf_pos = 0;

                let rem = (deadline - js_sys::Date::now()) as i32;
                if rem <= 0 {
                    return Ok(None);
                }

                let read_p = self
                    .in_flight_read
                    .get_or_insert_with(|| self.reader.read())
                    .clone();

                let timer_p = Promise::new(&mut |resolve, _| {
                    let win = web_sys::window().unwrap();
                    let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
                        &resolve,
                        rem.min(500),
                    );
                });

                let res = JsFuture::from(Promise::race(&Array::of2(&read_p, &timer_p))).await?;
                if res.is_undefined() {
                    // Timer won: keep `self.in_flight_read` alive for the next call!
                    continue;
                }

                self.in_flight_read = None;
                let done = Reflect::get(&res, &JsValue::from_str("done"))?
                    .as_bool()
                    .unwrap_or(false);
                if done {
                    return Err(js_err("serial port disconnected"));
                }
                let val = Reflect::get(&res, &JsValue::from_str("value"))?;
                if !val.is_undefined() && !val.is_null() {
                    let u8s = Uint8Array::new(&val);
                    self.buf = u8s.to_vec();
                    self.buf_pos = 0;
                }
            }
        }

        async fn drain_input(&mut self, ms: i32) {
            let deadline = js_sys::Date::now() + ms as f64;
            while matches!(self.read_byte_until(deadline).await, Ok(Some(_))) {}
        }

        async fn read_slip_frame(
            &mut self,
            decoder: &mut SlipDecoder,
            timeout_ms: i32,
        ) -> Result<Vec<u8>, JsValue> {
            let deadline = js_sys::Date::now() + timeout_ms as f64;
            while let Some(b) = self.read_byte_until(deadline).await? {
                if let Some(frame) = decoder.push(b) {
                    return Ok(frame);
                }
            }
            Err(js_err("timeout waiting for ROM response"))
        }

        async fn rom_command(
            &mut self,
            decoder: &mut SlipDecoder,
            expected_op: u8,
            packet: &[u8],
            timeout_ms: i32,
        ) -> Result<RomResponse, JsValue> {
            self.write_bytes(packet).await?;
            let deadline = js_sys::Date::now() + timeout_ms as f64;
            loop {
                let rem = (deadline - js_sys::Date::now()) as i32;
                if rem <= 0 {
                    return Err(js_err(format!("timeout on command 0x{expected_op:02x}")));
                }
                let frame = self.read_slip_frame(decoder, rem).await?;
                if let Ok(resp) = protocol::decode_response(&frame)
                    && resp.opcode == expected_op
                {
                    if resp.status != 0 {
                        return Err(js_err(format!(
                            "ROM error on 0x{expected_op:02x}: status={} err=0x{:02x}",
                            resp.status, resp.error
                        )));
                    }
                    return Ok(resp);
                }
            }
        }

        async fn rom_sync(&mut self, decoder: &mut SlipDecoder) -> Result<(), JsValue> {
            let pkt = protocol::cmd_sync();
            for attempt in 0..10 {
                if attempt == 0 {
                    self.reset_usb_jtag_bootloader().await?;
                } else if attempt == 5 {
                    self.reset_classic_bootloader().await?;
                }
                decoder.clear();
                if self.rom_command(decoder, OP_SYNC, &pkt, 300).await.is_ok() {
                    for _ in 0..8 {
                        if self.read_slip_frame(decoder, 35).await.is_err() {
                            break;
                        }
                    }
                    decoder.clear();
                    return Ok(());
                }
                sleep_ms(60).await;
            }
            Err(js_err(
                "could not sync with bootloader (check cable or exit USB Mode first)",
            ))
        }

        async fn close(mut self) {
            self.in_flight_read = None;
            let _ = JsFuture::from(self.reader.cancel()).await;
            self.reader.release_lock();
            self.writer.release_lock();
            let _ = call_promise(&self.port, "close", &Array::new()).await;
        }
    }

    async fn fetch_binary(url: &str) -> Result<Vec<u8>, JsValue> {
        let win = web_sys::window().ok_or_else(|| js_err("no window"))?;
        let resp_val = JsFuture::from(win.fetch_with_str(url)).await?;
        let resp: web_sys::Response = resp_val.dyn_into()?;
        if !resp.ok() {
            return Err(js_err(format!(
                "failed to download {url} (HTTP {})",
                resp.status()
            )));
        }
        let buf: ArrayBuffer = JsFuture::from(resp.array_buffer()?).await?.dyn_into()?;
        Ok(Uint8Array::new(&buf).to_vec())
    }

    #[wasm_bindgen]
    pub async fn flash_device(
        board: String,
        firmware_url: Option<String>,
        local_bytes: Option<Uint8Array>,
        on_log: js_sys::Function,
        on_progress: js_sys::Function,
    ) -> Result<(), JsValue> {
        let log = |msg: &str| {
            let _ = on_log.call1(&JsValue::NULL, &JsValue::from_str(msg));
        };
        let progress = |pct: f64| {
            let _ = on_progress.call1(&JsValue::NULL, &JsValue::from_f64(pct));
        };

        let target = match board.as_str() {
            "x4" => TargetBoard::X4,
            "picco" => TargetBoard::Picco,
            _ => return Err(js_err("unknown board")),
        };

        progress(0.0);
        let image = if let Some(bytes) = local_bytes {
            log(&format!("using local image ({} bytes)", bytes.length()));
            bytes.to_vec()
        } else if let Some(url) = firmware_url {
            log(&format!("downloading {url}..."));
            let data = fetch_binary(&url).await?;
            log(&format!("downloaded {} bytes", data.len()));
            data
        } else {
            return Err(js_err("no firmware selected"));
        };

        if image.len() < 4096 {
            return Err(js_err("firmware image looks too small"));
        }

        log("compressing image...");
        let compressed = protocol::compress_zlib(&image);
        log(&format!(
            "compressed {} -> {} bytes ({:.0}%)",
            image.len(),
            compressed.len(),
            (compressed.len() as f64 * 100.0) / image.len() as f64
        ));

        log("select the device serial port...");
        let mut conn = SerialConn::open().await?;
        let mut decoder = SlipDecoder::new();

        let flash_res: Result<(), JsValue> = async {
            log("syncing with ROM bootloader...");
            conn.rom_sync(&mut decoder).await?;
            log("synced");

            let magic = conn
                .rom_command(
                    &mut decoder,
                    OP_READ_REG,
                    &protocol::cmd_read_reg(CHIP_DETECT_MAGIC_REG),
                    1500,
                )
                .await?
                .value;
            let detected = protocol::identify_chip(magic);
            log(&format!(
                "detected {} (0x{magic:08x})",
                detected.map(TargetBoard::chip_name).unwrap_or("unknown")
            ));
            if detected != Some(target) {
                return Err(js_err(format!(
                    "chip mismatch: selected {} ({}) but connected chip is {}",
                    board,
                    target.chip_name(),
                    detected.map(TargetBoard::chip_name).unwrap_or("unknown")
                )));
            }

            let (wprotect, wconfig0) = target.wdt_regs();
            let _ = conn
                .rom_command(
                    &mut decoder,
                    OP_WRITE_REG,
                    &protocol::cmd_write_reg(wprotect, WDT_WKEY),
                    1000,
                )
                .await;
            let _ = conn
                .rom_command(
                    &mut decoder,
                    OP_WRITE_REG,
                    &protocol::cmd_write_reg(wconfig0, 0),
                    1000,
                )
                .await;
            let _ = conn
                .rom_command(
                    &mut decoder,
                    OP_WRITE_REG,
                    &protocol::cmd_write_reg(wprotect, 0),
                    1000,
                )
                .await;

            conn.rom_command(&mut decoder, OP_SPI_ATTACH, &protocol::cmd_spi_attach(), 2000)
                .await?;
            conn.rom_command(
                &mut decoder,
                OP_SPI_SET_PARAMS,
                &protocol::cmd_spi_set_params(target.flash_size_bytes()),
                2000,
            )
            .await?;

            let offset = target.flash_offset();
            log(&format!(
                "erasing & writing at 0x{offset:X} ({} bytes)...",
                image.len()
            ));
            let begin = protocol::cmd_flash_defl_begin(
                image.len() as u32,
                compressed.len(),
                ROM_DEFL_BLOCK_SIZE,
                offset,
            );
            conn.rom_command(&mut decoder, OP_FLASH_DEFL_BEGIN, &begin, 45_000)
                .await?;

            let total_chunks = compressed.len().div_ceil(ROM_DEFL_BLOCK_SIZE);
            for (seq, chunk) in compressed.chunks(ROM_DEFL_BLOCK_SIZE).enumerate() {
                let pkt = protocol::cmd_flash_defl_data(chunk, seq as u32);
                conn.rom_command(&mut decoder, OP_FLASH_DEFL_DATA, &pkt, 10_000)
                    .await?;
                if seq % 8 == 0 || seq + 1 == total_chunks {
                    let pct = ((seq + 1) as f64 * 100.0) / total_chunks as f64;
                    progress(pct);
                }
            }

            log("finalizing...");
            conn.rom_command(
                &mut decoder,
                OP_FLASH_DEFL_END,
                &protocol::cmd_flash_defl_end(false),
                10_000,
            )
            .await?;
            progress(100.0);

            log("resetting device...");
            conn.hard_reset().await?;
            log("done.");
            Ok(())
        }
        .await;

        conn.close().await;
        flash_res
    }

    /// Persistent WebSerial file-transfer session for XTEink X4 USB Mode.
    #[wasm_bindgen]
    pub struct X4UsbSession {
        conn: Option<SerialConn>,
        decoder: FrameDecoder,
        seq: u8,
    }

    #[wasm_bindgen]
    impl X4UsbSession {
        #[wasm_bindgen]
        pub async fn connect() -> Result<X4UsbSession, JsValue> {
            let mut conn = SerialConn::open().await?;
            // Do not toggle DTR/RTS here — toggling signals on ESP32-C3 USB-Serial-JTAG
            // can trigger a hardware reset.
            conn.drain_input(80).await;

            let mut session = X4UsbSession {
                conn: Some(conn),
                decoder: FrameDecoder::new(),
                seq: 0,
            };
            if let Err(e) = session.call(OP_PING, &[], 3000).await {
                session.disconnect().await;
                return Err(e);
            }
            Ok(session)
        }

        async fn call(
            &mut self,
            opcode: u8,
            payload: &[u8],
            timeout_ms: i32,
        ) -> Result<Vec<u8>, JsValue> {
            self.seq = self.seq.wrapping_add(1);
            let frame = usb_files::encode_frame(opcode, self.seq, payload);
            let conn = self
                .conn
                .as_mut()
                .ok_or_else(|| js_err("not connected"))?;

            for attempt in 0..3 {
                if attempt > 0 {
                    conn.drain_input(50).await;
                    self.decoder.clear();
                }
                conn.write_bytes(&frame).await?;
                let deadline = js_sys::Date::now() + timeout_ms as f64;
                while let Some(b) = conn.read_byte_until(deadline).await? {
                    if let Some(res) = self.decoder.push(b) {
                        match res {
                            Ok(f) if f.opcode == OP_OK => return Ok(f.payload),
                            Ok(f) if f.opcode == OP_ERR => {
                                let msg = String::from_utf8_lossy(&f.payload).into_owned();
                                return Err(js_err(msg));
                            }
                            _ => {}
                        }
                    }
                }
            }
            Err(js_err("no reply — open Settings → USB Mode on X4 first"))
        }

        #[wasm_bindgen]
        pub async fn list_files(&mut self) -> Result<Array, JsValue> {
            let resp = self.call(OP_LIST, &[], 5000).await?;
            let out = Array::new();
            for (name, size) in usb_files::parse_list_payload(&resp) {
                let obj = Object::new();
                set_prop(&obj, "name", JsValue::from_str(&name));
                set_prop(&obj, "size", JsValue::from_f64(size as f64));
                out.push(&obj);
            }
            Ok(out)
        }

        #[wasm_bindgen]
        pub async fn upload_file(
            &mut self,
            name: String,
            bytes: Uint8Array,
            on_progress: js_sys::Function,
        ) -> Result<String, JsValue> {
            let data = bytes.to_vec();
            let mut begin = Vec::with_capacity(4 + name.len());
            begin.extend_from_slice(&(data.len() as u32).to_le_bytes());
            begin.extend_from_slice(name.as_bytes());
            let saved = self.call(OP_PUT_BEGIN, &begin, 5000).await?;
            let saved_name = String::from_utf8_lossy(&saved).into_owned();

            let mut offset = 0usize;
            while offset < data.len() {
                let end = (offset + CHUNK_SIZE).min(data.len());
                let mut chunk = Vec::with_capacity(4 + (end - offset));
                chunk.extend_from_slice(&(offset as u32).to_le_bytes());
                chunk.extend_from_slice(&data[offset..end]);
                self.call(OP_PUT_CHUNK, &chunk, 8000).await?;
                offset = end;
                let pct = (offset as f64 * 100.0) / data.len().max(1) as f64;
                let _ = on_progress.call1(&JsValue::NULL, &JsValue::from_f64(pct));
            }

            self.call(OP_PUT_END, &[], 30_000).await?;
            Ok(saved_name)
        }

        #[wasm_bindgen]
        pub async fn delete_file(&mut self, name: String) -> Result<(), JsValue> {
            let _ = self.call(OP_DELETE, name.as_bytes(), 5000).await?;
            Ok(())
        }

        #[wasm_bindgen]
        pub async fn disconnect(&mut self) {
            if let Some(conn) = self.conn.take() {
                conn.close().await;
            }
        }
    }
}
