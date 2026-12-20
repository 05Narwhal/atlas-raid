// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Every level and layout `mdadm` makes, read whole and with members left out, byte for byte
//! against what the kernel read from the same array.
//!
//! The images are not kept in the repository. Point `DISK_ATLAS_MD_LEVELS` at a folder holding,
//! for each array, `<name>-<n>.img`, `<name>.array` (the array device read by the kernel),
//! `<name>.size` and `<name>.kind` (level, layout, metadata, chunk, members); without it the
//! test does nothing. `tools/mk-md-levels.sh` of the Disk Atlas repository makes them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;
use atlas_fs_core::io::file::FileSource;
use atlas_raid::{Level, Member, State, assemble, probe};

type Set = Vec<(Member, Arc<dyn BlockSource>)>;

fn members(dir: &Path, name: &str) -> Set {
    (0..16)
        .map(|n| dir.join(format!("{name}-{n}.img")))
        .take_while(|path| path.exists())
        .map(|path| {
            let source: Arc<dyn BlockSource> = Arc::new(FileSource::open(&path).unwrap());
            let member = probe(&*source).unwrap().expect("a member");
            (member, source)
        })
        .collect()
}

fn read_all(source: &dyn BlockSource, pieces: u64) -> Vec<u8> {
    let mut out = vec![0u8; usize::try_from(source.len()).unwrap()];
    let mut at = 0usize;
    // Uneven pieces, so reads start and end inside chunks.
    while at < out.len() {
        let n = usize::try_from(pieces).unwrap().min(out.len() - at);
        source.read_at(at as u64, &mut out[at..at + n]).unwrap();
        at += n;
    }
    out
}

fn without(set: &Set, drop: &[usize]) -> Set {
    set.iter()
        .enumerate()
        .filter(|(index, _)| !drop.contains(index))
        .map(|(_, pair)| pair.clone())
        .collect()
}

#[test]
fn every_level_reads_like_the_kernel_complete_and_degraded() {
    let Ok(dir) = std::env::var("DISK_ATLAS_MD_LEVELS").map(PathBuf::from) else {
        return;
    };
    let only = std::env::var("DISK_ATLAS_MD_ONLY").ok();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".kind").map(str::to_owned)
        })
        .filter(|name| only.as_ref().is_none_or(|only| only == name))
        .collect();
    names.sort();
    assert!(!names.is_empty());
    let mut failures = Vec::new();
    for name in &names {
        let truth = std::fs::read(dir.join(format!("{name}.array"))).unwrap();
        let size: u64 = std::fs::read_to_string(dir.join(format!("{name}.size")))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let set = members(&dir, name);
        let array = assemble(&set).unwrap();
        if array.state != State::Complete || array.source.is_none() {
            failures.push(format!(
                "{name}: {:?} {:?}",
                array.state, array.why_unreadable
            ));
            continue;
        }
        let source = array.source.as_ref().unwrap();
        if source.len() != size || truth.len() as u64 != size {
            failures.push(format!("{name}: length {} not {size}", source.len()));
            continue;
        }
        for pieces in [1 << 20, 4099] {
            if read_all(&**source, pieces) != truth {
                failures.push(format!("{name}: contents differ (pieces of {pieces})"));
            }
        }
        // Members left out: whatever the array calls readable must read the same.
        let level = set[0].0.level;
        let count = set.len();
        let mut drops: Vec<Vec<usize>> = (0..count).map(|a| vec![a]).collect();
        if matches!(level, Level::Raid6 | Level::Raid10) {
            for a in 0..count {
                for b in a + 1..count {
                    drops.push(vec![a, b]);
                }
            }
        }
        for drop in drops {
            let rest = without(&set, &drop);
            if rest.is_empty() {
                continue;
            }
            let less = assemble(&rest).unwrap();
            let lost_data = match level {
                Level::Raid0 => true,
                Level::Raid1 => drop.len() >= count,
                Level::Raid4 | Level::Raid5 => drop.len() > 1,
                Level::Raid6 => drop.len() > 2,
                _ => false,
            };
            match (&less.source, lost_data) {
                (Some(_), true) => failures.push(format!("{name} -{drop:?}: read with data lost")),
                (None, false) if level != Level::Raid10 => failures.push(format!(
                    "{name} -{drop:?}: {}",
                    less.why_unreadable.clone().unwrap_or_default()
                )),
                (Some(source), _) => {
                    if less.state != State::Degraded {
                        failures.push(format!("{name} -{drop:?}: {:?}", less.state));
                    }
                    if read_all(&**source, 70001) != truth {
                        failures.push(format!("{name} -{drop:?}: degraded contents differ"));
                    }
                }
                (None, _) => {}
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
