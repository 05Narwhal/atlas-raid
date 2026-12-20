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

use crate::superblock::{Member, block_len, set_state};

/// What runs around writes to the members.
pub(crate) trait Guard: Send + Sync {
    /// Before the first write goes out; does nothing after the first call.
    fn before_write(&self) -> Result<()>;
    /// After the last write, flushed. `ok` is false when a write failed: the array stays dirty.
    fn finish(&self, ok: bool);
}

/// The superblocks of the members of one array.
pub(crate) struct Superblocks {
    members: Vec<(Member, Arc<dyn BlockTarget>)>,
    dirty: Mutex<bool>,
}

impl Superblocks {
    pub(crate) fn new(members: Vec<(Member, Arc<dyn BlockTarget>)>) -> Self {
        Self {
            members,
            dirty: Mutex::new(false),
        }
    }

    /// Sets every member's state, all or none: the old blocks are put back when one write fails.
    fn apply(&self, clean: bool) -> Result<()> {
        let mut changes = Vec::new();
        for (member, target) in &self.members {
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
        let mut dirty = self.dirty.lock().unwrap_or_else(PoisonError::into_inner);
        if !*dirty {
            self.apply(false)?;
            *dirty = true;
        }
        Ok(())
    }

    fn finish(&self, ok: bool) {
        let mut dirty = self.dirty.lock().unwrap_or_else(PoisonError::into_inner);
        if *dirty && ok && self.apply(true).is_ok() {
            *dirty = false;
        }
    }
}
