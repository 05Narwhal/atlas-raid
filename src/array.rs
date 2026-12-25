// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Putting the members of one array together.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, Slice, WritableSlice};

use crate::bitmap::{self, Bitmap};
use crate::dirty::{Guard, Marked, Superblocks};
use crate::geometry::{Copies, Parity, chunk_ok};
use crate::layout::{Geometry, Raid, Slot};
use crate::superblock::{Level, Member, Role, Uuid};

/// How many slots an array may have: what the role table of a 1.x superblock can name.
const MAX_SLOTS: u32 = 1920;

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
    /// Members left out because they missed writes, are being rebuilt or record bad blocks.
    pub stale: u32,
    /// Complete, degraded or unreadable.
    pub state: State,
    /// Why it cannot be read, when [`State::Unreadable`].
    pub why_unreadable: Option<String>,
    /// The array's contents, when it can be read.
    pub source: Option<Arc<dyn BlockSource>>,
    /// The indices (into what was passed in) of the members used for reading.
    pub used: Vec<usize>,
    /// The array as a target: only from [`assemble_writable`], and only when it may be written.
    pub target: Option<Arc<dyn BlockTarget>>,
    /// Why a readable array may not be written, however it was assembled; `None` when it could
    /// be, and for an unreadable one (see [`Array::why_unreadable`]).
    pub why_not_writable: Option<String>,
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

type Input = (Member, Arc<dyn BlockSource>, Option<Arc<dyn BlockTarget>>);

/// Assembles the array `members` belong to, for reading. The members must all carry the same
/// array identifier ([`Member::array`]); a different one is refused. The same member seen twice
/// (a disk and an image of it) counts once. The members with the newest update count decide the
/// array's shape; ones that are behind, rebuilding or damaged are left out.
///
/// RAID 0, 1, 4, 5, 6 and 10 are read, with the members that are there: a parity array rebuilds
/// what one member (two for RAID 6) held, a mirror reads from any copy.
pub fn assemble(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<Array> {
    let inputs: Vec<Input> = members
        .iter()
        .map(|(member, source)| (member.clone(), Arc::clone(source), None))
        .collect();
    assemble_inner(&inputs)
}

/// As [`assemble`], with every member open for writing. [`Array::target`] is set only for an
/// array that may be written: RAID 0, 1 or 10, every member present and in step, shut down
/// cleanly, with no journal and no bad-block log. [`Array::why_not_writable`] says why not (it
/// is also set by [`assemble`], so a caller can tell before opening anything for writing).
pub fn assemble_writable(members: &[(Member, Arc<dyn BlockTarget>)]) -> Result<Array> {
    let inputs: Vec<Input> = members
        .iter()
        .map(|(member, target)| {
            let copy: Arc<dyn BlockTarget> = Arc::clone(target);
            let source: Arc<dyn BlockSource> = copy;
            (member.clone(), source, Some(Arc::clone(target)))
        })
        .collect();
    assemble_inner(&inputs)
}

fn assemble_inner(inputs: &[Input]) -> Result<Array> {
    let first = inputs
        .first()
        .map(|(member, ..)| member)
        .ok_or_else(|| Error::unsupported("an array with no members"))?;
    let uuid = first.array;
    if inputs.iter().any(|(member, ..)| member.array != uuid) {
        return Err(Error::unsupported("members of different arrays"));
    }

    // The newest intact superblock speaks for the array.
    let newest = inputs
        .iter()
        .filter(|(member, ..)| member.damage.is_none())
        .max_by_key(|(member, ..)| member.events)
        .map(|(member, ..)| member);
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
    let mut twice: u32 = 0;
    for (index, (member, ..)) in inputs.iter().enumerate() {
        let Role::Active(slot) = member.role else {
            continue;
        };
        if member.damage.is_some() {
            continue;
        }
        let same_shape = member.level == reference.level
            && member.raid_disks == slots
            && member.chunk_bytes == reference.chunk_bytes
            && member.layout == reference.layout;
        // Two halves that ran apart can end on the same update count: each then lists the other
        // as gone, so a member counts only where the newest superblock lists it.
        let unlisted = member.identity() != reference.identity()
            && !reference.peers.contains(&(member.number, slot));
        if member.events != reference.events
            || !same_shape
            || unlisted
            || member.recovered_to.is_some()
            || member.bad_blocks
        {
            stale = stale.saturating_add(1);
            continue;
        }
        // A second disk in a place already taken is a copy of a member, and which of the two the
        // array has been writing to cannot be told.
        if seen.contains(&member.identity()) || filled.iter().any(|(taken, _)| *taken == slot) {
            twice = twice.saturating_add(1);
            continue;
        }
        seen.push(member.identity());
        filled.push((slot, index));
    }
    filled.sort_unstable_by_key(|(slot, _)| *slot);
    let present = u32::try_from(filled.len()).unwrap_or(u32::MAX);
    let no = |why: String| Ok(unreadable(reference, present, stale, why));

    if reference.reshaping {
        return no("the array is being reshaped".to_owned());
    }
    if reference.unknown_features {
        return no("its superblock sets a feature this crate does not read".to_owned());
    }
    if slots == 0 || slots > MAX_SLOTS {
        return no("the number of slots does not make sense".to_owned());
    }
    let level = reference.level;
    let parity_level = matches!(level, Level::Raid4 | Level::Raid5 | Level::Raid6);
    if !matches!(
        level,
        Level::Raid0 | Level::Raid1 | Level::Raid10 | Level::Raid4 | Level::Raid5 | Level::Raid6
    ) {
        return no(format!("{} is not read yet", level.label()));
    }
    if filled.is_empty() {
        return no(if stale > 0 {
            "every member is behind, rebuilding or records bad blocks".to_owned()
        } else {
            "no usable member is present".to_owned()
        });
    }
    if parity_level && reference.journal && !reference.clean {
        return no("it keeps a write journal that has not been replayed".to_owned());
    }

    // The area each member contributes: all its data for RAID 0, the size the array uses for the
    // rest (the area past it is spare room, or the superblock itself).
    let dev = reference.used_len;
    let striped = level == Level::Raid0;
    let mut sizes: Vec<u64> = Vec::new();
    let mut sector = 512u32;
    for &(_, index) in &filled {
        let Some((member, source, _)) = inputs.get(index) else {
            continue;
        };
        if !striped && (dev == 0 || dev > member.data_len) {
            return no("the size the array uses does not fit on a member".to_owned());
        }
        sizes.push(member.data_len);
        sector = sector.max(source.sector_size());
    }
    let wide = usize::try_from(slots).unwrap_or(0);
    let chunk = reference.chunk_bytes;
    let layout_error = || {
        format!(
            "{} with layout {} and chunk {} is not one this crate reads",
            level.label(),
            reference.layout,
            chunk
        )
    };
    let geometry = match level {
        Level::Raid1 => Some(Geometry::Copies(Copies::mirror(wide, dev))),
        Level::Raid0 => {
            if present < slots {
                return no("a member of a RAID 0 is missing".to_owned());
            }
            chunk_ok(chunk)
                .then(|| Copies::stripes(&sizes, chunk, reference.layout))
                .flatten()
                .map(Geometry::Copies)
        }
        Level::Raid10 => chunk_ok(chunk)
            .then(|| Copies::raid10(u64::from(slots), chunk, reference.layout, dev))
            .flatten()
            .map(Geometry::Copies),
        _ => {
            let number = match level {
                Level::Raid4 => 4,
                Level::Raid5 => 5,
                _ => 6,
            };
            chunk_ok(chunk)
                .then(|| Parity::new(number, reference.layout, wide, chunk, dev))
                .flatten()
                .map(Geometry::Parity)
        }
    };
    let Some(geometry) = geometry else {
        return no(layout_error());
    };
    if geometry.len() == 0 {
        return no("the array has no room for data".to_owned());
    }

    // Is what is there enough to read everything?
    let missing = slots.saturating_sub(present);
    let enough = match &geometry {
        Geometry::Copies(copies) => match level {
            Level::Raid10 => covers(copies, &filled, u64::from(slots), chunk),
            _ => true,
        },
        Geometry::Parity(_) => missing <= if level == Level::Raid6 { 2 } else { 1 },
    };
    if !enough {
        return no(format!(
            "{missing} of the members are missing, which loses data"
        ));
    }
    if parity_level && missing > 0 && !reference.clean {
        return no(
            "it is degraded and was not shut down cleanly: its parity may not match the data, \
             so what a missing member held cannot be rebuilt reliably"
                .to_owned(),
        );
    }

    let asked = inputs.iter().any(|(.., target)| target.is_some());
    let blocked = write_blocker(
        inputs,
        &filled,
        reference,
        (present, stale, twice),
        &geometry,
        sector,
    );
    let (mut bitmaps, why_not_writable) = match blocked {
        Ok(bitmaps) => (bitmaps, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let writable = asked && why_not_writable.is_none();

    let mut parts: Vec<Option<Slot>> = Vec::with_capacity(wide);
    for number in 0..slots {
        let Some(&(_, index)) = filled.iter().find(|(slot, _)| *slot == number) else {
            parts.push(None);
            continue;
        };
        let Some((member, source, target)) = inputs.get(index) else {
            parts.push(None);
            continue;
        };
        let len = if striped { member.data_len } else { dev };
        let short = || "a member is shorter than its superblock says".to_owned();
        let Ok(slice) = Slice::new(Arc::clone(source), member.data_offset, len) else {
            return no(short());
        };
        let target: Option<Arc<dyn BlockTarget>> = match target {
            Some(target) if writable => {
                match WritableSlice::new(Arc::clone(target), member.data_offset, len) {
                    Ok(slice) => Some(Arc::new(slice)),
                    Err(_) => return no(short()),
                }
            }
            _ => None,
        };
        parts.push(Some(Slot {
            source: Arc::new(slice),
            target,
        }));
    }
    // A striped array has no second copy to disagree with: nothing to mark. The others are marked
    // dirty for as long as they are written.
    let guard: Option<Arc<dyn Guard>> = (writable && level != Level::Raid0).then(|| {
        let all = filled
            .iter()
            .enumerate()
            .filter_map(|(place, &(_, index))| {
                let (member, _, target) = inputs.get(index)?;
                Some(Marked {
                    member: member.clone(),
                    target: Arc::clone(target.as_ref()?),
                    bitmap: bitmaps.get_mut(place).and_then(Option::take),
                })
            })
            .collect();
        Arc::new(Superblocks::new(all)) as Arc<dyn Guard>
    });
    let raid = Arc::new(Raid {
        geometry,
        slots: parts,
        sector,
        guard,
        failed: AtomicBool::new(false),
    });
    let state = if present < slots {
        State::Degraded
    } else {
        State::Complete
    };
    let source: Arc<dyn BlockSource> = Arc::clone(&raid) as Arc<dyn BlockSource>;
    let target: Option<Arc<dyn BlockTarget>> =
        writable.then(|| Arc::clone(&raid) as Arc<dyn BlockTarget>);
    Ok(Array {
        uuid,
        name: reference.name.clone(),
        level,
        slots,
        present,
        stale,
        state,
        why_unreadable: None,
        source: Some(source),
        used: filled.iter().map(|&(_, index)| index).collect(),
        target,
        why_not_writable,
    })
}

/// Whether every chunk of a RAID 10 still has a copy on a member that is there.
fn covers(copies: &Copies, filled: &[(u32, usize)], disks: u64, chunk: u64) -> bool {
    (0..disks).all(|number| {
        let Some(pos) = number.checked_mul(chunk) else {
            return false;
        };
        (0..copies.count()).any(|k| {
            copies.place(pos, k).is_some_and(|(slot, _)| {
                u32::try_from(slot).is_ok_and(|slot| filled.iter().any(|(have, _)| *have == slot))
            })
        })
    })
}

/// What stands in the way of writing the array, if anything. Only copies are written (RAID 0, 1
/// and 10); parity arrays are read only.
fn write_blocker(
    inputs: &[Input],
    filled: &[(u32, usize)],
    reference: &Member,
    (present, stale, twice): (u32, u32, u32),
    geometry: &Geometry,
    sector: u32,
) -> std::result::Result<Vec<Option<Bitmap>>, String> {
    let asked = inputs.iter().any(|(.., target)| target.is_some());
    let reason = |why: &str| Err(why.to_owned());
    if !matches!(geometry, Geometry::Copies(_)) {
        return reason("a parity array is read only: writing it would need its parity updated");
    }
    if present < reference.raid_disks || stale > 0 {
        return reason("a member is missing, behind or being rebuilt");
    }
    if twice > 0 {
        return reason("two disks claim the same place in the array, as a copy of a member does");
    }
    let mut same = true;
    let (mut clean, mut big_endian, mut journal) = (true, false, false);
    for &(_, index) in filled {
        let Some((member, source, target)) = inputs.get(index) else {
            return reason("a member is missing, behind or being rebuilt");
        };
        if asked && target.is_none() {
            return reason("a member is open for reading only");
        }
        same &= source.sector_size() == sector;
        clean &= member.clean;
        big_endian |= member.big_endian;
        journal |= member.journal;
    }
    if !clean {
        return reason("the array was not shut down cleanly");
    }
    if big_endian {
        return reason("the superblock was written by a big-endian machine");
    }
    if journal {
        return reason("the array keeps a write journal");
    }
    if !same {
        return reason("the members' sector sizes differ");
    }
    // What a bit of the bitmap stands for: the array for RAID 10, one member for a mirror.
    let covered = match reference.level {
        Level::Raid10 => geometry.len(),
        _ => reference.used_len,
    };
    let mut bitmaps = Vec::new();
    for &(_, index) in filled {
        let Some((member, source, _)) = inputs.get(index) else {
            return reason("a member is missing, behind or being rebuilt");
        };
        if !member.bitmap {
            bitmaps.push(None);
            continue;
        }
        if member.level == Level::Raid0 {
            return reason("a RAID 0 with a write-intent bitmap makes no sense");
        }
        match bitmap::locate(member, &**source, covered, reference.used_len) {
            Ok(found) => bitmaps.push(Some(found)),
            Err(why) => {
                return Err(format!(
                    "its write-intent bitmap cannot be kept in step: {why}"
                ));
            }
        }
    }
    Ok(bitmaps)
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
        target: None,
        why_not_writable: None,
    }
}

#[cfg(test)]
mod tests;
