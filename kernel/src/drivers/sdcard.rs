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
                .find_directory_entry_lfn(inner.root, crate::drivers::storage::PULP_DIR),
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

    /// Unmount FAT cleanly and return the raw SD block device for exclusive
    /// block-level access (e.g. USB Mass Storage mode).
    pub fn take_card(&mut self) -> Option<SyncSdCard> {
        let inner = self.inner.take()?;
        let _ = inner.mgr.close_dir(inner.root);
        let _ = inner.mgr.close_volume(inner.vol);
        let (card, _ts) = inner.mgr.free();
        Some(card)
    }

    /// Remount FAT on a returned SD card after exclusive block-device use.
    pub fn remount_card(&mut self, card: SyncSdCard) -> bool {
        *self = Self::mount(card);
        self.inner.is_some()
    }
}

#[cfg(feature = "picco")]
pub struct SdBlockStore {
    card: SyncSdCard,
    scratch: alloc::boxed::Box<[embedded_sdmmc::Block; crate::drivers::usb_msc::CACHE_SECTORS]>,
}

#[cfg(feature = "picco")]
impl SdBlockStore {
    pub fn new(card: SyncSdCard) -> Self {
        Self {
            card,
            scratch: alloc::boxed::Box::new(core::array::from_fn(|_| embedded_sdmmc::Block::new())),
        }
    }

    pub fn into_card(self) -> SyncSdCard {
        self.card
    }
}

#[cfg(feature = "picco")]
impl crate::drivers::usb_msc::BlockStore for SdBlockStore {
    fn num_blocks(&mut self) -> Result<u32, crate::drivers::usb_msc::BlockError> {
        use embedded_sdmmc::BlockDevice;
        self.card
            .num_blocks()
            .map(|c| c.0)
            .map_err(|_| crate::drivers::usb_msc::BlockError)
    }

    fn read_blocks(
        &mut self,
        lba: u32,
        buf: &mut [u8],
    ) -> Result<(), crate::drivers::usb_msc::BlockError> {
        use crate::drivers::usb_msc::{BlockError, CACHE_SECTORS, SECTOR_SIZE};
        use embedded_sdmmc::{BlockDevice, BlockIdx};
        let count = buf.len() / SECTOR_SIZE;
        if count == 0 || count > CACHE_SECTORS || !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError);
        }
        let slice = &mut self.scratch[..count];
        self.card
            .read(slice, BlockIdx(lba))
            .map_err(|_| BlockError)?;
        for (i, blk) in slice.iter().enumerate() {
            buf[i * SECTOR_SIZE..(i + 1) * SECTOR_SIZE].copy_from_slice(&blk.contents);
        }
        Ok(())
    }

    fn write_blocks(
        &mut self,
        lba: u32,
        buf: &[u8],
    ) -> Result<(), crate::drivers::usb_msc::BlockError> {
        use crate::drivers::usb_msc::{BlockError, CACHE_SECTORS, SECTOR_SIZE};
        use embedded_sdmmc::{BlockDevice, BlockIdx};
        let count = buf.len() / SECTOR_SIZE;
        if count == 0 || count > CACHE_SECTORS || !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError);
        }
        let slice = &mut self.scratch[..count];
        for (i, blk) in slice.iter_mut().enumerate() {
            blk.contents
                .copy_from_slice(&buf[i * SECTOR_SIZE..(i + 1) * SECTOR_SIZE]);
        }
        self.card.write(slice, BlockIdx(lba)).map_err(|_| BlockError)
    }
}
