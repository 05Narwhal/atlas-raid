// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Hand-built members for tests and for callers that test their own grouping
//! (feature `test-util`). The arrays `mdadm` makes are checked in `tests/mdadm.rs`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::indexing_slicing
)]

use crate::superblock::Version;

/// The array identifier every built member carries unless changed.
pub const UUID: [u8; 16] = [0xAB; 16];

const SIZE: usize = 256 * 1024;
const DATA_SECTOR: u64 = 64;

/// A member to build. Every field may be set to something hostile.
#[derive(Debug, Clone)]
pub struct Sb {
    /// Where the superblock goes.
    pub version: Version,
    /// The array identifier.
    pub array: [u8; 16],
    /// The member's own identifier.
    pub device: [u8; 16],
    /// The array's name.
    pub name: &'static str,
    /// The level number.
    pub level: u32,
    /// Active slots.
    pub raid_disks: u32,
    /// The layout number.
    pub layout: u32,
    /// The chunk size in bytes.
    pub chunk: u32,
    /// Shut down cleanly.
    pub clean: bool,
    /// The member's number.
    pub number: u32,
    /// The member's role table entry.
    pub role: u16,
    /// The role table's length.
    pub max_dev: u32,
    /// The update counter.
    pub events: u64,
    /// The data area's length in sectors.
    pub data_sectors: u64,
    /// The recovery offset, when rebuilding.
    pub recovery: Option<u64>,
    /// Set the reshape feature.
    pub reshaping: bool,
    /// Set the bad-block feature.
    pub bad_blocks: bool,
    /// Break the checksum.
    pub corrupt_checksum: bool,
    /// Added to the sector the superblock claims to be at.
    pub super_sector_offset: u64,
    /// The byte the data area is filled with.
    pub fill: u8,
    /// Member numbers this superblock lists as failed.
    pub failed: Vec<u32>,
    /// Keep a write-intent bitmap this many sectors from the superblock (1.x; 0.90 keeps it
    /// right after), covering the data area in 4 KiB chunks.
    pub bitmap: Option<i32>,
}

impl Sb {
    /// A healthy member of a two-disk mirror.
    #[must_use]
    pub fn new(version: Version) -> Self {
        Self {
            version,
            array: UUID,
            device: [1; 16],
            name: "host:data",
            level: 1,
            raid_disks: 2,
            layout: 0,
            chunk: 0,
            clean: true,
            number: 0,
            role: 0,
            max_dev: 128,
            events: 7,
            data_sectors: 256,
            recovery: None,
            reshaping: false,
            bad_blocks: false,
            corrupt_checksum: false,
            super_sector_offset: 0,
            fill: 0x5A,
            failed: Vec::new(),
            bitmap: None,
        }
    }

    /// The member's bytes: a 256 KiB device.
    #[must_use]
    pub fn image(&self) -> Vec<u8> {
        let mut image = vec![0u8; SIZE];
        let data_start = if self.version == Version::V090 || self.version == Version::V10 {
            0
        } else {
            DATA_SECTOR
        };
        let start = usize::try_from(data_start.saturating_mul(512)).unwrap_or(0);
        let len = usize::try_from(self.data_sectors.min(256).saturating_mul(512)).unwrap_or(0);
        if let Some(data) = image.get_mut(start..start.saturating_add(len)) {
            data.fill(self.fill);
        }
        match self.version {
            Version::V090 => self.write_v0(&mut image),
            _ => self.write_v1(&mut image, data_start),
        }
        self.write_bitmap(&mut image);
        image
    }

    fn write_bitmap(&self, image: &mut [u8]) {
        let Some(sectors) = self.bitmap else { return };
        let size = i64::try_from(SIZE).unwrap_or(0);
        let superblock = match self.version {
            Version::V090 => (size & !0xFFFF) - 65536,
            Version::V11 => 0,
            Version::V12 => 4096,
            Version::V10 => ((size / 512 - 16) & !7) * 512,
        };
        let at = if self.version == Version::V090 {
            superblock + 4096
        } else {
            superblock + i64::from(sectors) * 512
        };
        let mut block = vec![0u8; 512];
        let mut put = |at: usize, bytes: &[u8]| {
            if let Some(slot) = block.get_mut(at..at.saturating_add(bytes.len())) {
                slot.copy_from_slice(bytes);
            }
        };
        put(0, &0x6D74_6962u32.to_le_bytes());
        put(4, &4u32.to_le_bytes());
        let mut uuid = self.array;
        if self.version == Version::V090 {
            for word in uuid.as_chunks_mut::<4>().0 {
                word.reverse();
            }
        }
        put(8, &uuid);
        put(24, &self.events.to_le_bytes());
        put(32, &self.events.saturating_sub(1).to_le_bytes());
        put(40, &self.data_sectors.to_le_bytes());
        put(52, &4096u32.to_le_bytes());
        let at = usize::try_from(at).unwrap_or(usize::MAX);
        if let Some(slot) = image.get_mut(at..at.saturating_add(512)) {
            slot.copy_from_slice(&block);
        }
    }

    fn write_v1(&self, image: &mut [u8], data_start: u64) {
        let sector: u64 = match self.version {
            Version::V11 => 0,
            Version::V12 => 8,
            _ => (SIZE as u64 / 512).saturating_sub(16) & !7,
        };
        let mut block = vec![0u8; 4096];
        let mut put = |at: usize, bytes: &[u8]| {
            if let Some(slot) = block.get_mut(at..at.saturating_add(bytes.len())) {
                slot.copy_from_slice(bytes);
            }
        };
        put(0, &0xA92B_4EFCu32.to_le_bytes());
        put(4, &1u32.to_le_bytes());
        let mut features = 0u32;
        if let Some(at) = self.bitmap {
            features |= 1;
            put(0x60, &at.to_le_bytes());
        }
        if self.recovery.is_some() {
            features |= 2;
        }
        if self.reshaping {
            features |= 4;
        }
        if self.bad_blocks {
            features |= 8;
        }
        put(8, &features.to_le_bytes());
        put(0x10, &self.array);
        let name = self.name.as_bytes();
        put(0x20, name.get(..name.len().min(31)).unwrap_or_default());
        put(0x48, &self.level.to_le_bytes());
        put(0x4C, &self.layout.to_le_bytes());
        put(0x50, &self.data_sectors.to_le_bytes());
        put(0x58, &(self.chunk / 512).to_le_bytes());
        if self.clean {
            put(0xD0, &u64::MAX.to_le_bytes());
        }
        put(0x5C, &self.raid_disks.to_le_bytes());
        put(0x80, &data_start.to_le_bytes());
        put(0x88, &self.data_sectors.to_le_bytes());
        put(
            0x90,
            &sector.wrapping_add(self.super_sector_offset).to_le_bytes(),
        );
        put(0x98, &self.recovery.unwrap_or(0).to_le_bytes());
        put(0xA0, &self.number.to_le_bytes());
        put(0xA8, &self.device);
        put(0xC8, &self.events.to_le_bytes());
        put(0xDC, &self.max_dev.to_le_bytes());
        // The role table: every slot held by the member of the same number, the rest spare.
        for n in 0..self.max_dev.min(1920) {
            let role = if self.failed.contains(&n) {
                0xFFFE
            } else if n < self.raid_disks {
                u16::try_from(n).unwrap_or(0xFFFF)
            } else {
                0xFFFF
            };
            put(256 + n as usize * 2, &role.to_le_bytes());
        }
        let entry = usize::try_from(self.number)
            .unwrap_or(0)
            .saturating_mul(2)
            .saturating_add(256);
        put(entry, &self.role.to_le_bytes());

        let size = usize::try_from(self.max_dev.min(1920)).unwrap_or(0) * 2 + 256;
        let mut sum = 0u64;
        for (index, word) in block.get(..size).unwrap_or_default().chunks(4).enumerate() {
            if index != 0xD8 / 4 {
                let mut full = [0u8; 4];
                if let Some(slot) = full.get_mut(..word.len()) {
                    slot.copy_from_slice(word);
                }
                sum = sum.wrapping_add(u64::from(u32::from_le_bytes(full)));
            }
        }
        let mut folded = (sum & 0xFFFF_FFFF).wrapping_add(sum >> 32);
        if self.corrupt_checksum {
            folded = folded.wrapping_add(1);
        }
        let folded = u32::try_from(folded & 0xFFFF_FFFF).unwrap_or(0);
        if let Some(slot) = block.get_mut(0xD8..0xDC) {
            slot.copy_from_slice(&folded.to_le_bytes());
        }
        let at = usize::try_from(sector.saturating_mul(512)).unwrap_or(0);
        if let Some(slot) = image.get_mut(at..at.saturating_add(4096)) {
            slot.copy_from_slice(&block);
        }
    }

    fn write_v0(&self, image: &mut [u8]) {
        let at_of = |number: u32| 128 + number.min(26) as usize * 32;
        let mut words = [0u32; 1024];
        let mut put = |index: usize, value: u32| {
            if let Some(slot) = words.get_mut(index) {
                *slot = value;
            }
        };
        let uuid = |at: usize| {
            u32::from_be_bytes(
                self.array
                    .get(at..at.saturating_add(4))
                    .and_then(|b| b.try_into().ok())
                    .unwrap_or_default(),
            )
        };
        put(0, 0xA92B_4EFC);
        put(2, 90);
        put(5, uuid(0));
        put(13, uuid(4));
        put(14, uuid(8));
        put(15, uuid(12));
        put(7, self.level);
        put(8, u32::try_from(self.data_sectors / 2).unwrap_or(u32::MAX));
        put(10, self.raid_disks);
        put(39, u32::try_from(self.events & 0xFFFF_FFFF).unwrap_or(0));
        put(40, u32::try_from(self.events >> 32).unwrap_or(0));
        for n in 0..self.raid_disks.min(27) {
            let at = 128 + n as usize * 32;
            put(at, n);
            put(at + 3, n);
            put(at + 4, if self.failed.contains(&n) { 1 } else { 0b110 });
        }
        put(at_of(self.number), self.number);
        put(at_of(self.number) + 3, u32::from(self.role));
        put(at_of(self.number) + 4, 0b110);
        put(992, self.number);
        put(995, u32::from(self.role));
        put(996, 0b110);
        put(
            33,
            u32::from(self.clean) | if self.bitmap.is_some() { 1 << 8 } else { 0 },
        );
        put(64, self.layout);
        put(65, self.chunk);
        let mut sum = 0u64;
        for (index, word) in words.iter().enumerate() {
            if index != 38 {
                sum = sum.wrapping_add(u64::from(*word));
            }
        }
        let mut folded = (sum & 0xFFFF_FFFF).wrapping_add(sum >> 32);
        if self.corrupt_checksum {
            folded = folded.wrapping_add(1);
        }
        if let Some(slot) = words.get_mut(38) {
            *slot = u32::try_from(folded & 0xFFFF_FFFF).unwrap_or(0);
        }
        let at = (image.len() & !0xFFFF).saturating_sub(65536);
        for (index, word) in words.iter().enumerate() {
            let off = at.saturating_add(index * 4);
            if let Some(slot) = image.get_mut(off..off.saturating_add(4)) {
                slot.copy_from_slice(&word.to_le_bytes());
            }
        }
    }
}
