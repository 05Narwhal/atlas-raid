// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

use atlas_fs_core::io::block::MemSource;

use super::*;
use crate::superblock::{Version, probe};
use crate::testing::Sb;

fn member(slot: u32, change: impl FnOnce(&mut Sb)) -> (Member, Arc<dyn BlockSource>) {
    let mut sb = Sb::new(Version::V12);
    sb.number = slot;
    sb.role = slot as u16;
    sb.device = [slot as u8 + 1; 16];
    sb.fill = slot as u8 + 0x10;
    change(&mut sb);
    let source: Arc<dyn BlockSource> = Arc::new(MemSource::new(sb.image()));
    (probe(&*source).unwrap().unwrap(), source)
}

/// What a test does to a member before it is built.
type Change<'a> = &'a dyn Fn(&mut Sb);

fn first_byte(array: &Array) -> u8 {
    let mut byte = [0u8];
    array
        .source
        .as_ref()
        .unwrap()
        .read_at(0, &mut byte)
        .unwrap();
    byte[0]
}

#[test]
fn a_mirror_reads_and_reports_a_missing_member() {
    let both = assemble(&[member(0, |_| {}), member(1, |_| {})]).unwrap();
    assert_eq!(both.state, State::Complete);
    assert_eq!((both.present, both.missing()), (2, 0));

    let one = assemble(&[member(1, |_| {})]).unwrap();
    assert_eq!(one.state, State::Degraded);
    assert_eq!((one.present, one.missing()), (1, 1));
    assert_eq!(first_byte(&one), 0x11);
}

#[test]
fn a_member_that_missed_writes_or_is_rebuilding_is_not_read() {
    let stale = assemble(&[member(0, |sb| sb.events = 3), member(1, |_| {})]).unwrap();
    assert_eq!(
        (stale.state, stale.stale, stale.present),
        (State::Degraded, 1, 1)
    );
    assert_eq!(first_byte(&stale), 0x11);

    let rebuilding =
        assemble(&[member(0, |_| {}), member(1, |sb| sb.recovery = Some(10))]).unwrap();
    assert_eq!((rebuilding.present, rebuilding.stale), (1, 1));
}

#[test]
fn the_same_member_twice_counts_once_and_duplicate_slots_do_not_fill_two() {
    let same = assemble(&[member(0, |_| {}), member(0, |_| {})]).unwrap();
    assert_eq!((same.present, same.state), (1, State::Degraded));

    // Two different devices both claiming slot 0.
    let clash = assemble(&[member(0, |_| {}), member(0, |sb| sb.device = [9; 16])]).unwrap();
    assert_eq!(clash.present, 1);
}

#[test]
fn levels_that_cannot_be_read_say_so_and_bad_blocks_prefer_a_clean_leg() {
    let raid5 = assemble(&[member(0, |sb| sb.level = 5), member(1, |sb| sb.level = 5)]).unwrap();
    assert_eq!(raid5.state, State::Unreadable);
    assert!(raid5.source.is_none());

    let clean = assemble(&[member(0, |sb| sb.bad_blocks = true), member(1, |_| {})]).unwrap();
    assert_eq!(clean.used, vec![1]);
    let none = assemble(&[member(0, |sb| sb.bad_blocks = true)]).unwrap();
    assert_eq!(none.state, State::Unreadable);

    let reshaping = assemble(&[member(0, |sb| sb.reshaping = true)]).unwrap();
    assert_eq!(reshaping.state, State::Unreadable);
}

#[test]
fn members_of_different_arrays_are_refused() {
    let other = member(1, |sb| sb.array = [3; 16]);
    assert!(assemble(&[member(0, |_| {}), other]).is_err());
    assert!(assemble(&[]).is_err());
}

fn raid5(slot: u32, change: impl FnOnce(&mut Sb)) -> (Member, Arc<dyn BlockSource>) {
    member(slot, |sb| {
        sb.level = 5;
        sb.raid_disks = 3;
        sb.layout = 2;
        sb.chunk = 4096;
        change(sb);
    })
}

#[test]
fn a_hostile_size_chunk_or_layout_is_refused_not_read() {
    let three = |change: &dyn Fn(&mut Sb)| {
        assemble(&[
            raid5(0, |sb| change(sb)),
            raid5(1, |sb| change(sb)),
            raid5(2, |sb| change(sb)),
        ])
        .unwrap()
    };
    assert_eq!(three(&|_| {}).state, State::Complete);
    // A chunk that is not a power of two, or is absurd, and a layout nobody defined.
    assert_eq!(three(&|sb| sb.chunk = 4096 * 3).state, State::Unreadable);
    assert_eq!(three(&|sb| sb.chunk = 0).state, State::Unreadable);
    assert_eq!(three(&|sb| sb.layout = 77).state, State::Unreadable);
    // The newest member speaks for the array; the two behind it are left out.
    let array = assemble(&[
        raid5(0, |sb| sb.events = 9),
        raid5(1, |_| {}),
        raid5(2, |_| {}),
    ])
    .unwrap();
    assert_eq!((array.present, array.stale), (1, 2));
}

#[test]
fn a_degraded_parity_array_that_was_not_shut_down_cleanly_is_not_rebuilt() {
    let lost = |clean: bool| {
        assemble(&[
            raid5(0, |sb| sb.clean = clean),
            raid5(1, |sb| sb.clean = clean),
        ])
        .unwrap()
    };
    assert_eq!(lost(true).state, State::Degraded);
    let dirty = lost(false);
    assert_eq!(dirty.state, State::Unreadable);
    assert!(
        dirty
            .why_unreadable
            .unwrap()
            .contains("not shut down cleanly")
    );
    // Two of three gone loses data whatever the state.
    let one = assemble(&[raid5(0, |_| {})]).unwrap();
    assert_eq!(one.state, State::Unreadable);
}

#[test]
fn halves_that_ran_apart_to_the_same_count_are_not_both_used() {
    let array = assemble(&[
        member(0, |sb| sb.failed = vec![1]),
        member(1, |sb| sb.failed = vec![0]),
    ])
    .unwrap();
    assert_eq!(
        (array.state, array.present, array.stale),
        (State::Degraded, 1, 1)
    );
}

#[test]
fn a_copy_of_a_member_or_an_unclean_one_is_never_written() {
    use atlas_fs_core::io::block::{BlockTarget, MemTarget};
    let writable = |members: &[(u32, Change<'_>)]| {
        let members: Vec<(Member, Arc<dyn BlockTarget>)> = members
            .iter()
            .map(|(slot, change)| {
                let mut sb = Sb::new(Version::V12);
                sb.number = *slot;
                sb.role = *slot as u16;
                sb.device = [*slot as u8 + 1; 16];
                change(&mut sb);
                let target = Arc::new(MemTarget::new(sb.image()));
                (
                    probe(&*target).unwrap().unwrap(),
                    target as Arc<dyn BlockTarget>,
                )
            })
            .collect();
        assemble_writable(&members).unwrap()
    };
    let stripes = |sb: &mut Sb| {
        sb.level = 0;
        sb.chunk = 4096;
    };
    assert!(writable(&[(0, &stripes), (1, &stripes)]).target.is_some());
    let copied = writable(&[(0, &stripes), (1, &stripes), (1, &stripes)]);
    assert!(copied.target.is_none());
    assert!(copied.why_not_writable.unwrap().contains("same place"));

    // An old copy listed first does not push the current member out.
    let old = |sb: &mut Sb| sb.events = 3;
    let array = writable(&[(0, &old), (0, &|_| {}), (1, &|_| {})]);
    assert_eq!((array.present, array.state), (2, State::Complete));
    assert!(array.target.is_none());

    // Every member must say it was shut down cleanly, not only the newest.
    let unclean = writable(&[(0, &|sb| sb.clean = false), (1, &|_| {})]);
    assert!(unclean.target.is_none());
}

/// The 512 bytes at the bitmap header of a member built by [`Sb`].
fn bitmap_of(target: &dyn BlockSource) -> (usize, Vec<u8>) {
    let mut image = vec![0u8; usize::try_from(target.len()).unwrap()];
    target.read_at(0, &mut image).unwrap();
    let at = image.windows(4).position(|w| w == b"bitm").unwrap();
    (at, image[at..at + 512].to_vec())
}

fn mirror(
    version: Version,
    change: &dyn Fn(&mut Sb),
    patch: &dyn Fn(&mut Vec<u8>),
) -> (Vec<Arc<atlas_fs_core::io::block::MemTarget>>, Array) {
    use atlas_fs_core::io::block::{BlockTarget, MemTarget};
    let targets: Vec<Arc<MemTarget>> = (0..2u8)
        .map(|slot| {
            let mut sb = Sb::new(version);
            sb.number = slot.into();
            sb.role = slot.into();
            sb.device = [slot + 1; 16];
            sb.data_sectors = 128;
            sb.bitmap = Some(if version == Version::V10 { -16 } else { 8 });
            change(&mut sb);
            let mut image = sb.image();
            patch(&mut image);
            Arc::new(MemTarget::new(image))
        })
        .collect();
    let members: Vec<(Member, Arc<dyn BlockTarget>)> = targets
        .iter()
        .map(|t| {
            let member = probe(&**t).unwrap().unwrap();
            (member, Arc::clone(t) as Arc<dyn BlockTarget>)
        })
        .collect();
    let array = assemble_writable(&members).unwrap();
    (targets, array)
}

#[test]
fn a_bitmap_has_every_bit_set_while_written_and_gets_its_own_back() {
    for version in [Version::V090, Version::V10, Version::V11, Version::V12] {
        let (targets, array) = mirror(version, &|_| {}, &|_| {});
        let target = array.target.clone().unwrap_or_else(|| {
            panic!("{version:?}: {:?}", array.why_not_writable);
        });
        let before: Vec<Vec<u8>> = targets.iter().map(|t| bitmap_of(&**t).1).collect();
        target.write_at(0, &[9; 1024]).unwrap();
        let events = probe(&*targets[0]).unwrap().unwrap().events;
        for t in &targets {
            // 64 KiB in 4 KiB chunks: 16 bits.
            let head = bitmap_of(&**t).1;
            assert_eq!(head[256..258], [0xFF; 2], "{version:?}");
            assert_eq!(head[258], 0, "{version:?}");
            assert_eq!(head[24..32], events.to_le_bytes(), "{version:?}");
        }
        drop((target, array));
        for (t, before) in targets.iter().zip(&before) {
            let now = probe(&**t).unwrap().unwrap();
            assert!(now.clean && now.damage.is_none(), "{version:?}");
            let head = bitmap_of(&**t).1;
            assert_eq!(head[256..], before[256..], "{version:?}");
            assert_eq!(head[24..32], now.events.to_le_bytes(), "{version:?}");
            assert_eq!(head[32..40], now.events.to_le_bytes(), "{version:?}");
        }
    }
}

#[test]
fn a_bitmap_that_cannot_be_kept_in_step_leaves_the_array_read_only() {
    let header = |field: usize, value: &'static [u8]| {
        move |image: &mut Vec<u8>| {
            let at = image.windows(4).position(|w| w == b"bitm").unwrap();
            image[at + field..at + field + value.len()].copy_from_slice(value);
        }
    };
    for (what, field, value) in [
        ("magic", 0, &[0u8; 4][..]),
        ("version", 4, &[5, 0, 0, 0]),
        ("uuid", 8, &[0; 16]),
        ("events", 24, &[1, 0, 0, 0, 0, 0, 0, 0]),
        ("short", 40, &[1, 0, 0, 0, 0, 0, 0, 0]),
        ("huge", 40, &[0xFF; 8]),
        ("state", 48, &[2, 0, 0, 0]),
        ("chunk", 52, &[0; 4]),
        ("odd chunk", 52, &[1, 2, 0, 0]),
        ("cluster", 68, &[4, 0, 0, 0]),
    ] {
        let (targets, array) = mirror(Version::V12, &|_| {}, &header(field, value));
        let before: Vec<Vec<u8>> = targets.iter().map(|t| t.snapshot()).collect();
        assert!(array.target.is_none(), "{what}");
        let why = array.why_not_writable.expect(what);
        assert!(why.contains("write-intent bitmap"), "{what}: {why}");
        assert!(array.source.is_some(), "{what}: still read");
        assert!(targets.iter().zip(&before).all(|(t, b)| t.snapshot() == *b));
    }
    // A bitmap in the data, on the superblock, or nowhere on the member.
    for sectors in [56, 1, i32::MAX, i32::MIN] {
        let (_, array) = mirror(Version::V12, &|sb| sb.bitmap = Some(sectors), &|_| {});
        assert!(array.target.is_none(), "{sectors}");
    }
}

/// A target whose next flush fails when told to.
struct Flaky {
    inner: atlas_fs_core::io::block::MemTarget,
    fail: std::sync::atomic::AtomicBool,
}

impl BlockSource for Flaky {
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

impl atlas_fs_core::io::block::BlockTarget for Flaky {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        self.inner.write_at(offset, buf)
    }

    fn flush(&self) -> Result<()> {
        if self.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::unsupported("the flush failed"));
        }
        self.inner.flush()
    }
}

#[test]
fn a_flush_that_failed_once_leaves_the_array_marked_dirty() {
    use atlas_fs_core::io::block::{BlockTarget, MemTarget};
    let targets: Vec<Arc<Flaky>> = (0..2u8)
        .map(|slot| {
            let mut sb = Sb::new(Version::V12);
            sb.number = slot.into();
            sb.role = slot.into();
            sb.device = [slot + 1; 16];
            Arc::new(Flaky {
                inner: MemTarget::new(sb.image()),
                fail: false.into(),
            })
        })
        .collect();
    let members: Vec<(Member, Arc<dyn BlockTarget>)> = targets
        .iter()
        .map(|t| {
            let member = probe(&**t).unwrap().unwrap();
            (member, Arc::clone(t) as Arc<dyn BlockTarget>)
        })
        .collect();
    let array = assemble_writable(&members).unwrap();
    let target = array.target.clone().unwrap();
    target.write_at(0, &[1; 512]).unwrap();
    targets[1]
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(target.flush().is_err());
    drop((target, array));
    for t in &targets {
        assert!(!probe(&**t).unwrap().unwrap().clean);
    }
}

#[test]
fn only_arrays_of_plain_copies_that_are_whole_and_clean_may_be_written() {
    use atlas_fs_core::io::block::BlockTarget;
    let pair = |change: &dyn Fn(&mut Sb)| {
        let members: Vec<(Member, Arc<dyn BlockTarget>)> = (0..2)
            .map(|slot| {
                let mut sb = Sb::new(Version::V12);
                sb.number = slot;
                sb.role = slot as u16;
                sb.device = [slot as u8 + 1; 16];
                change(&mut sb);
                let source = Arc::new(atlas_fs_core::io::block::MemTarget::new(sb.image()));
                (
                    probe(&*source).unwrap().unwrap(),
                    source as Arc<dyn BlockTarget>,
                )
            })
            .collect();
        assemble_writable(&members).unwrap()
    };
    assert!(pair(&|_| {}).target.is_some());
    assert!(pair(&|sb| sb.clean = false).target.is_none());
    assert!(
        pair(&|sb| sb.clean = false)
            .why_not_writable
            .unwrap()
            .contains("not shut down cleanly")
    );
}
