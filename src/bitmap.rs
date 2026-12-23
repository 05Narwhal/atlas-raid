// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The write-intent bitmap inside an array: a 256-byte header, then one bit per chunk of the
//! array, one copy on every member. Linux resynchronises after a cut only what a set bit covers,
//! so before anything is written every bit is set, and after a clean end the bits go back to
//! what they were. A cut therefore costs a full resynchronisation, as with no bitmap at all.

use atlas_fs_core::io::block::{BlockSource, BlockTarget};

use crate::superblock::{Member, Version};

const MAGIC: u32 = 0x6D74_6962;
/// The header, the bits following it.
pub(crate) const HEADER: usize = 256;
/// The one version written: little-endian bits, one node.
const VERSION: u32 = 4;
/// No bitmap `mdadm` makes is near this; a header asking for more is not believed.
const MAX_BIT_BYTES: u64 = 1 << 20;
/// A superblock and its role table.
const SUPERBLOCK: u64 = 4096;

/// Where one member keeps its copy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bitmap {
    at: u64,
    /// The bytes of bits.
    bytes: usize,
    /// The header and the bits, rounded up to whole sectors.
    len: usize,
}

fn le32(block: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        block.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le64(block: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        block.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

fn put(block: &mut [u8], at: usize, bytes: &[u8]) -> Option<()> {
    block
        .get_mut(at..at.checked_add(bytes.len())?)?
        .copy_from_slice(bytes);
    Some(())
}

/// Version 0.90 keeps each word of the identifier in the machine's order.
fn same_array(member: &Member, stored: &[u8]) -> bool {
    let ours = member.array.0;
    if member.version == Version::V090 {
        let mut swapped = ours;
        for word in swapped.as_chunks_mut::<4>().0 {
            word.reverse();
        }
        stored == swapped
    } else {
        stored == ours
    }
}

/// The bitmap of `member`, read from `source`, when it can be kept in step: its bits must cover
/// `covered` bytes of the array and lie clear of the member's superblock and of the `used` bytes
/// of data. Says why not otherwise.
pub(crate) fn locate(
    member: &Member,
    source: &dyn BlockSource,
    covered: u64,
    used: u64,
) -> Result<Bitmap, &'static str> {
    const UNREADABLE: &str = "it cannot be read";
    const OUTSIDE: &str = "it does not lie where one can";
    let at = member.bitmap_at.ok_or(OUTSIDE)?;
    let sector = u64::from(source.sector_size());
    if !(512..=4096).contains(&sector) || !at.is_multiple_of(sector) {
        return Err(OUTSIDE);
    }
    let round = |n: u64| n.checked_next_multiple_of(sector);
    let head_len = round(HEADER as u64).ok_or(OUTSIDE)?;
    if at
        .checked_add(head_len)
        .is_none_or(|end| end > source.len())
    {
        return Err(OUTSIDE);
    }
    let mut head = vec![0u8; usize::try_from(head_len).map_err(|_| OUTSIDE)?];
    source.read_at(at, &mut head).map_err(|_| UNREADABLE)?;
    let field = |offset| le32(&head, offset).ok_or(UNREADABLE);
    if field(0)? != MAGIC {
        return Err("it has no bitmap where the superblock says");
    }
    if field(4)? != VERSION {
        return Err("it is of a version this crate does not write (clustered or newer)");
    }
    if !head.get(8..24).is_some_and(|id| same_array(member, id)) {
        return Err("it belongs to another array");
    }
    if field(48)? != 0 {
        return Err("it records an error or is out of date");
    }
    let chunk = u64::from(field(52)?);
    if chunk < 512 || !chunk.is_power_of_two() {
        return Err("its chunk size makes no sense");
    }
    if field(68)? != 0 {
        return Err("it is shared by a cluster");
    }
    // A bitmap behind its superblock is one Linux would rebuild from nothing.
    if le64(&head, 24).ok_or(UNREADABLE)? < member.events {
        return Err("it is older than the array");
    }
    let size = le64(&head, 40)
        .and_then(|sectors| sectors.checked_mul(512))
        .ok_or(OUTSIDE)?;
    if size < covered {
        return Err("it does not cover the whole array");
    }
    let bytes = size.div_ceil(chunk).div_ceil(8);
    if bytes == 0 || bytes > MAX_BIT_BYTES {
        return Err("it has too many chunks");
    }
    let len = round(bytes.checked_add(HEADER as u64).ok_or(OUTSIDE)?).ok_or(OUTSIDE)?;
    let end = at.checked_add(len).ok_or(OUTSIDE)?;
    let clear_of = |start: u64, length: u64| end <= start || at >= start.saturating_add(length);
    if end > source.len()
        || !clear_of(member.data_offset, used)
        || !clear_of(member.super_offset, SUPERBLOCK)
    {
        return Err(OUTSIDE);
    }
    Ok(Bitmap {
        at,
        bytes: usize::try_from(bytes).map_err(|_| OUTSIDE)?,
        len: usize::try_from(len).map_err(|_| OUTSIDE)?,
    })
}

impl Bitmap {
    /// The header and bits as they are.
    pub(crate) fn read(&self, target: &dyn BlockTarget) -> atlas_fs_core::error::Result<Vec<u8>> {
        let mut block = vec![0u8; self.len];
        target.read_at(self.at, &mut block)?;
        Ok(block)
    }

    pub(crate) fn write(
        &self,
        target: &dyn BlockTarget,
        block: &[u8],
    ) -> atlas_fs_core::error::Result<()> {
        target.write_at(self.at, block)?;
        target.flush()
    }

    /// `old` with every chunk marked as maybe differing, at update count `events`.
    pub(crate) fn all_set(&self, old: &[u8], events: u64) -> Option<Vec<u8>> {
        let mut block = old.to_vec();
        put(&mut block, 24, &events.to_le_bytes())?;
        block
            .get_mut(HEADER..HEADER.checked_add(self.bytes)?)?
            .fill(0xFF);
        Some(block)
    }

    /// `old` brought to update count `events`, its bits as they were. A member that was away
    /// before these writes is older than `events_cleared`, so Linux copies it whole instead of
    /// trusting bits that do not record them.
    pub(crate) fn settled(old: &[u8], events: u64) -> Option<Vec<u8>> {
        let mut block = old.to_vec();
        put(&mut block, 24, &events.to_le_bytes())?;
        put(&mut block, 32, &events.to_le_bytes())?;
        Some(block)
    }
}
