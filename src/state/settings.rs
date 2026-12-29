pub const SETTINGS_FILE: &str = "SETTINGS.TXT";

pub const DEFAULT_SLEEP_TIMEOUT: u16 = 10;
pub const MAX_SLEEP_TIMEOUT: u16 = 120;
pub const SLEEP_TIMEOUT_STEP: u16 = 5;

pub const DEFAULT_GHOST_CLEAR: u8 = 10;
pub const MIN_GHOST_CLEAR: u8 = 5;
pub const MAX_GHOST_CLEAR: u8 = 100;
pub const GHOST_CLEAR_STEP: u8 = 5;

pub const DEFAULT_FONT_SIZE_IDX: u8 = 2;

pub const NUM_READING_THEMES: u8 = 4;
pub const DEFAULT_READING_THEME: u8 = 1;

use crate::kernel::KernelHandle;

#[cfg(feature = "x4")]
const SETTINGS_BUFFER_SIZE: usize = 512;
#[cfg(feature = "picco")]
const SETTINGS_BUFFER_SIZE: usize = 768;

#[derive(Clone, Copy)]
pub struct ReadingTheme {
    pub name: &'static str,
    pub margin_h: u16,
    pub margin_v: u16,
    pub line_spacing_pct: u16,
}

pub const READING_THEMES: [ReadingTheme; NUM_READING_THEMES as usize] = [
    ReadingTheme {
        name: "Compact",
        margin_h: 8,
        margin_v: 0,
        line_spacing_pct: 100,
    },
    ReadingTheme {
        name: "Default",
        margin_h: 16,
        margin_v: 4,
        line_spacing_pct: 120,
    },
    ReadingTheme {
        name: "Relaxed",
        margin_h: 24,
        margin_v: 8,
        line_spacing_pct: 140,
    },
    ReadingTheme {
        name: "Spacious",
        margin_h: 40,
        margin_v: 12,
        line_spacing_pct: 160,
    },
];

pub fn reading_theme(idx: u8) -> &'static ReadingTheme {
    let i = (idx as usize).min(READING_THEMES.len() - 1);
    &READING_THEMES[i]
}

#[derive(Clone, Copy)]
pub struct SystemSettings {
    pub sleep_timeout: u16,
    pub ghost_clear_every: u8,
    pub book_font_size_idx: u8,
    pub ui_font_size_idx: u8,
    pub reading_theme: u8,
    pub swap_buttons: bool,
    pub inverted: bool,
    #[cfg(feature = "picco")]
    pub brightness: u8,
    #[cfg(feature = "picco")]
    pub warmth: u8,
    #[cfg(feature = "picco")]
    pub anti_alias: bool,
    #[cfg(feature = "picco")]
    pub switch_invert: bool,
    #[cfg(feature = "picco")]
    pub tz_offset: i8,
}

impl Default for SystemSettings {
    fn default() -> Self {
        Self::defaults()
    }
}

impl SystemSettings {
    pub const fn defaults() -> Self {
        Self {
            sleep_timeout: DEFAULT_SLEEP_TIMEOUT,
            ghost_clear_every: DEFAULT_GHOST_CLEAR,
            book_font_size_idx: DEFAULT_FONT_SIZE_IDX,
            ui_font_size_idx: DEFAULT_FONT_SIZE_IDX,
            reading_theme: DEFAULT_READING_THEME,
            swap_buttons: false,
            inverted: false,
            #[cfg(feature = "picco")]
            brightness: 50,
            #[cfg(feature = "picco")]
            warmth: 50,
            #[cfg(feature = "picco")]
            anti_alias: false,
            #[cfg(feature = "picco")]
            switch_invert: false,
            #[cfg(feature = "picco")]
            tz_offset: -8,
        }
    }

    pub fn sanitize(&mut self) {
        self.sanitize_with_max_font(Self::DEFAULT_MAX_FONT_IDX);
    }

    pub fn sanitize_with_max_font(&mut self, max_font: u8) {
        self.sleep_timeout = self.sleep_timeout.min(MAX_SLEEP_TIMEOUT);
        self.ghost_clear_every = self
            .ghost_clear_every
            .clamp(MIN_GHOST_CLEAR, MAX_GHOST_CLEAR);
        self.book_font_size_idx = self.book_font_size_idx.min(max_font);
        self.ui_font_size_idx = self.ui_font_size_idx.min(max_font);
        self.reading_theme = self.reading_theme.min(NUM_READING_THEMES - 1);
        #[cfg(feature = "picco")]
        {
            self.brightness = self.brightness.min(100);
            self.warmth = self.warmth.min(100);
            self.tz_offset = self.tz_offset.clamp(-12, 14);
        }
    }

    const DEFAULT_MAX_FONT_IDX: u8 = 4;
}

pub const WIFI_SSID_CAP: usize = 32;
pub const WIFI_PASS_CAP: usize = 63;

#[derive(Clone, Copy)]
pub struct WifiConfig {
    ssid: [u8; WIFI_SSID_CAP],
    ssid_len: u8,
    pass: [u8; WIFI_PASS_CAP],
    pass_len: u8,
}

impl WifiConfig {
    pub const fn empty() -> Self {
        Self {
            ssid: [0u8; WIFI_SSID_CAP],
            ssid_len: 0,
            pass: [0u8; WIFI_PASS_CAP],
            pass_len: 0,
        }
    }

    pub fn ssid(&self) -> &str {
        core::str::from_utf8(&self.ssid[..self.ssid_len as usize]).unwrap_or("")
    }

    pub fn password(&self) -> &str {
        core::str::from_utf8(&self.pass[..self.pass_len as usize]).unwrap_or("")
    }

    pub fn has_credentials(&self) -> bool {
        self.ssid_len > 0
    }

    pub fn set_ssid(&mut self, val: &[u8]) {
        let n = val.len().min(WIFI_SSID_CAP);
        self.ssid[..n].copy_from_slice(&val[..n]);
        self.ssid_len = n as u8;
    }

    pub fn set_pass(&mut self, val: &[u8]) {
        let n = val.len().min(WIFI_PASS_CAP);
        self.pass[..n].copy_from_slice(&val[..n]);
        self.pass_len = n as u8;
    }
}

pub struct SettingsStore {
    settings: SystemSettings,
    wifi: WifiConfig,
    dirty: bool,
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsStore {
    pub const fn new() -> Self {
        Self {
            settings: SystemSettings::defaults(),
            wifi: WifiConfig::empty(),
            dirty: false,
        }
    }

    pub fn load(&mut self, k: &mut KernelHandle<'_>) {
        let mut buf = [0u8; SETTINGS_BUFFER_SIZE];

        self.settings = SystemSettings::defaults();
        self.wifi = WifiConfig::empty();

        match k.read_app_data_start(SETTINGS_FILE, &mut buf) {
            Ok((_size, n)) if n > 0 => {
                parse_settings_txt(&buf[..n], &mut self.settings, &mut self.wifi);
                self.settings.sanitize();
                log::info!("settings: loaded from {}", SETTINGS_FILE);
            }
            _ => {
                log::info!("settings: no file found, using defaults");
            }
        }
        self.dirty = false;
    }

    pub fn save_if_dirty(&mut self, k: &mut KernelHandle<'_>) -> bool {
        if !self.dirty {
            return true;
        }

        let mut buf = [0u8; SETTINGS_BUFFER_SIZE];
        let len = write_settings_txt(&self.settings, &self.wifi, &mut buf);
        match k.write_app_data(SETTINGS_FILE, &buf[..len]) {
            Ok(_) => {
                self.dirty = false;
                log::info!("settings: saved to {}", SETTINGS_FILE);
                true
            }
            Err(e) => {
                log::error!("settings: save failed: {}", e);
                false
            }
        }
    }

    pub fn system_settings(&self) -> &SystemSettings {
        &self.settings
    }

    pub fn system_settings_mut(&mut self) -> &mut SystemSettings {
        &mut self.settings
    }

    pub fn wifi_config(&self) -> &WifiConfig {
        &self.wifi
    }

    pub fn wifi_config_mut(&mut self) -> &mut WifiConfig {
        &mut self.wifi
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = s.len();
    while start < end && matches!(s[start], b' ' | b'\t' | b'\r') {
        start += 1;
    }
    while end > start && matches!(s[end - 1], b' ' | b'\t' | b'\r') {
        end -= 1;
    }
    &s[start..end]
}

fn parse_u16(s: &[u8]) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    let mut val: u16 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u16)?;
    }
    Some(val)
}

fn apply_setting(key: &[u8], val: &[u8], s: &mut SystemSettings, w: &mut WifiConfig) {
    match key {
        b"sleep_timeout" => {
            if let Some(v) = parse_u16(val) {
                s.sleep_timeout = v;
            }
        }
        b"ghost_clear" => {
            if let Some(v) = parse_u16(val) {
                s.ghost_clear_every = v as u8;
            }
        }
        b"book_font" => {
            if let Some(v) = parse_u16(val) {
                s.book_font_size_idx = v as u8;
            }
        }
        b"ui_font" => {
            if let Some(v) = parse_u16(val) {
                s.ui_font_size_idx = v as u8;
            }
        }
        b"reading_theme" => {
            if let Some(v) = parse_u16(val) {
                s.reading_theme = v as u8;
            }
        }
        b"swap_buttons" => {
            s.swap_buttons = val == b"1" || val == b"true";
        }
        b"inverted" => {
            s.inverted = val == b"1" || val == b"true";
        }
        #[cfg(feature = "picco")]
        b"anti_alias" => s.anti_alias = val == b"1" || val == b"true",
        #[cfg(feature = "picco")]
        b"switch_invert" => s.switch_invert = val == b"1" || val == b"true",
        #[cfg(feature = "picco")]
        b"tz_offset" => {
            if let Some(neg) = val.strip_prefix(b"-") {
                if let Some(v) = parse_u16(neg) {
                    s.tz_offset = (-(v as i16)).clamp(-12, 14) as i8;
                }
            } else if let Some(v) = parse_u16(val.strip_prefix(b"+").unwrap_or(val)) {
                s.tz_offset = (v as i16).clamp(-12, 14) as i8;
            }
        }
        #[cfg(feature = "picco")]
        b"brightness" => {
            if let Some(v) = parse_u16(val) {
                s.brightness = v.min(100) as u8;
            }
        }
        #[cfg(feature = "picco")]
        b"warmth" => {
            if let Some(v) = parse_u16(val) {
                s.warmth = v.min(100) as u8;
            }
        }
        b"wifi_ssid" => w.set_ssid(val),
        b"wifi_pass" => w.set_pass(val),
        _ => {}
    }
}

pub fn parse_settings_txt(data: &[u8], settings: &mut SystemSettings, wifi: &mut WifiConfig) {
    for line in data.split(|&b| b == b'\n') {
        let line = trim(line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if let Some(eq) = line.iter().position(|&b| b == b'=') {
            let key = trim(&line[..eq]);
            let val = trim(&line[eq + 1..]);
            apply_setting(key, val, settings, wifi);
        }
    }
}

struct TxtWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> TxtWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn put(&mut self, data: &[u8]) {
        let n = data.len().min(self.buf.len() - self.pos);
        self.buf[self.pos..self.pos + n].copy_from_slice(&data[..n]);
        self.pos += n;
    }

    fn put_u16(&mut self, val: u16) {
        if val == 0 {
            self.put(b"0");
            return;
        }
        let mut digits = [0u8; 5];
        let mut i = 5;
        let mut v = val;
        while v > 0 {
            i -= 1;
            digits[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        self.put(&digits[i..5]);
    }

    fn kv_num(&mut self, key: &[u8], val: u16) {
        self.put(key);
        self.put(b"=");
        self.put_u16(val);
        self.put(b"\n");
    }

    fn kv_str(&mut self, key: &[u8], val: &[u8]) {
        self.put(key);
        self.put(b"=");
        self.put(val);
        self.put(b"\n");
    }
}

pub fn write_settings_txt(s: &SystemSettings, w: &WifiConfig, buf: &mut [u8]) -> usize {
    let mut wr = TxtWriter::new(buf);
    wr.put(b"# pulp-os settings\n");
    wr.put(b"# lines starting with # are ignored\n\n");

    wr.put(b"# power settings\n");
    wr.kv_num(b"sleep_timeout", s.sleep_timeout);
    wr.kv_num(b"ghost_clear", s.ghost_clear_every as u16);

    wr.put(b"\n# font settings\n");
    wr.kv_num(b"book_font", s.book_font_size_idx as u16);
    wr.kv_num(b"ui_font", s.ui_font_size_idx as u16);

    wr.put(b"\n# reading settings (0=Compact, 1=Default, 2=Relaxed, 3=Spacious)\n");
    wr.kv_num(b"reading_theme", s.reading_theme as u16);

    wr.put(b"\n# control settings\n");
    wr.kv_num(b"swap_buttons", if s.swap_buttons { 1 } else { 0 });
    wr.kv_num(b"inverted", u16::from(s.inverted));

    #[cfg(feature = "picco")]
    {
        wr.put(b"\n# frontlight (0-100)\n");
        wr.kv_num(b"brightness", s.brightness as u16);
        wr.kv_num(b"warmth", s.warmth as u16);
        wr.kv_num(b"anti_alias", u16::from(s.anti_alias));
        wr.kv_num(b"switch_invert", u16::from(s.switch_invert));
        wr.put(b"tz_offset=");
        if s.tz_offset < 0 {
            wr.put(b"-");
            wr.put_u16((-s.tz_offset) as u16);
        } else {
            wr.put_u16(s.tz_offset as u16);
        }
        wr.put(b"\n");
    }

    wr.put(b"\n# wifi credentials for upload mode\n");
    wr.kv_str(b"wifi_ssid", &w.ssid[..w.ssid_len as usize]);
    wr.kv_str(b"wifi_pass", &w.pass[..w.pass_len as usize]);
    wr.pos
}

#[cfg(all(test, feature = "picco"))]
mod tests {
    use super::*;

    #[test]
    fn light_settings_are_optional_and_clamped_without_wrapping() {
        let mut settings = SystemSettings::defaults();
        let mut wifi = WifiConfig::empty();
        parse_settings_txt(b"sleep_timeout=5\n", &mut settings, &mut wifi);
        assert_eq!((settings.brightness, settings.warmth), (50, 50));
        parse_settings_txt(b"brightness=256\nwarmth=65535\n", &mut settings, &mut wifi);
        assert_eq!((settings.brightness, settings.warmth), (100, 100));
        parse_settings_txt(b"brightness=0\nwarmth=invalid\n", &mut settings, &mut wifi);
        assert_eq!((settings.brightness, settings.warmth), (0, 100));
    }

    #[test]
    fn light_preferences_round_trip_without_truncating_wifi_credentials() {
        let mut settings = SystemSettings::defaults();
        settings.brightness = 0;
        settings.warmth = 73;
        settings.anti_alias = true;
        let mut wifi = WifiConfig::empty();
        wifi.set_ssid(&[b's'; WIFI_SSID_CAP]);
        wifi.set_pass(&[b'p'; WIFI_PASS_CAP]);
        let mut buf = [0; SETTINGS_BUFFER_SIZE];
        let len = write_settings_txt(&settings, &wifi, &mut buf);
        assert!(len < buf.len() && buf[len - 1] == b'\n');
        let mut restored = SystemSettings::defaults();
        let mut restored_wifi = WifiConfig::empty();
        parse_settings_txt(&buf[..len], &mut restored, &mut restored_wifi);
        assert_eq!((restored.brightness, restored.warmth), (0, 73));
        assert!(restored.anti_alias);
        assert_eq!(restored_wifi.ssid(), wifi.ssid());
        assert_eq!(restored_wifi.password(), wifi.password());
    }

    #[test]
    fn antialias_defaults_off_and_can_be_disabled_again() {
        let mut settings = SystemSettings::defaults();
        let mut wifi = WifiConfig::empty();
        parse_settings_txt(b"sleep_timeout=5\n", &mut settings, &mut wifi);
        assert!(!settings.anti_alias);
        parse_settings_txt(b"anti_alias=true\n", &mut settings, &mut wifi);
        assert!(settings.anti_alias);
        parse_settings_txt(b"anti_alias=0\n", &mut settings, &mut wifi);
        assert!(!settings.anti_alias);
    }
}
