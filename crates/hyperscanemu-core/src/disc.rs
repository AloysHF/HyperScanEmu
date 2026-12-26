use crate::EmulatorError;
use std::sync::Arc;

pub const RAW_SECTOR_SIZE: usize = 2352;
pub const USER_DATA_SIZE: usize = 2048;
const USER_DATA_OFFSET: usize = 16;
const MAX_DISC_SIZE: usize = 900 * 1024 * 1024;
const MIN_DESCRIPTOR_SECTORS: usize = 22;
const SYNC_PATTERN: [u8; 12] = [
    0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00,
];

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x100_0000_01b3;

/// Raw sector access for a MODE1/2352 disc image.
pub trait DiscStorage: std::fmt::Debug + Send + Sync {
    fn sector_count(&self) -> u32;
    fn read_raw_sector(&self, lba: u32) -> Result<Vec<u8>, EmulatorError>;
}

#[derive(Debug)]
struct MemoryStorage {
    data: Vec<u8>,
}

impl DiscStorage for MemoryStorage {
    fn sector_count(&self) -> u32 {
        (self.data.len() / RAW_SECTOR_SIZE) as u32
    }

    fn read_raw_sector(&self, lba: u32) -> Result<Vec<u8>, EmulatorError> {
        let sector_count = self.sector_count();
        if lba >= sector_count {
            return Err(EmulatorError::DiscSectorOutOfRange { lba, sector_count });
        }
        let start = lba as usize * RAW_SECTOR_SIZE;
        Ok(self.data[start..start + RAW_SECTOR_SIZE].to_vec())
    }
}

#[derive(Debug, Clone)]
pub struct DiscImage {
    storage: Arc<dyn DiscStorage>,
    sector_count: u32,
    fingerprint: u64,
}

impl PartialEq for DiscImage {
    fn eq(&self, other: &Self) -> bool {
        self.sector_count == other.sector_count && self.fingerprint == other.fingerprint
    }
}

impl Eq for DiscImage {}

impl DiscImage {
    pub fn from_mode1_2352(raw_sectors: Vec<u8>) -> Result<Self, EmulatorError> {
        if raw_sectors.len() > MAX_DISC_SIZE {
            return Err(EmulatorError::InvalidDisc("image exceeds the size limit"));
        }
        if !raw_sectors.len().is_multiple_of(RAW_SECTOR_SIZE) {
            return Err(EmulatorError::InvalidDisc(
                "image size is not a multiple of 2352 bytes",
            ));
        }
        if raw_sectors.len() < MIN_DESCRIPTOR_SECTORS * RAW_SECTOR_SIZE {
            return Err(EmulatorError::InvalidDisc(
                "image is too small to contain volume descriptors",
            ));
        }

        for (lba, sector) in raw_sectors
            .as_chunks::<RAW_SECTOR_SIZE>()
            .0
            .iter()
            .enumerate()
        {
            validate_sector(lba as u32, sector)?;
        }
        validate_volume_descriptors(&raw_sectors)?;

        let sector_count = (raw_sectors.len() / RAW_SECTOR_SIZE) as u32;
        let fingerprint = fingerprint_bytes(&raw_sectors);
        Ok(Self {
            storage: Arc::new(MemoryStorage { data: raw_sectors }),
            sector_count,
            fingerprint,
        })
    }

    /// Build a disc from a storage backend that reads sectors on demand.
    pub fn from_storage(storage: Arc<dyn DiscStorage>) -> Result<Self, EmulatorError> {
        let sector_count = storage.sector_count();
        let byte_len = sector_count as usize * RAW_SECTOR_SIZE;
        if byte_len > MAX_DISC_SIZE {
            return Err(EmulatorError::InvalidDisc("image exceeds the size limit"));
        }
        if byte_len < MIN_DESCRIPTOR_SECTORS * RAW_SECTOR_SIZE {
            return Err(EmulatorError::InvalidDisc(
                "image is too small to contain volume descriptors",
            ));
        }
        let mut head = Vec::with_capacity(32 * RAW_SECTOR_SIZE);
        let mut hash = FNV_OFFSET_BASIS;
        for lba in 0..sector_count {
            let raw = storage.read_raw_sector(lba)?;
            if raw.len() != RAW_SECTOR_SIZE {
                return Err(EmulatorError::InvalidDisc(
                    "disc sector does not contain 2352 bytes",
                ));
            }
            validate_sector(lba, &raw)?;
            if lba < 32 {
                head.extend_from_slice(&raw);
            }
            for &byte in &raw {
                hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
        }
        validate_volume_descriptors(&head)?;
        Ok(Self {
            storage,
            sector_count,
            fingerprint: hash,
        })
    }

    pub fn sector_count(&self) -> u32 {
        self.sector_count
    }

    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    pub fn read_sector(&self, lba: u32) -> Result<Vec<u8>, EmulatorError> {
        let raw = self.read_raw_sector(lba)?;
        Ok(raw[USER_DATA_OFFSET..USER_DATA_OFFSET + USER_DATA_SIZE].to_vec())
    }

    pub fn read_raw_sector(&self, lba: u32) -> Result<Vec<u8>, EmulatorError> {
        if lba >= self.sector_count {
            return Err(EmulatorError::DiscSectorOutOfRange {
                lba,
                sector_count: self.sector_count,
            });
        }
        let raw = self.storage.read_raw_sector(lba)?;
        if raw.len() != RAW_SECTOR_SIZE {
            return Err(EmulatorError::InvalidDisc(
                "disc sector does not contain 2352 bytes",
            ));
        }
        Ok(raw)
    }
}

fn validate_sector(lba: u32, sector: &[u8]) -> Result<(), EmulatorError> {
    if sector[..SYNC_PATTERN.len()] != SYNC_PATTERN {
        return Err(EmulatorError::InvalidDiscSector {
            lba,
            reason: "invalid sync pattern",
        });
    }
    if sector[15] != 1 {
        return Err(EmulatorError::InvalidDiscSector {
            lba,
            reason: "track is not MODE1/2352",
        });
    }

    let absolute_frame = lba + 150;
    let expected = [
        to_bcd(absolute_frame / (60 * 75)),
        to_bcd((absolute_frame / 75) % 60),
        to_bcd(absolute_frame % 75),
    ];
    if sector[12..15] != expected {
        return Err(EmulatorError::InvalidDiscSector {
            lba,
            reason: "invalid absolute MSF address",
        });
    }

    Ok(())
}

fn validate_volume_descriptors(raw: &[u8]) -> Result<(), EmulatorError> {
    let descriptor = |lba: usize| {
        let start = lba * RAW_SECTOR_SIZE + USER_DATA_OFFSET;
        &raw[start..start + USER_DATA_SIZE]
    };

    let primary = descriptor(16);
    if primary[0] != 1 || &primary[1..6] != b"CD001" || primary[6] != 1 {
        return Err(EmulatorError::InvalidDisc(
            "missing ISO 9660 primary volume descriptor at LBA 16",
        ));
    }

    let scan_end = (raw.len() / RAW_SECTOR_SIZE).min(32);
    let mut terminator = false;
    let mut udf_bridge = false;
    for lba in 17..scan_end {
        let data = descriptor(lba);
        terminator |= data[0] == 0xff && &data[1..6] == b"CD001" && data[6] == 1;
        udf_bridge |=
            data[0] == 0 && (&data[1..6] == b"NSR02" || &data[1..6] == b"NSR03") && data[6] == 1;
    }
    if !terminator {
        return Err(EmulatorError::InvalidDisc(
            "missing ISO 9660 volume descriptor terminator",
        ));
    }
    if !udf_bridge {
        return Err(EmulatorError::InvalidDisc(
            "missing UDF volume recognition descriptor",
        ));
    }

    Ok(())
}

fn to_bcd(value: u32) -> u8 {
    ((value / 10) << 4 | (value % 10)) as u8
}

fn fingerprint_bytes(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image() -> Vec<u8> {
        let mut image = vec![0; MIN_DESCRIPTOR_SECTORS * RAW_SECTOR_SIZE];
        for (lba, sector) in image
            .as_chunks_mut::<RAW_SECTOR_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            sector[..12].copy_from_slice(&SYNC_PATTERN);
            let absolute_frame = lba as u32 + 150;
            sector[12] = to_bcd(absolute_frame / (60 * 75));
            sector[13] = to_bcd((absolute_frame / 75) % 60);
            sector[14] = to_bcd(absolute_frame % 75);
            sector[15] = 1;
        }

        let descriptor = |image: &mut [u8], lba: usize, kind: u8, id: &[u8; 5]| {
            let start = lba * RAW_SECTOR_SIZE + USER_DATA_OFFSET;
            image[start] = kind;
            image[start + 1..start + 6].copy_from_slice(id);
            image[start + 6] = 1;
        };
        descriptor(&mut image, 16, 1, b"CD001");
        descriptor(&mut image, 17, 0xff, b"CD001");
        descriptor(&mut image, 18, 0, b"BEA01");
        descriptor(&mut image, 19, 0, b"NSR02");
        descriptor(&mut image, 20, 0, b"TEA01");
        image
    }

    #[test]
    fn accepts_mode1_iso_udf_bridge_image() {
        let image = DiscImage::from_mode1_2352(test_image()).unwrap();

        assert_eq!(image.sector_count(), MIN_DESCRIPTOR_SECTORS as u32);
        assert_eq!(&image.read_sector(16).unwrap()[1..6], b"CD001");
        assert_ne!(image.fingerprint(), 0);
    }

    #[test]
    fn rejects_truncated_sector() {
        let mut bytes = test_image();
        bytes.pop();

        assert_eq!(
            DiscImage::from_mode1_2352(bytes),
            Err(EmulatorError::InvalidDisc(
                "image size is not a multiple of 2352 bytes"
            ))
        );
    }

    #[test]
    fn rejects_bad_sync_and_msf() {
        let mut bad_sync = test_image();
        bad_sync[RAW_SECTOR_SIZE] = 1;
        assert_eq!(
            DiscImage::from_mode1_2352(bad_sync),
            Err(EmulatorError::InvalidDiscSector {
                lba: 1,
                reason: "invalid sync pattern",
            })
        );

        let mut bad_msf = test_image();
        bad_msf[RAW_SECTOR_SIZE + 14] = 0;
        assert_eq!(
            DiscImage::from_mode1_2352(bad_msf),
            Err(EmulatorError::InvalidDiscSector {
                lba: 1,
                reason: "invalid absolute MSF address",
            })
        );
    }

    #[test]
    fn rejects_missing_volume_descriptors() {
        let mut bytes = test_image();
        let start = 16 * RAW_SECTOR_SIZE + USER_DATA_OFFSET;
        bytes[start + 1] = b'X';

        assert_eq!(
            DiscImage::from_mode1_2352(bytes),
            Err(EmulatorError::InvalidDisc(
                "missing ISO 9660 primary volume descriptor at LBA 16"
            ))
        );
    }

    #[test]
    fn rejects_out_of_range_sector_read() {
        let image = DiscImage::from_mode1_2352(test_image()).unwrap();

        assert_eq!(
            image.read_sector(MIN_DESCRIPTOR_SECTORS as u32),
            Err(EmulatorError::DiscSectorOutOfRange {
                lba: MIN_DESCRIPTOR_SECTORS as u32,
                sector_count: MIN_DESCRIPTOR_SECTORS as u32,
            })
        );
    }
}
