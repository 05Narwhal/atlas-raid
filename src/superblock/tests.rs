// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

use atlas_fs_core::io::block::MemSource;

use super::*;
use crate::testing::{Sb, UUID};

#[test]
fn each_version_is_found_where_it_sits() {
    for version in [Version::V11, Version::V12, Version::V10, Version::V090] {
        let image = Sb::new(version).image();
        let member = probe(&MemSource::new(image)).unwrap().unwrap();
        assert_eq!(member.version, version);
        assert_eq!(member.damage, None, "{version:?}");
        assert_eq!(member.array, Uuid(UUID));
        assert_eq!(member.level, Level::Raid1);
        assert_eq!(member.role, Role::Active(0));
        assert_eq!(member.raid_disks, 2);
        assert_eq!(member.events, 7);
    }
}

#[test]
fn a_superblock_that_names_another_sector_is_not_this_members() {
    // What a member partition's own 1.0 superblock looks like when read from the whole disk.
    let mut sb = Sb::new(Version::V10);
    sb.super_sector_offset = 8;
    assert_eq!(probe(&MemSource::new(sb.image())).unwrap(), None);
}

type Change = fn(&mut Sb);

#[test]
fn damaged_superblocks_stay_members_but_take_no_part() {
    let cases: [(&str, Change); 4] = [
        ("checksum", |sb| sb.corrupt_checksum = true),
        ("table", |sb| sb.max_dev = u32::MAX),
        ("slot", |sb| sb.role = 9),
        ("data", |sb| sb.data_sectors = u64::MAX),
    ];
    for (name, change) in cases {
        let mut sb = Sb::new(Version::V12);
        change(&mut sb);
        let member = probe(&MemSource::new(sb.image())).unwrap().unwrap();
        assert!(member.damage.is_some(), "{name}");
    }
}

#[test]
fn hostile_and_short_input_is_ignored_without_panicking() {
    for len in [0, 1, 511, 4096, 8192, 65536, 131_072] {
        assert_eq!(probe(&MemSource::new(vec![0u8; len])).unwrap(), None);
        assert!(probe(&MemSource::new(vec![0xFF; len])).unwrap().is_none());
    }
    // The magic alone, with nothing else believable.
    let mut bytes = vec![0u8; 8192];
    bytes[4096..4100].copy_from_slice(&MAGIC.to_le_bytes());
    assert_eq!(probe(&MemSource::new(bytes)).unwrap(), None);
}
