// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Marking an array dirty while it is written. A mirror or a striped mirror that is cut between
//! two copies holds copies that differ; an array whose superblocks say "clean" is never
//! resynchronised, one that says "dirty" is, so the superblocks are turned dirty before the first
//! byte of data goes out and clean again only once the data is flushed. Every member gets the
//! same change, so their update counters stay equal.

use std::sync::{Arc, Mutex, PoisonError};

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::BlockTarget;

use crate::bitmap::Bitmap;
use crate::superblock::{Member, block_len, events_of, set_state};

/// What runs around writes to the members.
pub(crate) trait Guard: Send + Sync {
    /// Before the first write goes out; does nothing after the first call.
    fn before_write(&self) -> Result<()>;
    /// After the last write, flushed. `ok` is false when a write failed: the array stays dirty.
    fn finish(&self, ok: bool);
}

/// One member of a written array: its superblock and, where the array keeps one, its bitmap.
pub(crate) struct Marked {
    pub(crate) member: Member,
    pub(crate) target: Arc<dyn BlockTarget>,
    pub(crate) bitmap: Option<Bitmap>,
}

/// The bitmap blocks as they were before the array was marked, one for each member.
type Saved = Vec<Option<Vec<u8>>>;

/// The superblocks and bitmaps of the members of one array.
pub(crate) struct Superblocks {
    members: Vec<Marked>,
    /// Set while the array is marked as being written.
    marked: Mutex<Option<Saved>>,
}

impl Superblocks {
    pub(crate) fn new(members: Vec<Marked>) -> Self {
        Self {
            members,
            marked: Mutex::new(None),
        }
    }

    /// The update count in one member's superblock now.
    fn events(member: &Marked) -> Result<u64> {
        let at = member.member.super_offset;
        let mut block = vec![0u8; block_len(member.target.len(), at)];
        member.target.read_at(at, &mut block)?;
        events_of(member.member.version, &block)
            .ok_or_else(|| Error::unsupported("a superblock this crate cannot rewrite"))
    }

    /// Sets every bit of every bitmap, all or none, at the update count the superblocks are
    /// about to get. Returns what was there.
    fn set_bitmaps(&self) -> Result<Saved> {
        let mut saved = Saved::new();
        for member in &self.members {
            let Some(bitmap) = member.bitmap else {
                saved.push(None);
                continue;
            };
            let done = bitmap.read(&*member.target).and_then(|old| {
                let next = Self::events(member)?.saturating_add(1);
                let new = bitmap
                    .all_set(&old, next)
                    .ok_or_else(|| Error::unsupported("a bitmap this crate cannot rewrite"))?;
                saved.push(Some(old));
                bitmap.write(&*member.target, &new)
            });
            if let Err(error) = done {
                self.put_back(&saved);
                return Err(error);
            }
        }
        Ok(saved)
    }

    /// Best effort: a bit left set only makes Linux compare that chunk again.
    fn put_back(&self, saved: &[Option<Vec<u8>>]) {
        for (member, old) in self.members.iter().zip(saved) {
            if let (Some(bitmap), Some(old)) = (member.bitmap, old) {
                let _ = bitmap.write(&*member.target, old);
            }
        }
    }

    /// After the superblocks say clean: the bits as they were, at the new update count.
    fn settle_bitmaps(&self, saved: &[Option<Vec<u8>>]) {
        for (member, old) in self.members.iter().zip(saved) {
            if let (Some(bitmap), Some(old)) = (member.bitmap, old)
                && let Ok(events) = Self::events(member)
                && let Some(block) = Bitmap::settled(old, events)
            {
                let _ = bitmap.write(&*member.target, &block);
            }
        }
    }

    /// Sets every member's state, all or none: the old blocks are put back when one write fails.
    fn apply(&self, clean: bool) -> Result<()> {
        let mut changes = Vec::new();
        for Marked { member, target, .. } in &self.members {
            let len = block_len(target.len(), member.super_offset);
            let mut old = vec![0u8; len];
            target.read_at(member.super_offset, &mut old)?;
            let mut new = old.clone();
            set_state(member.version, &mut new, clean)
                .ok_or_else(|| Error::unsupported("a superblock this crate cannot rewrite"))?;
            changes.push((member.super_offset, target, old, new));
        }
        let mut done = 0usize;
        let mut failure = None;
        for (at, target, _, new) in &changes {
            let wrote = target.write_at(*at, new).and_then(|()| target.flush());
            if let Err(error) = wrote {
                failure = Some(error);
                break;
            }
            done = done.saturating_add(1);
        }
        match failure {
            None => Ok(()),
            Some(error) => {
                for (at, target, old, _) in changes.iter().take(done.saturating_add(1)) {
                    let _ = target.write_at(*at, old).and_then(|()| target.flush());
                }
                Err(error)
            }
        }
    }
}

impl Guard for Superblocks {
    fn before_write(&self) -> Result<()> {
        let mut marked = self.marked.lock().unwrap_or_else(PoisonError::into_inner);
        if marked.is_none() {
            // The bitmaps first: the superblocks never say dirty over bits that are clear.
            let saved = self.set_bitmaps()?;
            if let Err(error) = self.apply(false) {
                self.put_back(&saved);
                return Err(error);
            }
            *marked = Some(saved);
        }
        Ok(())
    }

    fn finish(&self, ok: bool) {
        let mut marked = self.marked.lock().unwrap_or_else(PoisonError::into_inner);
        if ok
            && let Some(saved) = marked.as_deref()
            && self.apply(true).is_ok()
        {
            self.settle_bitmaps(saved);
            *marked = None;
        }
    }
}
