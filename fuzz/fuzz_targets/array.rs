// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! A hostile array: the input says the level, layout, chunk, size, slots and state of each
//! member (all of them hostile numbers) and fills the data. Assemble it for reading and for
//! writing, read at the edges and across chunks, drop members, write, close.
#![no_main]

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockSource, BlockTarget, MemTarget};
use atlas_raid::testing::Sb;
use atlas_raid::{Version, assemble, assemble_writable, probe};
use libfuzzer_sys::fuzz_target;

fn take<const N: usize>(data: &mut &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let n = N.min(data.len());
    out[..n].copy_from_slice(&data[..n]);
    *data = &data[n..];
    out
}

fuzz_target!(|input: &[u8]| {
    let mut data = input;
    let [kind, count, missing, flags] = take::<4>(&mut data);
    let level = match kind % 8 {
        0 => 0,
        1 => 1,
        2 => 4,
        3 => 5,
        4 => 6,
        5 => 10,
        _ => u32::from_le_bytes(take::<4>(&mut data)),
    };
    let layout = u32::from_le_bytes(take::<4>(&mut data));
    let layout = if flags & 1 == 0 {
        layout & 0x1_01FF
    } else {
        layout
    };
    let chunk = [0, 4096, 8192, 65536, 12288][usize::from(flags >> 4) % 5];
    let chunk = if flags & 2 != 0 {
        u32::from_le_bytes(take::<4>(&mut data))
    } else {
        chunk
    };
    let disks = u32::from(count % 9) + u32::from(flags >> 7);
    let sectors = u64::from(u16::from_le_bytes(take::<2>(&mut data)) % 300);
    let version = [Version::V090, Version::V10, Version::V11, Version::V12][usize::from(kind >> 6)];
    let [bitmap_at] = take::<1>(&mut data);
    let patch = take::<4>(&mut data);
    let mut targets: Vec<(atlas_raid::Member, Arc<dyn BlockTarget>)> = Vec::new();
    for slot in 0..disks.min(8) {
        if missing & (1 << slot) != 0 {
            continue;
        }
        let mut sb = Sb::new(version);
        sb.level = level;
        sb.layout = layout;
        sb.chunk = chunk;
        sb.raid_disks = disks;
        sb.number = slot;
        sb.role = slot as u16;
        sb.device = [slot as u8 + 1; 16];
        sb.data_sectors = sectors;
        sb.clean = flags & 4 == 0;
        sb.fill = data
            .get(usize::try_from(slot).unwrap_or(0))
            .copied()
            .unwrap_or(0);
        // A write-intent bitmap, at a hostile place and with hostile header fields.
        sb.bitmap = (flags & 8 != 0).then(|| match bitmap_at {
            0..=199 => [8, -16, 1, 56, -8][usize::from(bitmap_at % 5)],
            _ => i32::from_le_bytes([patch[0], patch[1], patch[2], patch[3]]),
        });
        let mut image = sb.image();
        // The header starts a sector: scanning every byte made the fuzzer 17 times slower.
        let head = (0..image.len())
            .step_by(512)
            .find(|&at| image[at..].starts_with(b"bitm"));
        if let Some(head) = head {
            let at = head + usize::from(patch[0]) % 72;
            if let Some(slot) = image.get_mut(at..at + 3) {
                slot.copy_from_slice(&patch[1..4]);
            }
        }
        let target: Arc<dyn BlockTarget> = Arc::new(MemTarget::new(image));
        if let Ok(Some(member)) = probe(&*target) {
            targets.push((member, target));
        }
    }
    if targets.is_empty() {
        return;
    }
    let sources: Vec<(atlas_raid::Member, Arc<dyn BlockSource>)> = targets
        .iter()
        .map(|(m, t)| (m.clone(), Arc::clone(t) as Arc<dyn BlockSource>))
        .collect();
    if let Ok(array) = assemble(&sources)
        && let Some(source) = array.source
    {
        let len = source.len();
        let mut buf = vec![0u8; 9000];
        for at in [
            0,
            1,
            4095,
            4096,
            len.saturating_sub(9000),
            len.saturating_sub(1),
        ] {
            let _ = source.read_at(at, &mut buf);
        }
    }
    if let Ok(array) = assemble_writable(&targets)
        && let Some(target) = array.target.clone()
    {
        let len = target.len();
        let blob = [0xA5u8; 6000];
        for at in [
            0,
            4090,
            len / 2,
            len.saturating_sub(6000),
            len.saturating_sub(5),
        ] {
            let _ = target.write_at(at, &blob);
        }
        let _ = target.flush();
    }
});
