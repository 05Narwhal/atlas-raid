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
