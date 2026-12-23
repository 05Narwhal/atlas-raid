// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! An assembled array as a block source: reads through the address functions of
//! [`geometry`](crate::geometry), rebuilds what a missing member held, and writes where the
//! mapping is a plain copy (RAID 0, 1 and 10).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, check_range};

use crate::geometry::{Copies, Parity, Stripe};
use crate::gf;

/// One member's data area.
pub(crate) struct Slot {
    pub(crate) source: Arc<dyn BlockSource>,
    pub(crate) target: Option<Arc<dyn BlockTarget>>,
}

/// How the array's bytes are placed.
pub(crate) enum Geometry {
    Copies(Copies),
    Parity(Parity),
}

impl Geometry {
    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Copies(copies) => copies.len(),
            Self::Parity(parity) => parity.len(),
        }
    }
}

/// An array whose members are `slots` (`None` for one that is missing).
pub(crate) struct Raid {
    pub(crate) geometry: Geometry,
    pub(crate) slots: Vec<Option<Slot>>,
    pub(crate) sector: u32,
    /// Runs before the first write goes to the members, and after the last is flushed.
    pub(crate) guard: Option<Arc<dyn crate::dirty::Guard>>,
    /// A write failed: the array is left marked dirty.
    pub(crate) failed: AtomicBool,
}

fn broken() -> Error {
    Error::unsupported("an array whose layout does not add up")
}

impl Raid {
    fn slot(&self, number: usize) -> Option<&Slot> {
        self.slots.get(number)?.as_ref()
    }

    /// Splits `len` bytes at `offset` into runs that lie in one chunk (or one copy), each handed
    /// to `each` with its position and its range in the buffer.
    fn pieces(
        &self,
        offset: u64,
        len: usize,
        mut each: impl FnMut(u64, std::ops::Range<usize>) -> Result<()>,
    ) -> Result<()> {
        check_range(offset, len, self.geometry.len())?;
        let mut done = 0usize;
        while done < len {
            let pos = u64::try_from(done)
                .ok()
                .and_then(|d| offset.checked_add(d))
                .ok_or_else(broken)?;
            let left = u64::try_from(len.saturating_sub(done)).map_err(|_| broken())?;
            let run = match &self.geometry {
                Geometry::Copies(copies) => copies.run(pos, left),
                Geometry::Parity(parity) => {
                    let within = pos.checked_rem(parity.chunk()).ok_or_else(broken)?;
                    left.min(parity.chunk().saturating_sub(within))
                }
            };
            let n = usize::try_from(run).map_err(|_| broken())?;
            if n == 0 {
                return Err(broken());
            }
            let end = done.checked_add(n).ok_or_else(broken)?;
            each(pos, done..end)?;
            done = end;
        }
        Ok(())
    }

    fn read(&self, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        let read = |slot: &Slot, from: u64, part: &mut [u8]| {
            if bulk {
                slot.source.read_bulk(from, part)
            } else {
                slot.source.read_at(from, part)
            }
        };
        self.pieces(offset, buf.len(), |pos, range| {
            let part = buf.get_mut(range).ok_or_else(broken)?;
            match &self.geometry {
                Geometry::Copies(copies) => {
                    let mut last = Error::unsupported("no copy of these bytes is present");
                    for k in 0..copies.count() {
                        let (number, at) = copies.place(pos, k).ok_or_else(broken)?;
                        let Some(slot) = self.slot(number) else {
                            continue;
                        };
                        match read(slot, at, part) {
                            Ok(()) => return Ok(()),
                            Err(error) => last = error,
                        }
                    }
                    Err(last)
                }
                Geometry::Parity(parity) => self.read_parity(parity, pos, part, &read),
            }
        })
    }

    fn read_parity(
        &self,
        parity: &Parity,
        pos: u64,
        part: &mut [u8],
        read: &impl Fn(&Slot, u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        let chunk = parity.chunk();
        let number = pos.checked_div(chunk).ok_or_else(broken)?;
        let within = pos.checked_rem(chunk).ok_or_else(broken)?;
        let data = u64::try_from(parity.data()).map_err(|_| broken())?;
        let row = number.checked_div(data).ok_or_else(broken)?;
        let index =
            usize::try_from(number.checked_rem(data).ok_or_else(broken)?).map_err(|_| broken())?;
        let stripe = parity.stripe(row).ok_or_else(broken)?;
        let number = parity.data_slot(stripe, index).ok_or_else(broken)?;
        let at = row
            .checked_mul(chunk)
            .and_then(|start| start.checked_add(within))
            .ok_or_else(broken)?;
        match self.slot(number) {
            Some(slot) => read(slot, at, part),
            None => self.rebuild(parity, stripe, index, at, part, read),
        }
    }

    /// Fills `out` with the bytes of data chunk `want` of a stripe, from the members that are
    /// there: the first parity gives one missing chunk, both give two.
    fn rebuild(
        &self,
        parity: &Parity,
        stripe: Stripe,
        want: usize,
        at: u64,
        out: &mut [u8],
        read: &impl Fn(&Slot, u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        let n = out.len();
        let data = parity.data();
        let mut have: Vec<Option<Vec<u8>>> = Vec::with_capacity(data);
        let mut gone: Vec<usize> = Vec::new();
        let mut exps: Vec<u8> = Vec::with_capacity(data);
        for j in 0..data {
            let number = parity.data_slot(stripe, j).ok_or_else(broken)?;
            exps.push(parity.exponent(stripe, number).unwrap_or(0));
            if let Some(slot) = self.slot(number) {
                let mut buf = vec![0u8; n];
                read(slot, at, &mut buf)?;
                have.push(Some(buf));
            } else {
                gone.push(j);
                have.push(None);
            }
        }
        let fetch = |number: usize| -> Result<Option<Vec<u8>>> {
            match self.slot(number) {
                Some(slot) => {
                    let mut buf = vec![0u8; n];
                    read(slot, at, &mut buf)?;
                    Ok(Some(buf))
                }
                None => Ok(None),
            }
        };
        let p = fetch(stripe.p)?;
        let q = match stripe.q {
            Some(number) => fetch(number)?,
            None => None,
        };
        // The sum of the chunks that are there, plain and weighted by their power of 2.
        let mut plain = vec![0u8; n];
        let mut weighted = vec![0u8; n];
        for (chunk, exp) in have.iter().zip(&exps) {
            if let Some(chunk) = chunk {
                gf::xor(&mut plain, chunk);
                gf::mul_acc(&mut weighted, chunk, gf::pow2(*exp));
            }
        }
        let lost =
            || Error::unsupported("more of this stripe is missing than the parity can rebuild");
        match *gone.as_slice() {
            [x] if x == want => {
                if let Some(p) = p {
                    gf::xor(out, &p);
                    gf::xor(out, &plain);
                } else if let Some(q) = q {
                    // Q + weighted = 2^e * the lost chunk.
                    let ex = *exps.get(x).ok_or_else(broken)?;
                    let back = gf::inv(gf::pow2(ex)).ok_or_else(broken)?;
                    let mut acc = q;
                    gf::xor(&mut acc, &weighted);
                    gf::mul_acc(out, &acc, back);
                } else {
                    return Err(lost());
                }
            }
            [a, b] if a == want || b == want => {
                let (Some(p), Some(q)) = (p, q) else {
                    return Err(lost());
                };
                let ea = *exps.get(a).ok_or_else(broken)?;
                let eb = *exps.get(b).ok_or_else(broken)?;
                let (ga, gb) = (gf::pow2(ea), gf::pow2(eb));
                // pab = Da ^ Db; qab = ga*Da ^ gb*Db.
                let mut pab = p;
                gf::xor(&mut pab, &plain);
                let mut qab = q;
                gf::xor(&mut qab, &weighted);
                // Da = (qab ^ gb*pab) / (ga ^ gb).
                let mut da = qab;
                gf::mul_acc(&mut da, &pab, gb);
                gf::scale(&mut da, gf::inv(ga ^ gb).ok_or_else(broken)?);
                if want == a {
                    gf::xor(out, &da);
                } else {
                    gf::xor(out, &pab);
                    gf::xor(out, &da);
                }
            }
            _ => return Err(lost()),
        }
        Ok(())
    }
}

impl BlockSource for Raid {
    fn len(&self) -> u64 {
        self.geometry.len()
    }

    fn sector_size(&self) -> u32 {
        self.sector
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, false)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, true)
    }
}

impl BlockTarget for Raid {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        let Geometry::Copies(copies) = &self.geometry else {
            return Err(Error::unsupported("writing a parity array"));
        };
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(guard) = &self.guard {
            guard.before_write()?;
        }
        let result = self.pieces(offset, buf.len(), |pos, range| {
            let part = buf.get(range).ok_or_else(broken)?;
            // Every copy, in order: a cut leaves the first ones written, which the dirty mark
            // tells the kernel to resynchronise.
            for k in 0..copies.count() {
                let (number, at) = copies.place(pos, k).ok_or_else(broken)?;
                let target = self
                    .slot(number)
                    .and_then(|slot| slot.target.as_ref())
                    .ok_or_else(|| Error::unsupported("writing an array opened for reading"))?;
                target.write_at(at, part)?;
            }
            Ok(())
        });
        if result.is_err() {
            self.failed.store(true, Ordering::Relaxed);
        }
        result
    }

    /// Flushes every member, and remembers any failure: a later flush that succeeds does not
    /// bring back what the failed one lost, so the array stays marked dirty.
    fn flush(&self) -> Result<()> {
        let mut first = None;
        for slot in self.slots.iter().flatten() {
            if let Some(target) = &slot.target
                && let Err(error) = target.flush()
            {
                self.failed.store(true, Ordering::Relaxed);
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for Raid {
    fn drop(&mut self) {
        if let Some(guard) = &self.guard {
            let ok = self.flush().is_ok() && !self.failed.load(Ordering::Relaxed);
            guard.finish(ok);
        }
    }
}
