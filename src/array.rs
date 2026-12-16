// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Putting the members of one array together.

use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, Slice, check_range};

use crate::superblock::{Level, Member, Role, Uuid};

/// How complete an array is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum State {
    /// Every slot is filled and the array can be read.
    Complete,
    /// Slots are empty but the data can still be read.
    Degraded,
    /// The array cannot be read; the reason is in [`Array::why_unreadable`].
    Unreadable,
}

/// An array put together from the members at hand.
#[non_exhaustive]
pub struct Array {
    /// The array's identifier.
    pub uuid: Uuid,
    /// Its name from the superblock, such as `host:0`; empty when unset.
    pub name: String,
    /// The RAID level.
    pub level: Level,
    /// Active slots the array has.
    pub slots: u32,
    /// Slots with a usable member.
    pub present: u32,
    /// Members left out because they missed writes or are being rebuilt.
    pub stale: u32,
    /// Complete, degraded or unreadable.
    pub state: State,
    /// Why it cannot be read, when [`State::Unreadable`].
    pub why_unreadable: Option<String>,
    /// The array's contents, when it can be read.
    pub source: Option<Arc<dyn BlockSource>>,
    /// The indices (into what was passed in) of the members used for reading.
    pub used: Vec<usize>,
}

impl Array {
    /// The array's size in bytes, when known.
    #[must_use]
    pub fn len(&self) -> Option<u64> {
        self.source.as_ref().map(|source| source.len())
    }

    /// True when nothing can be read.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len().is_none_or(|len| len == 0)
    }

    /// Slots without a usable member.
    #[must_use]
    pub fn missing(&self) -> u32 {
        self.slots.saturating_sub(self.present)
    }
}

/// Assembles the array `members` belong to. The members must all carry the same array identifier
/// ([`Member::array`]); a different one is refused. The same member seen twice (a disk and an
/// image of it) counts once. The members with the newest update count decide the array's shape;
/// ones that are behind, rebuilding or damaged are left out.
pub fn assemble(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<Array> {
    let first = members
        .first()
        .map(|(member, _)| member)
        .ok_or_else(|| Error::unsupported("an array with no members"))?;
    let uuid = first.array;
    if members.iter().any(|(member, _)| member.array != uuid) {
        return Err(Error::unsupported("members of different arrays"));
    }

    // The newest intact superblock speaks for the array.
    let newest = members
        .iter()
        .filter(|(member, _)| member.damage.is_none())
        .max_by_key(|(member, _)| member.events)
        .map(|(member, _)| member);
    let Some(reference) = newest else {
        return Ok(unreadable(
            first,
            0,
            0,
            format!(
                "every member's superblock is damaged ({})",
                first.damage.unwrap_or("unreadable")
            ),
        ));
    };

    let slots = reference.raid_disks;
    let mut filled: Vec<(u32, usize)> = Vec::new();
    let mut seen: Vec<(Uuid, u32)> = Vec::new();
    let mut stale: u32 = 0;
    for (index, (member, _)) in members.iter().enumerate() {
        let Role::Active(slot) = member.role else {
            continue;
        };
        if member.damage.is_some() || seen.contains(&member.identity()) {
            continue;
        }
        seen.push(member.identity());
        let same_shape = member.level == reference.level
            && member.raid_disks == slots
            && member.chunk_bytes == reference.chunk_bytes;
        if member.events != reference.events || !same_shape || member.recovered_to.is_some() {
            stale = stale.saturating_add(1);
            continue;
        }
        if !filled.iter().any(|(taken, _)| *taken == slot) {
            filled.push((slot, index));
        }
    }
    filled.sort_unstable_by_key(|(slot, _)| *slot);
    let present = u32::try_from(filled.len()).unwrap_or(u32::MAX);

    if reference.reshaping {
        return Ok(unreadable(
            reference,
            present,
            stale,
            "the array is being reshaped".to_owned(),
        ));
    }
    if reference.level != Level::Raid1 {
        return Ok(unreadable(
            reference,
            present,
            stale,
            format!("{} is not read yet", reference.level.label()),
        ));
    }

    // Members that record bad blocks are used only when no clean mirror is left.
    let clean: Vec<usize> = filled
        .iter()
        .filter_map(|&(_, index)| members.get(index).map(|(member, _)| (index, member)))
        .filter(|(_, member)| !member.bad_blocks)
        .map(|(index, _)| index)
        .collect();
    if clean.is_empty() {
        return Ok(unreadable(
            reference,
            present,
            stale,
            if filled.is_empty() {
                "no usable member is present".to_owned()
            } else {
                "every member records bad blocks, which are not read yet".to_owned()
            },
        ));
    }

    let mut legs: Vec<Arc<dyn BlockSource>> = Vec::new();
    let mut size = u64::MAX;
    for &index in &clean {
        let Some((member, source)) = members.get(index) else {
            continue;
        };
        size = size.min(member.data_len);
        legs.push(Arc::new(Slice::new(
            Arc::clone(source),
            member.data_offset,
            member.data_len,
        )?));
    }
    let state = if present < slots {
        State::Degraded
    } else {
        State::Complete
    };
    Ok(Array {
        uuid,
        name: reference.name.clone(),
        level: reference.level,
        slots,
        present,
        stale,
        state,
        why_unreadable: None,
        source: Some(Arc::new(Mirror { legs, len: size })),
        used: clean,
    })
}

fn unreadable(reference: &Member, present: u32, stale: u32, why: String) -> Array {
    Array {
        uuid: reference.array,
        name: reference.name.clone(),
        level: reference.level,
        slots: reference.raid_disks,
        present,
        stale,
        state: State::Unreadable,
        why_unreadable: Some(why),
        source: None,
        used: Vec::new(),
    }
}

/// RAID 1: any up-to-date member holds everything. A leg that fails to read hands over to the next.
struct Mirror {
    legs: Vec<Arc<dyn BlockSource>>,
    len: u64,
}

impl BlockSource for Mirror {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        self.legs.first().map_or(512, |leg| leg.sector_size())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let mut last = Error::unsupported("an array with no members");
        for leg in &self.legs {
            match leg.read_at(offset, buf) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let mut last = Error::unsupported("an array with no members");
        for leg in &self.legs {
            match leg.read_bulk(offset, buf) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests;
