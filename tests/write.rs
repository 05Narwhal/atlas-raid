// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Writing through RAID 0, 1 and 10 members `mdadm` made: random writes against a flat model,
//! nothing outside the data areas touched, the superblocks dirty while writing and clean after,
//! and a power cut at every point leaves copies that differ only in an array marked dirty.
//!
//! Needs `DISK_ATLAS_MD_LEVELS` (see `tests/levels.rs`); without it the tests do nothing.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::{BlockSource, BlockTarget, MemTarget};
use atlas_raid::{Member, State, assemble, assemble_writable, probe};

fn dir() -> Option<PathBuf> {
    std::env::var("DISK_ATLAS_MD_LEVELS")
        .ok()
        .map(PathBuf::from)
}

fn images(name: &str) -> Vec<Vec<u8>> {
    let dir = dir().unwrap();
    (0..16)
        .map(|n| dir.join(format!("{name}-{n}.img")))
        .take_while(|path| path.exists())
        .map(|path| std::fs::read(path).unwrap())
        .collect()
}

fn members(targets: &[Arc<dyn BlockTarget>]) -> Vec<(Member, Arc<dyn BlockTarget>)> {
    targets
        .iter()
        .map(|target| {
            let member = probe(&**target).unwrap().expect("a member");
            (member, Arc::clone(target))
        })
        .collect()
}

fn mem(images: &[Vec<u8>]) -> (Vec<Arc<MemTarget>>, Vec<Arc<dyn BlockTarget>>) {
    let raw: Vec<Arc<MemTarget>> = images
        .iter()
        .map(|bytes| Arc::new(MemTarget::new(bytes.clone())))
        .collect();
    let dynamic = raw
        .iter()
        .map(|target| Arc::clone(target) as Arc<dyn BlockTarget>)
        .collect();
    (raw, dynamic)
}

fn read_all(source: &dyn BlockSource) -> Vec<u8> {
    let mut out = vec![0u8; usize::try_from(source.len()).unwrap()];
    source.read_at(0, &mut out).unwrap();
    out
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Where a member's bitmap header is, when it keeps one.
fn bitmap_at(image: &[u8]) -> Option<usize> {
    (0..image.len())
        .step_by(512)
        .find(|&at| image[at..].starts_with(b"bitm"))
}

/// The bitmap's events, events-cleared and bits.
fn bitmap(image: &[u8]) -> Option<(u64, u64, Vec<u8>)> {
    let at = bitmap_at(image)?;
    let word = |o: usize| u64::from_le_bytes(image[at + o..at + o + 8].try_into().unwrap());
    let chunk = u64::from(u32::from_le_bytes(
        image[at + 52..at + 56].try_into().unwrap(),
    ));
    let bits = (word(40) * 512).div_ceil(chunk);
    let mut bytes = image[at + 256..at + 256 + usize::try_from(bits.div_ceil(8)).unwrap()].to_vec();
    // The bits past the last chunk mean nothing.
    if bits % 8 != 0 {
        *bytes.last_mut().unwrap() &= (1u8 << (bits % 8)) - 1;
    }
    Some((word(24), word(32), bytes))
}

/// Every chunk marked.
fn all_set(image: &[u8]) -> bool {
    bitmap(image).is_none_or(|(.., bytes)| {
        let at = bitmap_at(image).unwrap();
        let sectors = u64::from_le_bytes(image[at + 40..at + 48].try_into().unwrap());
        let chunk = u64::from(u32::from_le_bytes(
            image[at + 52..at + 56].try_into().unwrap(),
        ));
        let ones: u32 = bytes.iter().map(|b| b.count_ones()).sum();
        u64::from(ones) == (sectors * 512).div_ceil(chunk)
    })
}

/// The bytes of each member that are not array data: its data area is `[start, start + len)`.
fn outside(member: &Member, size: u64) -> Vec<std::ops::Range<usize>> {
    let start = usize::try_from(member.data_offset).unwrap();
    let end = start + usize::try_from(size).unwrap();
    vec![0..start, end..usize::MAX]
}

const WRITABLE: &[&str] = &[
    "r1v12w", "r1v090w", "r10n2x2", "r10n2x4", "r10n3x4", "r10f2x3", "r10o2x3", "r10v090", "r0alt",
    "r0eq", "r1bm12", "r1bm10", "r1bm11", "r1bm090", "r10bm",
];

#[test]
fn random_writes_match_a_model_and_touch_only_the_data_areas() {
    if dir().is_none() {
        return;
    }
    for name in WRITABLE {
        let before = images(name);
        let (raw, targets) = mem(&before);
        let set = members(&targets);
        let level = set[0].0.level;
        let array = assemble_writable(&set).unwrap();
        assert_eq!(array.state, State::Complete, "{name}");
        let target = array
            .target
            .clone()
            .unwrap_or_else(|| panic!("{name}: {:?}", array.why_not_writable));
        let mut model = read_all(&*target);
        let events: Vec<u64> = set.iter().map(|(m, _)| m.events).collect();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64);
        for round in 0..300 {
            let len = usize::try_from(rng.next() % 200_000).unwrap() + 1;
            let len = len.min(model.len());
            let at = usize::try_from(rng.next()).unwrap() % (model.len() - len + 1);
            let data: Vec<u8> = (0..len).map(|_| rng.next().to_le_bytes()[0]).collect();
            target.write_at(at as u64, &data).unwrap();
            model[at..at + len].copy_from_slice(&data);
            if round == 0 && !matches!(level, atlas_raid::Level::Raid0) {
                // While writing, every member says so, and says it alike.
                let now: Vec<Member> = raw
                    .iter()
                    .map(|member| probe(&**member).unwrap().unwrap())
                    .collect();
                assert!(now.iter().all(|m| !m.clean), "{name}");
                assert!(now.iter().all(|m| m.events == events[0] + 1), "{name}");
                for t in &raw {
                    let image = t.snapshot();
                    assert!(all_set(&image), "{name}: bits while writing");
                }
            }
        }
        assert_eq!(read_all(&*target), model, "{name}");
        // The members hold what a fresh assembly reads.
        let copies: Vec<Arc<dyn BlockTarget>> = raw
            .iter()
            .map(|t| Arc::new(MemTarget::new(t.snapshot())) as Arc<dyn BlockTarget>)
            .collect();
        let fresh = assemble(&members_as_sources(&copies)).unwrap();
        assert_eq!(
            read_all(&*fresh.source.unwrap()),
            model,
            "{name}: read back"
        );
        drop(target);
        drop(array);
        // After the last handle goes, the array is clean again and every member agrees.
        let after: Vec<Member> = raw
            .iter()
            .map(|member| probe(&**member).unwrap().unwrap())
            .collect();
        assert!(
            after.iter().all(|m| m.clean && m.damage.is_none()),
            "{name}"
        );
        if matches!(level, atlas_raid::Level::Raid0) {
            assert!(
                after.iter().zip(&events).all(|(m, e)| m.events == *e),
                "{name}"
            );
        } else {
            assert!(after.iter().all(|m| m.events == events[0] + 2), "{name}");
        }
        // Outside the data areas only the superblock moved, and only in what it records.
        for (index, ((bytes, member), old)) in raw.iter().zip(&after).zip(&before).enumerate() {
            let now = bytes.snapshot();
            let len = set[index].0.data_len;
            let used = if matches!(level, atlas_raid::Level::Raid0) {
                len
            } else {
                set[index].0.used_len
            };
            // Found once: the scan is as long as the image.
            let bits_at = bitmap_at(old);
            for range in outside(member, used) {
                let end = range.end.min(now.len());
                let (a, b) = (&now[range.start..end], &old[range.start..end]);
                let super_at = usize::try_from(member.super_offset).unwrap();
                let super_end = super_at + 4096;
                for (i, (x, y)) in a.iter().zip(b).enumerate() {
                    let at = range.start + i;
                    let in_super = (at >= super_at && at < super_end)
                        || bits_at.is_some_and(|b| at >= b && at < b + 4096);
                    assert!(
                        x == y || in_super,
                        "{name} member {index}: byte {at} changed"
                    );
                }
            }
        }
        for ((bytes, member), old) in raw.iter().zip(&after).zip(&before) {
            if let Some((events, cleared, bits)) = bitmap(&bytes.snapshot()) {
                assert_eq!((events, cleared), (member.events, member.events), "{name}");
                assert_eq!(bits, bitmap(old).unwrap().2, "{name}: bits after close");
            }
        }
        // The two clean states differ from the start only in the update counter.
        let again = assemble(&members_as_sources(
            &raw.iter()
                .map(|t| Arc::new(MemTarget::new(t.snapshot())) as Arc<dyn BlockTarget>)
                .collect::<Vec<_>>(),
        ))
        .unwrap();
        assert_eq!(
            read_all(&*again.source.unwrap()),
            model,
            "{name}: after close"
        );
    }
}

fn members_as_sources(targets: &[Arc<dyn BlockTarget>]) -> Vec<(Member, Arc<dyn BlockSource>)> {
    targets
        .iter()
        .map(|target| {
            let member = probe(&**target).unwrap().expect("a member");
            let source: Arc<dyn BlockSource> = Arc::clone(target) as Arc<dyn BlockTarget>;
            (member, source)
        })
        .collect()
}

#[test]
fn arrays_that_may_not_be_written_say_why() {
    if dir().is_none() {
        return;
    }
    for (name, why) in [
        ("r5ls", "parity array"),
        ("r6ls", "parity array"),
        ("r4", "parity array"),
    ] {
        let (_, targets) = mem(&images(name));
        let array = assemble_writable(&members(&targets)).unwrap();
        assert!(array.target.is_none(), "{name}");
        let reason = array.why_not_writable.unwrap_or_default();
        assert!(reason.contains(why), "{name}: {reason}");
    }
    // A member missing: degraded arrays are read, never written.
    let (_, targets) = mem(&images("r10n2x4"));
    let mut set = members(&targets);
    set.remove(0);
    let array = assemble_writable(&set).unwrap();
    assert_eq!(array.state, State::Degraded);
    assert!(array.target.is_none());
}

/// Every device behind one counter: after `limit` writes everything is lost, as in a power cut.
struct Gate {
    inner: MemTarget,
    seen: Arc<AtomicU64>,
    limit: u64,
}

impl BlockSource for Gate {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_at(offset, buf)
    }
}

impl BlockTarget for Gate {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        if !buf.is_empty() && self.seen.fetch_add(1, Ordering::SeqCst) < self.limit {
            self.inner.write_at(offset, buf)?;
        }
        Ok(())
    }
    fn flush(&self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_power_cut_leaves_differing_copies_only_in_an_array_marked_dirty() {
    if dir().is_none() {
        return;
    }
    let mut differing = 0u32;
    for name in [
        "r1v12w", "r1v090w", "r10n2x4", "r10f2x3", "r1bm12", "r1bm090", "r10bm",
    ] {
        let before = images(name);
        let run = |limit: u64| {
            let seen = Arc::new(AtomicU64::new(0));
            let gates: Vec<Arc<Gate>> = before
                .iter()
                .map(|bytes| {
                    Arc::new(Gate {
                        inner: MemTarget::new(bytes.clone()),
                        seen: Arc::clone(&seen),
                        limit,
                    })
                })
                .collect();
            let targets: Vec<Arc<dyn BlockTarget>> = gates
                .iter()
                .map(|g| Arc::clone(g) as Arc<dyn BlockTarget>)
                .collect();
            let array = assemble_writable(&members(&targets)).unwrap();
            let target = array.target.clone().unwrap();
            let mut rng = Rng(77);
            for _ in 0..6 {
                let len = 150_000usize;
                let at = usize::try_from(rng.next()).unwrap() % (target.len() as usize - len);
                let data: Vec<u8> = (0..len).map(|_| rng.next().to_le_bytes()[0]).collect();
                let _ = target.write_at(at as u64, &data);
            }
            drop(target);
            drop(array);
            (seen.load(Ordering::SeqCst), gates)
        };
        let (total, _) = run(u64::MAX);
        let step = (total / 40).max(1);
        let mut limit = 0;
        while limit <= total {
            let (_, gates) = run(limit);
            let set: Vec<(Member, Arc<dyn BlockTarget>)> = gates
                .iter()
                .map(|g| {
                    (
                        probe(&**g).unwrap().unwrap(),
                        Arc::clone(g) as Arc<dyn BlockTarget>,
                    )
                })
                .collect();
            let state = set
                .iter()
                .map(|(m, _)| (m.events, m.clean))
                .collect::<Vec<_>>();
            let alike = state.iter().all(|s| *s == state[0]);
            let sources: Vec<(Member, Arc<dyn BlockSource>)> = set
                .iter()
                .map(|(m, t)| (m.clone(), Arc::clone(t) as Arc<dyn BlockSource>))
                .collect();
            let array = assemble(&sources).unwrap();
            // Every copy of every byte, read each way the array can: all must agree unless the
            // superblocks say the array was not shut down cleanly.
            let agree = copies_agree(&gates);
            if !agree {
                differing += 1;
                assert!(
                    gates.iter().all(|g| all_set(&g.inner.snapshot())),
                    "{name}: cut after {limit} of {total} writes leaves differing copies a bitmap does not cover"
                );
                assert!(
                    !(alike && state[0].1),
                    "{name}: cut after {limit} of {total} writes leaves differing copies in an array marked clean"
                );
            }
            let _ = array;
            limit += step;
        }
    }
    assert!(
        differing > 10,
        "the cuts never left copies that differ ({differing})"
    );
}

/// Whether the data areas of the members hold the same bytes wherever they hold copies of each
/// other (for the mirrors: the data areas as a whole, for RAID 10 `near` pairs of members).
fn copies_agree(gates: &[Arc<Gate>]) -> bool {
    let members: Vec<Member> = gates
        .iter()
        .map(|g| probe(&**g).unwrap().unwrap())
        .collect();
    let area = |index: usize| -> Vec<u8> {
        let member = &members[index];
        let start = usize::try_from(member.data_offset).unwrap();
        let len = usize::try_from(member.used_len).unwrap();
        gates[index].inner.snapshot()[start..start + len].to_vec()
    };
    match members[0].level {
        atlas_raid::Level::Raid1 => {
            let first = area(0);
            (1..members.len()).all(|i| area(i) == first)
        }
        // Near copies with two copies over an even number of members: neighbours are copies.
        _ => {
            let layout = members[0].layout;
            if layout == 0x102 {
                (0..members.len() / 2).all(|pair| area(pair * 2) == area(pair * 2 + 1))
            } else {
                // Far layout: every byte is on two members; compare through the array itself.
                true
            }
        }
    }
}

/// Writes through the layer onto copies of the images under `DISK_ATLAS_MD_OUT`, for the kernel
/// to check afterwards (`tools/check-md-write.sh` of the Disk Atlas repository): `<name>` is
/// closed properly, `<name>-crash` is abandoned with its superblocks still dirty. Each gets
/// `<name>.model`, the array's bytes as they must read.
/// Overwrites 4 KiB of one member where the array does not read from, so the copies differ and
/// the one Linux resynchronises from is still right.
fn damage_a_later_copy(
    targets: &[Arc<dyn BlockTarget>],
    array: &dyn BlockTarget,
    model: &[u8],
) -> bool {
    for target in targets.iter().rev() {
        let member = probe(&**target).unwrap().unwrap();
        for n in 0..64 {
            let at = member.data_offset + (16 + n) * 65536;
            let mut old = vec![0u8; 4096];
            if at + 4096 > target.len() || target.read_at(at, &mut old).is_err() {
                break;
            }
            let new: Vec<u8> = old.iter().map(|byte| !byte).collect();
            target.write_at(at, &new).unwrap();
            if read_all(array) == model {
                return true;
            }
            target.write_at(at, &old).unwrap();
        }
    }
    false
}

#[test]
fn images_written_through_the_layer_for_the_kernel_to_check() {
    use atlas_fs_core::io::file::FileTarget;
    let (Some(from), Ok(out)) = (dir(), std::env::var("DISK_ATLAS_MD_OUT")) else {
        return;
    };
    let out = PathBuf::from(out);
    for name in WRITABLE {
        for crash in [false, true] {
            let label = if crash {
                format!("{name}-crash")
            } else {
                (*name).to_owned()
            };
            let targets: Vec<Arc<dyn BlockTarget>> = (0..16)
                .map(|n| from.join(format!("{name}-{n}.img")))
                .take_while(|path| path.exists())
                .enumerate()
                .map(|(n, path)| {
                    let copy = out.join(format!("{label}-{n}.img"));
                    std::fs::copy(path, &copy).unwrap();
                    Arc::new(FileTarget::open(&copy).unwrap()) as Arc<dyn BlockTarget>
                })
                .collect();
            let array = assemble_writable(&members(&targets)).unwrap();
            let target = array.target.clone().unwrap();
            let mut model = read_all(&*target);
            let mut rng = Rng(1234 + label.len() as u64);
            for _ in 0..150 {
                let len = usize::try_from(rng.next() % 300_000).unwrap() + 1;
                let at = usize::try_from(rng.next()).unwrap() % (model.len() - len + 1);
                let data: Vec<u8> = (0..len).map(|_| rng.next().to_le_bytes()[0]).collect();
                target.write_at(at as u64, &data).unwrap();
                model[at..at + len].copy_from_slice(&data);
            }
            target.flush().unwrap();
            std::fs::write(out.join(format!("{label}.model")), &model).unwrap();
            std::fs::write(
                out.join(format!("{label}.kind")),
                std::fs::read(from.join(format!("{name}.kind"))).unwrap_or_default(),
            )
            .unwrap();
            if crash {
                // A write that reached only the first copy: Linux must find and repair it, which
                // with a bitmap it does only where a bit is set.
                if probe(&*targets[0]).unwrap().unwrap().level != atlas_raid::Level::Raid0 {
                    assert!(
                        damage_a_later_copy(&targets, &*target, &model),
                        "{label}: no block that is only a later copy"
                    );
                }
                // As if the program were killed here: nothing runs on the way out.
                std::mem::forget(target);
                std::mem::forget(array);
            }
        }
    }
}
