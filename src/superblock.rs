// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The member superblock: where it can sit, and what it says.
//!
//! Four places, all in 512-byte units: 1.1 at byte 0, 1.2 at 4 KiB, 1.0 at least 8 KiB before the
//! end (4 KiB aligned), 0.90 in the last 64 KiB-aligned 64 KiB block. A 1.x superblock records its
//! own sector, so one found anywhere else is not ours (a member partition that ends where its disk
//! ends is not mistaken for a whole-disk member).

use std::fmt;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockSource;

const MAGIC: u32 = 0xA92B_4EFC;
const SECTOR: u64 = 512;
/// A 1.x superblock and its role table fit in one 4 KiB block.
const SB1_LEN: usize = 4096;
const SB1_FIXED: usize = 256;
/// The most role entries that fit after the fixed part.
const MAX_DEV: u32 = 1920;
const SB0_LEN: usize = 4096;
const SB0_BLOCK: u64 = 64 * 1024;
/// The entries of the 0.90 member table.
const SB0_DISKS: u32 = 27;

const FEATURE_BITMAP: u32 = 1;
const FEATURE_RECOVERY_OFFSET: u32 = 2;
const FEATURE_RESHAPE_ACTIVE: u32 = 4;
const FEATURE_BAD_BLOCKS: u32 = 8;
const FEATURE_JOURNAL: u32 = 512;
const FEATURE_PPL: u32 = 1024;
const FEATURE_RAID0_LAYOUT: u32 = 4096;
/// Every feature bit whose meaning is handled; any other means the array is laid out in a way
/// that would be read wrongly.
const FEATURES_KNOWN: u32 = FEATURE_BITMAP
    | FEATURE_RECOVERY_OFFSET
    | FEATURE_RESHAPE_ACTIVE
    | FEATURE_BAD_BLOCKS
    | FEATURE_JOURNAL
    | FEATURE_PPL
    | FEATURE_RAID0_LAYOUT;

/// 0.90 state word: the array was shut down cleanly; it carries a write-intent bitmap.
const SB0_CLEAN: u32 = 1;
const SB0_BITMAP: u32 = 1 << 8;

const ROLE_SPARE: u16 = 0xFFFF;
const ROLE_FAULTY: u16 = 0xFFFE;
const ROLE_JOURNAL: u16 = 0xFFFD;

/// A 128-bit identifier, shown the way `mdadm` shows it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid(
    /// The sixteen bytes, in the order `mdadm` prints them.
    pub [u8; 16],
);

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index != 0 && index % 4 == 0 {
                f.write_str(":")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The superblock's format version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// 0.90, at the end of the device.
    V090,
    /// 1.0, at the end of the device.
    V10,
    /// 1.1, at the start.
    V11,
    /// 1.2, 4 KiB from the start.
    V12,
}

/// The array's RAID level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Level {
    /// Members one after another.
    Linear,
    /// Striped.
    Raid0,
    /// Mirrored.
    Raid1,
    /// Dedicated parity.
    Raid4,
    /// Rotating parity.
    Raid5,
    /// Two rotating parities.
    Raid6,
    /// Striped mirrors.
    Raid10,
    /// Multipath and anything else, by its number.
    Other(i32),
}

impl Level {
    fn from_raw(value: u32) -> Self {
        match value.cast_signed() {
            -1 => Self::Linear,
            0 => Self::Raid0,
            1 => Self::Raid1,
            4 => Self::Raid4,
            5 => Self::Raid5,
            6 => Self::Raid6,
            10 => Self::Raid10,
            other => Self::Other(other),
        }
    }

    /// The name people use.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Raid0 => "RAID 0",
            Self::Raid1 => "RAID 1",
            Self::Raid4 => "RAID 4",
            Self::Raid5 => "RAID 5",
            Self::Raid6 => "RAID 6",
            Self::Raid10 => "RAID 10",
            Self::Other(_) => "RAID",
        }
    }
}

/// What a member does in its array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Holds data as slot `n` (0-based).
    Active(u32),
    /// Waiting to replace a member.
    Spare,
    /// Marked failed.
    Faulty,
    /// A write journal (RAID 4/5/6).
    Journal,
}

/// One member, as its superblock describes it. Every size is in bytes and checked against the
/// source it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Member {
    /// The superblock version.
    pub version: Version,
    /// The array this belongs to.
    pub array: Uuid,
    /// This member's own identifier (1.x only).
    pub device: Option<Uuid>,
    /// The array's name (1.x only), such as `host:0`; empty when unset.
    pub name: String,
    /// The array's RAID level.
    pub level: Level,
    /// Level-specific layout number.
    pub layout: u32,
    /// Stripe chunk in bytes; 0 for levels without one.
    pub chunk_bytes: u64,
    /// How many active slots the array has.
    pub raid_disks: u32,
    /// The member's slot number in the superblock's table.
    pub number: u32,
    /// The members this superblock lists as holding data, as (number, slot).
    pub(crate) peers: Vec<(u32, u32)>,
    /// What it does.
    pub role: Role,
    /// Where the superblock is on the member, in bytes.
    pub super_offset: u64,
    /// The update counter; a member with a lower one missed writes.
    pub events: u64,
    /// Where the array's data starts on this member.
    pub data_offset: u64,
    /// How much of this member holds array data.
    pub data_len: u64,
    /// How much of each member the array uses (RAID 1, 4, 5, 6 and 10); 0 when not recorded.
    pub used_len: u64,
    /// The array was shut down cleanly: its copies or parity agree with its data.
    pub clean: bool,
    /// The array keeps a write-intent bitmap.
    pub bitmap: bool,
    /// Where this member's copy of the bitmap starts, in bytes.
    pub(crate) bitmap_at: Option<u64>,
    /// The array keeps a write journal or a partial parity log.
    pub journal: bool,
    /// The superblock sets a feature this crate does not know.
    pub unknown_features: bool,
    /// A 0.90 superblock written by a big-endian machine (which this crate reads but never writes).
    pub big_endian: bool,
    /// A rebuild is under way and this member is complete only up to here.
    pub recovered_to: Option<u64>,
    /// The array is being reshaped: its layout is in two states at once.
    pub reshaping: bool,
    /// The member records unreadable blocks.
    pub bad_blocks: bool,
    /// Why this superblock cannot be trusted, if it cannot. A damaged member is still a member
    /// (it must not be mounted as a filesystem), but it takes no part in assembly.
    pub damage: Option<&'static str>,
}

impl Member {
    /// What tells two members apart: the device identifier, or the slot number for 0.90.
    #[must_use]
    pub fn identity(&self) -> (Uuid, u32) {
        (self.device.unwrap_or(Uuid([0; 16])), self.number)
    }
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

fn uuid_at(bytes: &[u8], at: usize) -> Option<Uuid> {
    Some(Uuid(bytes.get(at..at.checked_add(16)?)?.try_into().ok()?))
}

fn read_block(source: &dyn BlockSource, offset: u64, len: usize) -> Result<Option<Vec<u8>>> {
    let want = u64::try_from(len).unwrap_or(u64::MAX);
    match offset.checked_add(want) {
        Some(end) if end <= source.len() => {}
        _ => return Ok(None),
    }
    let mut buf = vec![0u8; len];
    source.read_at(offset, &mut buf)?;
    Ok(Some(buf))
}

/// The byte offsets at which a 1.x superblock of each version would sit.
fn v1_places(len: u64) -> [(Version, Option<u64>); 3] {
    let sectors = len / SECTOR;
    let at_end = sectors
        .checked_sub(16)
        .map(|s| s & !7)
        .and_then(|s| s.checked_mul(SECTOR));
    [
        (Version::V11, Some(0)),
        (Version::V12, Some(8 * SECTOR)),
        (Version::V10, at_end),
    ]
}

/// Where a 0.90 superblock would sit.
fn v0_place(len: u64) -> Option<u64> {
    (len & !(SB0_BLOCK - 1)).checked_sub(SB0_BLOCK)
}

/// The member superblock on `source`, if it carries one. `Ok(None)` for anything else; an error
/// only when reading fails. A superblock with the right magic whose contents do not hold up comes
/// back with [`Member::damage`] set, and an intact one wins over a damaged one.
pub fn probe(source: &dyn BlockSource) -> Result<Option<Member>> {
    let len = source.len();
    let mut damaged = None;
    for (version, place) in v1_places(len) {
        let Some(offset) = place else { continue };
        // Read only as much as the source has: a tiny member still has its magic.
        let avail = len.saturating_sub(offset).min(SB1_LEN as u64);
        let avail = usize::try_from(avail).unwrap_or(SB1_LEN);
        if avail < SB1_FIXED {
            continue;
        }
        let Some(block) = read_block(source, offset, avail)? else {
            continue;
        };
        if let Some(member) = parse_v1(&block, version, offset, len) {
            if member.damage.is_none() {
                return Ok(Some(member));
            }
            damaged.get_or_insert(member);
        }
    }
    if let Some(offset) = v0_place(len)
        && let Some(block) = read_block(source, offset, SB0_LEN)?
        && let Some(member) = parse_v0(&block, offset, len)
    {
        if member.damage.is_none() {
            return Ok(Some(member));
        }
        damaged.get_or_insert(member);
    }
    Ok(damaged)
}

/// The 1.x checksum: the sum of the superblock's 32-bit words (with the checksum field as zero),
/// plus a trailing 16-bit word when the role table's length is odd, folded to 32 bits.
fn checksum_v1(block: &[u8], len: usize) -> Option<u32> {
    let bytes = block.get(..len)?;
    let mut sum: u64 = 0;
    let (words, rest) = bytes.as_chunks::<4>();
    for (index, word) in words.iter().enumerate() {
        // The checksum itself, at byte 0xD8, counts as zero.
        if index != 0xD8 / 4 {
            sum = sum.wrapping_add(u64::from(u32::from_le_bytes(*word)));
        }
    }
    if let [a, b] = *rest {
        sum = sum.wrapping_add(u64::from(u16::from_le_bytes([a, b])));
    }
    let folded = (sum & 0xFFFF_FFFF).wrapping_add(sum >> 32);
    u32::try_from(folded & 0xFFFF_FFFF).ok()
}

fn set_name(block: &[u8]) -> String {
    let raw = block.get(32..64).unwrap_or_default();
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(raw.get(..end).unwrap_or_default())
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn parse_v1(block: &[u8], version: Version, offset: u64, len: u64) -> Option<Member> {
    if le32(block, 0)? != MAGIC || le32(block, 4)? != 1 {
        return None;
    }
    // Recorded in sectors: a superblock that does not name this very sector is someone else's.
    if le64(block, 0x90)?.checked_mul(SECTOR)? != offset {
        return None;
    }
    let features = le32(block, 8)?;
    let max_dev = le32(block, 0xDC)?;
    let data_offset = le64(block, 0x80)?.checked_mul(SECTOR);
    let data_len = le64(block, 0x88)?.checked_mul(SECTOR);
    let number = le32(block, 0xA0)?;
    let raid_disks = le32(block, 0x5C)?;

    let mut damage = None;
    let mut role = Role::Spare;
    let mut peers = Vec::new();
    if max_dev > MAX_DEV {
        damage = Some("the device table is larger than a superblock can hold");
    } else {
        let size = usize::try_from(max_dev)
            .ok()?
            .checked_mul(2)?
            .checked_add(SB1_FIXED)?;
        for n in 0..max_dev {
            let at = usize::try_from(n).ok()?.checked_mul(2)?;
            let at = at.checked_add(SB1_FIXED)?;
            if let Some(pair) = block.get(at..at.checked_add(2)?) {
                let slot = u16::from_le_bytes(pair.try_into().ok()?);
                if slot < ROLE_JOURNAL && u32::from(slot) < raid_disks {
                    peers.push((n, u32::from(slot)));
                }
            }
        }
        match checksum_v1(block, size) {
            Some(sum) if sum == le32(block, 0xD8)? => {}
            _ => damage = Some("the superblock checksum does not match"),
        }
        let at = usize::try_from(number)
            .ok()
            .filter(|_| number < max_dev)
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| n.checked_add(SB1_FIXED));
        if let Some(at) = at
            && let Some(pair) = block.get(at..at.checked_add(2)?)
        {
            role = match u16::from_le_bytes(pair.try_into().ok()?) {
                ROLE_SPARE => Role::Spare,
                ROLE_FAULTY => Role::Faulty,
                ROLE_JOURNAL => Role::Journal,
                slot => Role::Active(u32::from(slot)),
            };
        }
    }
    if matches!(role, Role::Active(slot) if slot >= raid_disks) {
        damage.get_or_insert("the member's slot is past the array's size");
    }
    let (data_offset, data_len) = match (data_offset, data_len) {
        (Some(start), Some(size)) if start.checked_add(size).is_some_and(|end| end <= len) => {
            // The superblock must not lie inside the data it describes.
            if offset >= start && offset < start.saturating_add(size) {
                damage.get_or_insert("the data area overlaps the superblock");
            }
            (start, size)
        }
        _ => {
            damage.get_or_insert("the data area runs past the end of the member");
            (0, 0)
        }
    };
    let recovered_to = if features & FEATURE_RECOVERY_OFFSET != 0 {
        Some(le64(block, 0x98)?.saturating_mul(SECTOR))
    } else {
        None
    };
    Some(Member {
        version,
        array: uuid_at(block, 0x10)?,
        device: Some(uuid_at(block, 0xA8)?),
        name: set_name(block),
        level: Level::from_raw(le32(block, 0x48)?),
        layout: le32(block, 0x4C)?,
        chunk_bytes: u64::from(le32(block, 0x58)?).saturating_mul(SECTOR),
        raid_disks,
        number,
        peers,
        role,
        super_offset: offset,
        events: le64(block, 0xC8)?,
        data_offset,
        data_len,
        used_len: le64(block, 0x50)?.saturating_mul(SECTOR),
        clean: le64(block, 0xD0)? == u64::MAX,
        bitmap: features & FEATURE_BITMAP != 0,
        // A signed count of sectors from the superblock.
        bitmap_at: le32(block, 0x60)
            .filter(|_| features & FEATURE_BITMAP != 0)
            .and_then(|at| i64::from(at.cast_signed()).checked_mul(SECTOR.cast_signed()))
            .and_then(|at| offset.checked_add_signed(at)),
        journal: features & (FEATURE_JOURNAL | FEATURE_PPL) != 0,
        unknown_features: features & !FEATURES_KNOWN != 0,
        big_endian: false,
        recovered_to,
        reshaping: features & FEATURE_RESHAPE_ACTIVE != 0,
        bad_blocks: features & FEATURE_BAD_BLOCKS != 0,
        damage,
    })
}

/// A 32-bit word of a 0.90 superblock, in the byte order of the machine that wrote it.
fn word(block: &[u8], index: usize, big: bool) -> Option<u32> {
    let at = index.checked_mul(4)?;
    let raw: [u8; 4] = block.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(if big {
        u32::from_be_bytes(raw)
    } else {
        u32::from_le_bytes(raw)
    })
}

/// The 0.90 checksum: the sum of all 1024 words with the checksum word (38) as zero, folded once.
fn checksum_v0(block: &[u8], big: bool) -> Option<u32> {
    let mut sum: u64 = 0;
    for index in 0..SB0_LEN / 4 {
        if index != 38 {
            sum = sum.wrapping_add(u64::from(word(block, index, big)?));
        }
    }
    u32::try_from((sum & 0xFFFF_FFFF).wrapping_add(sum >> 32) & 0xFFFF_FFFF).ok()
}

fn parse_v0(block: &[u8], offset: u64, len: u64) -> Option<Member> {
    let big = match word(block, 0, false)? {
        MAGIC => false,
        other if other == MAGIC.swap_bytes() => true,
        _ => return None,
    };
    let w = |index| word(block, index, big);
    if w(1)? != 0 || !matches!(w(2)?, 90 | 91) {
        return None;
    }
    let level = Level::from_raw(w(7)?);
    let raid_disks = w(10)?;
    let number = w(992)?;
    let state = w(996)?;
    let slot = w(995)?;
    // Word 996 is a bit set: 0 faulty, 1 active, 2 in sync, 3 removed.
    let role = if state & 1 != 0 {
        Role::Faulty
    } else if state & 0b110 == 0b110 {
        Role::Active(slot)
    } else {
        Role::Spare
    };
    // The table of all members, 27 entries of 32 words from word 128.
    let mut peers = Vec::new();
    for n in 0..SB0_DISKS {
        let at = usize::try_from(n).ok()?.checked_mul(32)?.checked_add(128)?;
        let state = w(at.checked_add(4)?)?;
        if state & 1 == 0 && state & 0b110 == 0b110 {
            peers.push((n, w(at.checked_add(3)?)?));
        }
    }
    let mut damage = None;
    if checksum_v0(block, big)? != w(38)? {
        damage = Some("the superblock checksum does not match");
    }
    if matches!(role, Role::Active(slot) if slot >= raid_disks) {
        damage.get_or_insert("the member's slot is past the array's size");
    }
    // Data starts at 0 and runs to the used size (KiB), or to the superblock where none is given.
    let used = u64::from(w(8)?).saturating_mul(1024);
    let data_len = if used == 0 { offset } else { used };
    let data_len = if data_len <= offset && data_len <= len {
        data_len
    } else {
        damage.get_or_insert("the data area runs past the superblock");
        0
    };
    let mut uuid = [0u8; 16];
    for (chunk, index) in uuid
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([5usize, 13, 14, 15])
    {
        *chunk = w(index)?.to_be_bytes();
    }
    let (events_low, events_high) = if big { (40, 39) } else { (39, 40) };
    let state_word = w(33)?;
    Some(Member {
        version: Version::V090,
        array: Uuid(uuid),
        device: None,
        name: String::new(),
        level,
        layout: w(64)?,
        chunk_bytes: u64::from(w(65)?),
        raid_disks,
        number,
        peers,
        role,
        super_offset: offset,
        events: u64::from(w(events_high)?) << 32 | u64::from(w(events_low)?),
        data_offset: 0,
        data_len,
        used_len: used,
        clean: w(33)? & SB0_CLEAN != 0,
        bitmap: w(33)? & SB0_BITMAP != 0,
        // Right after the superblock.
        bitmap_at: offset
            .checked_add(SB0_LEN as u64)
            .filter(|_| state_word & SB0_BITMAP != 0),
        journal: false,
        unknown_features: false,
        big_endian: big,
        recovered_to: None,
        reshaping: w(1)? == 0 && w(2)? == 91,
        bad_blocks: false,
        damage,
    })
}

/// The update counter `block` records.
pub(crate) fn events_of(version: Version, block: &[u8]) -> Option<u64> {
    if version == Version::V090 {
        Some(u64::from(word(block, 40, false)?) << 32 | u64::from(word(block, 39, false)?))
    } else {
        le64(block, 0xC8)
    }
}

/// How many bytes of a superblock `read_len` bytes of which were read are worth reading and
/// writing back: the whole block, to its checksum.
pub(crate) fn block_len(source_len: u64, offset: u64) -> usize {
    let avail = source_len.saturating_sub(offset).min(SB1_LEN as u64);
    usize::try_from(avail).unwrap_or(SB1_LEN)
}

/// Turns the array's state in `block` (one member's superblock) to clean or to dirty, counts one
/// more update and redoes the checksum. Returns how many bytes of `block` changed meaning (all
/// that the checksum covers), or `None` when `block` is not a superblock this crate writes.
/// A dirty array is one the kernel resynchronises when it next starts it.
pub(crate) fn set_state(version: Version, block: &mut [u8], clean: bool) -> Option<usize> {
    fn put(block: &mut [u8], at: usize, bytes: &[u8]) -> Option<()> {
        block
            .get_mut(at..at.checked_add(bytes.len())?)?
            .copy_from_slice(bytes);
        Some(())
    }
    if version == Version::V090 {
        if block.len() < SB0_LEN || word(block, 0, false)? != MAGIC {
            return None;
        }
        let state = word(block, 33, false)?;
        let state = if clean {
            state | SB0_CLEAN
        } else {
            state & !SB0_CLEAN
        };
        let events = (u64::from(word(block, 40, false)?) << 32
            | u64::from(word(block, 39, false)?))
        .checked_add(1)?;
        put(block, 33 * 4, &state.to_le_bytes())?;
        put(
            block,
            39 * 4,
            &u32::try_from(events & 0xFFFF_FFFF).ok()?.to_le_bytes(),
        )?;
        put(
            block,
            40 * 4,
            &u32::try_from(events >> 32).ok()?.to_le_bytes(),
        )?;
        let sum = checksum_v0(block, false)?;
        put(block, 38 * 4, &sum.to_le_bytes())?;
        Some(SB0_LEN)
    } else {
        if le32(block, 0)? != MAGIC {
            return None;
        }
        let max_dev = le32(block, 0xDC)?;
        if max_dev > MAX_DEV {
            return None;
        }
        let size = usize::try_from(max_dev)
            .ok()?
            .checked_mul(2)?
            .checked_add(SB1_FIXED)?;
        let events = le64(block, 0xC8)?.checked_add(1)?;
        put(block, 0xC8, &events.to_le_bytes())?;
        let resync: u64 = if clean { u64::MAX } else { 0 };
        put(block, 0xD0, &resync.to_le_bytes())?;
        let sum = checksum_v1(block, size)?;
        put(block, 0xD8, &sum.to_le_bytes())?;
        Some(size)
    }
}

#[cfg(test)]
mod tests;
