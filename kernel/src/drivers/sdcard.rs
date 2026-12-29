// sd card over SPI: sync SdCard + sync VolumeManager
//
// SPI bus is blocking DMA, so embedded-sdmmc's synchronous VolumeManager
// drives all FAT I/O directly with zero async future stack overhead.

use embedded_hal::delay::DelayNs;
use embedded_sdmmc::{
    RawDirectory, RawVolume, SdCard, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use log::info;

use crate::board::SdSpiDevice;

pub(crate) struct NullTimeSource;

impl TimeSource for NullTimeSource {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp {
            year_since_1970: 0,
            zero_indexed_month: 0,
            zero_indexed_day: 0,
            hours: 0,
            minutes: 0,
            seconds: 0,
        }
    }
}

pub type SyncSdCard = SdCard<SdSpiDevice, esp_hal::delay::Delay>;
pub(crate) type VolMgr = VolumeManager<SyncSdCard, NullTimeSource, 4, 4, 1>;

pub(crate) struct SdStorageInner {
    pub(crate) mgr: VolMgr,
    pub(crate) vol: RawVolume,
    pub(crate) root: RawDirectory,
}

// Holds a persistently-mounted VolumeManager with volume 0 and root directory
// kept open for the device lifetime. VolumeManager uses interior mutability so
// all storage functions take &SdStorage directly.
pub struct SdStorage {
    inner: Option<SdStorageInner>,
}

impl SdStorage {
    pub fn empty() -> Self {
        Self { inner: None }
    }

    // init SD card at 400 kHz (SD spec init frequency) before other SPI traffic
    pub fn init_card(spi_device: SdSpiDevice) -> Option<SyncSdCard> {
        let sd = SdCard::new(spi_device, esp_hal::delay::Delay::new());

        for attempt in 1..=5 {
            match sd.num_bytes() {
                Ok(size) => {
                    info!("SD card: initialised (attempt {})", attempt);
                    info!("SD card: {} bytes ({} MB)", size, size / 1024 / 1024);
                    return Some(sd);
                }
                Err(e) => {
                    info!("SD card: init attempt {} failed: {:?}", attempt, e);
                    sd.mark_card_uninit();
                    esp_hal::delay::Delay::new().delay_ms(50);
                }
            }
        }

        info!("SD card: all init attempts failed");
        None
    }

    // mount FAT filesystem on an already-initialised SD card
    pub fn mount(sd: SyncSdCard) -> Self {
        let mgr = VolumeManager::new(sd, NullTimeSource);

        let vol = match mgr.open_raw_volume(VolumeIdx(0)) {
            Ok(v) => v,
            Err(e) => {
                info!("SD card: open volume failed: {}", e);
                return Self { inner: None };
            }
        };

        let root = match mgr.open_root_dir(vol) {
            Ok(d) => d,
            Err(e) => {
                info!("SD card: open root dir failed: {}", e);
                let _ = mgr.close_volume(vol);
                return Self { inner: None };
            }
        };

        info!("SD card: filesystem mounted");
        Self {
            inner: Some(SdStorageInner { mgr, vol, root }),
        }
    }

    #[inline]
    pub fn probe_ok(&self) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };

        // Read the root directory on each health check so card removal, bus
        // faults, and a wedged volume manager become visible to the scheduler.
        matches!(
            inner
                .mgr
                .find_directory_entry(inner.root, crate::drivers::storage::PULP_DIR),
            Ok(_) | Err(embedded_sdmmc::Error::NotFound)
        )
    }

    #[inline]
    pub(crate) fn inner(&self) -> Option<&SdStorageInner> {
        self.inner.as_ref()
    }

    // flush pending writes and close fat handles; best-effort before halt.
    // after this call no further sd i/o is possible until mcu reset
    pub fn flush_and_close(&self) {
        if let Some(ref inner) = self.inner {
            let _ = inner.mgr.close_dir(inner.root);
            let _ = inner.mgr.close_volume(inner.vol);
        }
    }
}
