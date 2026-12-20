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
