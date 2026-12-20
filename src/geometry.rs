// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Where an array's bytes lie on its members: one address function per layout, used for reading,
//! for rebuilding what a missing member held and for writing, so the three cannot disagree.
//!
//! The layouts follow the `mdadm` manual's names, the RAID wiki and H. Peter Anvin's "The
//! mathematics of RAID-6", and each is checked against arrays made by `mdadm` (`tests/mdadm.rs`).
//! A layout not listed here is refused, never guessed.

/// The smallest chunk `mdadm` makes.
const MIN_CHUNK: u64 = 4096;
const MAX_CHUNK: u64 = 1 << 30;

/// Whether `chunk` is a stripe size this crate reads: a power of two from 4 KiB to 1 GiB.
pub(crate) fn chunk_ok(chunk: u64) -> bool {
    chunk.is_power_of_two() && (MIN_CHUNK..=MAX_CHUNK).contains(&chunk)
}

/// RAID 0: a run of stripes over the members that are still long enough.
#[derive(Debug)]
pub(crate) struct Zone {
    /// Where the zone starts and ends in the array.
    start: u64,
    end: u64,
    /// How far into each member the zone starts.
    base: u64,
    slots: Vec<usize>,
}

/// The layouts whose data is kept in whole copies (or in one piece): where copy `k` of a byte is.
#[derive(Debug)]
pub(crate) enum Copies {
    /// RAID 1: every slot holds everything.
    Mirror { slots: usize, len: u64 },
    /// RAID 0, over one or more zones.
    Stripes {
        zones: Vec<Zone>,
        chunk: u64,
        /// The older of the two layouts for members of unequal size.
        original: bool,
    },
    /// RAID 10.
    Raid10 {
        disks: u64,
        chunk: u64,
        copies: u64,
        kind: Raid10Kind,
        /// Far layout: how many chunks into a member each further copy starts.
        stride: u64,
        len: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Raid10Kind {
    Near,
    Far,
    Offset,
}

impl Copies {
    pub(crate) fn mirror(slots: usize, len: u64) -> Self {
        Self::Mirror { slots, len }
    }

    /// RAID 0 over members that hold `sizes[slot]` bytes of data. `layout` is 1 (original), 2
    /// (alternate) or 0 when the superblock names none, which is only clear for one zone.
    pub(crate) fn stripes(sizes: &[u64], chunk: u64, layout: u32) -> Option<Self> {
        let usable: Vec<u64> = sizes
            .iter()
            .map(|size| size.checked_rem(chunk).map(|rest| size.saturating_sub(rest)))
            .collect::<Option<_>>()?;
        let mut bounds = usable.clone();
        bounds.sort_unstable();
        bounds.dedup();
        let mut zones = Vec::new();
        let (mut start, mut base) = (0u64, 0u64);
        for bound in bounds {
            if bound == base {
                continue;
            }
            let slots: Vec<usize> = usable
                .iter()
                .enumerate()
                .filter(|&(_, &size)| size > base)
                .map(|(slot, _)| slot)
                .collect();
            let count = u64::try_from(slots.len()).ok()?;
            let end = bound
                .checked_sub(base)?
                .checked_mul(count)?
                .checked_add(start)?;
            zones.push(Zone {
                start,
                end,
                base,
                slots,
            });
            (start, base) = (end, bound);
        }
        if zones.is_empty() || (zones.len() > 1 && !matches!(layout, 1 | 2)) {
            return None;
        }
        Some(Self::Stripes {
            zones,
            chunk,
            original: layout == 1,
        })
    }

    /// RAID 10 over `disks` members of which `dev` bytes each are used. `layout` holds the near
    /// copies in its low byte, the far copies in the next and the offset flag in bit 16.
    pub(crate) fn raid10(disks: u64, chunk: u64, layout: u32, dev: u64) -> Option<Self> {
        let near = u64::from(layout & 0xFF);
        let far = u64::from((layout >> 8) & 0xFF);
        let offset = layout & 0x1_0000 != 0;
        if layout >> 17 != 0 || near == 0 || far == 0 || (near > 1 && far > 1) {
            return None;
        }
        let (kind, copies) = match (offset, far) {
            (false, 1) => (Raid10Kind::Near, near),
            (false, _) => (Raid10Kind::Far, far),
            (true, _) => (Raid10Kind::Offset, far),
        };
        if copies < 2 || copies > disks {
            return None;
        }
        let dev_chunks = dev.checked_div(chunk)?;
        let (chunks, stride) = match kind {
            Raid10Kind::Near => (dev_chunks.checked_mul(disks)?.checked_div(near)?, 0),
            Raid10Kind::Far | Raid10Kind::Offset => {
                let section = dev_chunks.checked_div(far)?;
                (section.checked_mul(disks)?, section)
            }
        };
        Some(Self::Raid10 {
            disks,
            chunk,
            copies,
            kind,
            stride,
            len: chunks.checked_mul(chunk)?,
        })
    }

    /// The array's length in bytes.
    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Mirror { len, .. } | Self::Raid10 { len, .. } => *len,
            Self::Stripes { zones, .. } => zones.last().map_or(0, |zone| zone.end),
        }
    }

    /// How many places hold each byte.
    pub(crate) fn count(&self) -> usize {
        match self {
            Self::Mirror { slots, .. } => *slots,
            Self::Stripes { .. } => 1,
            Self::Raid10 { copies, .. } => usize::try_from(*copies).unwrap_or(0),
        }
    }

    /// How many of the `max` bytes from `pos` lie together on each member.
    pub(crate) fn run(&self, pos: u64, max: u64) -> u64 {
        let chunk = match self {
            Self::Mirror { .. } => return max,
            Self::Stripes { chunk, .. } | Self::Raid10 { chunk, .. } => *chunk,
        };
        let within = pos.checked_rem(chunk).unwrap_or(0);
        max.min(chunk.saturating_sub(within))
    }

    /// The slot and the offset into its data area that hold copy `k` of the byte at `pos`.
    pub(crate) fn place(&self, pos: u64, k: usize) -> Option<(usize, u64)> {
        if k >= self.count() {
            return None;
        }
        match self {
            Self::Mirror { .. } => Some((k, pos)),
            Self::Stripes {
                zones,
                chunk,
                original,
            } => {
                let zone = zones.get(zones.partition_point(|zone| zone.end <= pos))?;
                let inside = pos.checked_sub(zone.start)?;
                let number = inside.checked_div(*chunk)?;
                let count = u64::try_from(zone.slots.len()).ok()?;
                // The original layout picks the member by the chunk's number in the whole array.
                let pick = if *original {
                    pos.checked_div(*chunk)?
                } else {
                    number
                }
                .checked_rem(count)?;
                let slot = *zone.slots.get(usize::try_from(pick).ok()?)?;
                let at = number
                    .checked_div(count)?
                    .checked_mul(*chunk)?
                    .checked_add(pos.checked_rem(*chunk)?)?
                    .checked_add(zone.base)?;
                Some((slot, at))
            }
            Self::Raid10 {
                disks,
                chunk,
                copies,
                kind,
                stride,
                ..
            } => {
                let number = pos.checked_div(*chunk)?;
                let k = u64::try_from(k).ok()?;
                let (slot, row) = match kind {
                    Raid10Kind::Near => {
                        let v = number.checked_mul(*copies)?.checked_add(k)?;
                        (v.checked_rem(*disks)?, v.checked_div(*disks)?)
                    }
                    Raid10Kind::Far => {
                        let slot = number.checked_add(k)?.checked_rem(*disks)?;
                        let row = k
                            .checked_mul(*stride)?
                            .checked_add(number.checked_div(*disks)?)?;
                        (slot, row)
                    }
                    Raid10Kind::Offset => {
                        let slot = number
                            .checked_rem(*disks)?
                            .checked_add(k)?
                            .checked_rem(*disks)?;
                        let row = number
                            .checked_div(*disks)?
                            .checked_mul(*copies)?
                            .checked_add(k)?;
                        (slot, row)
                    }
                };
                let at = row
                    .checked_mul(*chunk)?
                    .checked_add(pos.checked_rem(*chunk)?)?;
                Some((usize::try_from(slot).ok()?, at))
            }
        }
    }
}

/// Where the parity of a stripe goes (RAID 4, 5 and 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rotation {
    LeftAsymmetric,
    RightAsymmetric,
    LeftSymmetric,
    RightSymmetric,
    First,
    Last,
    /// The three DDF layouts of RAID 6.
    ZeroRestart,
    NRestart,
    NContinue,
}

/// A parity array: `data` chunks and one or two parities in each stripe over `disks` members.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Parity {
    disks: usize,
    chunk: u64,
    rotation: Rotation,
    two: bool,
    /// RAID 6 laid out as RAID 5 with the second parity on the last member.
    q_last: bool,
    stripes: u64,
}

/// One stripe: which member holds which parity.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stripe {
    pub(crate) p: usize,
    pub(crate) q: Option<usize>,
}

impl Parity {
    /// RAID 4, 5 or 6 (`level`) with the superblock's `layout` number, using `dev` bytes of each
    /// of `disks` members.
    pub(crate) fn new(level: u8, layout: u32, disks: usize, chunk: u64, dev: u64) -> Option<Self> {
        use Rotation as R;
        let two = level == 6;
        let simple = |number: u32| match number {
            0 => Some(R::LeftAsymmetric),
            1 => Some(R::RightAsymmetric),
            2 => Some(R::LeftSymmetric),
            3 => Some(R::RightSymmetric),
            4 => Some(R::First),
            5 => Some(R::Last),
            _ => None,
        };
        let (rotation, q_last) = match (level, layout) {
            (4, 0) => (R::Last, false),
            (5 | 6, 0..=5) => (simple(layout)?, false),
            (6, 8) => (R::ZeroRestart, false),
            (6, 9) => (R::NRestart, false),
            (6, 10) => (R::NContinue, false),
            (6, 16..=19) => (simple(layout.checked_sub(16)?)?, true),
            (6, 20) => (R::First, true),
            _ => return None,
        };
        let smallest = if two { 4 } else { 2 };
        if disks < smallest {
            return None;
        }
        Some(Self {
            disks,
            chunk,
            rotation,
            two,
            q_last,
            stripes: dev.checked_div(chunk)?,
        })
    }

    /// Data chunks in each stripe.
    pub(crate) fn data(&self) -> usize {
        self.disks.saturating_sub(if self.two { 2 } else { 1 })
    }

    pub(crate) fn disks(&self) -> usize {
        self.disks
    }

    pub(crate) fn chunk(&self) -> u64 {
        self.chunk
    }

    /// The array's length in bytes.
    pub(crate) fn len(&self) -> u64 {
        u64::try_from(self.data())
            .ok()
            .and_then(|data| data.checked_mul(self.chunk))
            .and_then(|row| row.checked_mul(self.stripes))
            .unwrap_or(0)
    }

    /// The members the rotation runs over.
    fn rotating(&self) -> Option<usize> {
        if self.q_last {
            self.disks.checked_sub(1)
        } else {
            Some(self.disks)
        }
    }

    /// The members that hold stripe `s`'s parities.
    pub(crate) fn stripe(&self, s: u64) -> Option<Stripe> {
        use Rotation as R;
        let n = self.rotating()?;
        let wide = u64::try_from(n).ok()?;
        let turn = usize::try_from(s.checked_rem(wide)?).ok()?;
        let back = n.checked_sub(1)?.checked_sub(turn)?;
        let p = match self.rotation {
            R::LeftAsymmetric | R::LeftSymmetric | R::NContinue => back,
            R::RightAsymmetric | R::RightSymmetric | R::ZeroRestart => turn,
            R::First => 0,
            R::Last => {
                if self.two && !self.q_last {
                    n.checked_sub(2)?
                } else {
                    n.checked_sub(1)?
                }
            }
            R::NRestart => {
                let next = usize::try_from(s.checked_add(1)?.checked_rem(wide)?).ok()?;
                n.checked_sub(1)?.checked_sub(next)?
            }
        };
        let q = if !self.two {
            None
        } else if self.q_last {
            Some(n)
        } else if self.rotation == R::NContinue {
            Some(p.checked_add(n.checked_sub(1)?)?.checked_rem(n)?)
        } else {
            Some(p.checked_add(1)?.checked_rem(n)?)
        };
        Some(Stripe { p, q })
    }

    /// The member that holds data chunk `i` of a stripe.
    pub(crate) fn data_slot(&self, stripe: Stripe, i: usize) -> Option<usize> {
        use Rotation as R;
        if i >= self.data() {
            return None;
        }
        let n = self.rotating()?;
        // With the second parity on the last member, the first is placed as in RAID 5.
        let q = stripe.q.filter(|_| !self.q_last);
        let slot = match self.rotation {
            // Data follows the parities and wraps around.
            R::LeftSymmetric | R::RightSymmetric => q
                .unwrap_or(stripe.p)
                .checked_add(1)?
                .checked_add(i)?
                .checked_rem(n)?,
            // DDF's "continue" keeps the second parity before the first.
            R::NContinue => stripe.p.checked_add(1)?.checked_add(i)?.checked_rem(n)?,
            // Data fills the members in order, stepping over the parities.
            _ => {
                let low = q.map_or(stripe.p, |q| stripe.p.min(q));
                let mut slot = i;
                if slot >= low {
                    slot = slot.checked_add(1)?;
                }
                if q.is_some_and(|q| slot >= stripe.p.max(q)) {
                    slot = slot.checked_add(1)?;
                }
                slot
            }
        };
        Some(slot)
    }

    /// The power of 2 that member `slot`'s data is multiplied by in the second parity of
    /// `stripe`. `None` for the members that hold a parity.
    pub(crate) fn exponent(&self, stripe: Stripe, slot: usize) -> Option<u8> {
        use Rotation as R;
        let q = stripe.q?;
        if slot == stripe.p || slot == q || slot >= self.disks {
            return None;
        }
        if matches!(self.rotation, R::ZeroRestart | R::NRestart | R::NContinue) {
            // DDF counts every member, the parities' places as zeros.
            return u8::try_from(slot.checked_rem(255)?).ok();
        }
        // Counted from the member after the second parity, stepping over the first.
        let from = q.checked_add(1)?.checked_rem(self.disks)?;
        let dist = |to: usize| {
            to.checked_add(self.disks)?
                .checked_sub(from)?
                .checked_rem(self.disks)
        };
        let mut place = dist(slot)?;
        if dist(stripe.p)? < place {
            place = place.checked_sub(1)?;
        }
        u8::try_from(place.checked_rem(255)?).ok()
    }
}
