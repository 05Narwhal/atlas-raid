// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Members of arrays `mdadm` made, compared with what `mdadm --examine` says about them.
//!
//! The images are not kept in the repository. Point `DISK_ATLAS_MD_FIXTURES` at a folder holding
//! `<name>-<n>.img` and `<name>.examine.txt` for each array (`r1v12`, `r1v11`, `r1v10`,
//! `r1v090`, `r5v12`); without it the test does nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;
use atlas_fs_core::io::file::FileSource;
use atlas_raid::{Level, Role, State, Version, assemble, probe};

fn examine(text: &str, field: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix(field))
        .filter_map(|rest| rest.trim_start().strip_prefix(':'))
        .map(|value| value.trim().to_owned())
        .collect()
}

fn members(dir: &Path, name: &str) -> Vec<(atlas_raid::Member, Arc<dyn BlockSource>)> {
    (0..8)
        .map(|n| dir.join(format!("{name}-{n}.img")))
        .take_while(|path| path.exists())
        .map(|path| {
            let source: Arc<dyn BlockSource> = Arc::new(FileSource::open(&path).unwrap());
            let member = probe(&*source).unwrap().expect("a member");
            (member, source)
        })
        .collect()
}

#[test]
fn mdadm_arrays_match_what_mdadm_says() {
    let Ok(dir) = std::env::var("DISK_ATLAS_MD_FIXTURES").map(PathBuf::from) else {
        return;
    };
    for (name, version, level) in [
        ("r1v12", Version::V12, Level::Raid1),
        ("r1v11", Version::V11, Level::Raid1),
        ("r1v10", Version::V10, Level::Raid1),
        ("r1v090", Version::V090, Level::Raid1),
        ("r5v12", Version::V12, Level::Raid5),
    ] {
        let text = std::fs::read_to_string(dir.join(format!("{name}.examine.txt"))).unwrap();
        let members = members(&dir, name);
        assert!(members.len() >= 2, "{name}");
        let uuid_field = if version == Version::V090 {
            "UUID"
        } else {
            "Array UUID"
        };
        let uuids = examine(&text, uuid_field);
        let events = examine(&text, "Events");
        assert_eq!(uuids.len(), members.len(), "{name}");
        for (index, (member, _)) in members.iter().enumerate() {
            assert_eq!(member.damage, None, "{name} {index}");
            assert_eq!(member.version, version, "{name}");
            assert_eq!(member.level, level, "{name}");
            // 0.90 appends "(local to host ...)" to the identifier.
            assert!(
                uuids[index].starts_with(&member.array.to_string()),
                "{name}"
            );
            assert_eq!(member.events.to_string(), events[index], "{name}");
            assert_eq!(
                member.role,
                Role::Active(u32::try_from(index).unwrap()),
                "{name}"
            );
        }
        if let [offset, ..] = examine(&text, "Data Offset").as_slice() {
            let sectors: u64 = offset.split_whitespace().next().unwrap().parse().unwrap();
            assert_eq!(members[0].0.data_offset, sectors * 512, "{name}");
        }

        let array = assemble(&members).unwrap();
        if level == Level::Raid1 {
            assert_eq!(array.state, State::Complete, "{name}");
            let source = array.source.as_ref().unwrap();
            // The size mdadm reports for the array (KiB), which is not the whole data area.
            let kib: u64 = examine(&text, "Array Size")[0]
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(source.len(), kib * 1024, "{name}");
            // Each leg alone reads the same: that is what a mirror is.
            let one = assemble(&members[1..]).unwrap();
            assert_eq!(one.state, State::Degraded, "{name}");
            let mut a = vec![0u8; 8192];
            let mut b = vec![0u8; 8192];
            source.read_at(0, &mut a).unwrap();
            one.source.unwrap().read_at(0, &mut b).unwrap();
            assert_eq!(a, b, "{name}");
            // An ext4 superblock at byte 1024 of the assembled array.
            assert_eq!(&a[1080..1082], &[0x53, 0xEF], "{name}");
        } else {
            assert_eq!(array.state, State::Degraded, "{name}");
            // This fixture was stopped before mdadm had rebuilt the third member (it records
            // `Recovery Offset : 0`), which must count as not in sync.
            assert_eq!((array.present, array.stale), (2, 1), "{name}");
            assert_eq!(members[2].0.recovered_to, Some(0), "{name}");
        }
    }
}
