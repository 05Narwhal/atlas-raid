// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data (Y5 A1). The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const MD_READ: &[Cell] = &[
    Cell::new(F::ReadData, L::GeneratedImages)
        .proof("test:every_level_reads_like_the_kernel_complete_and_degraded")
        .note("RAID 0, 1, 4, 5, 6 and 10, every layout mdadm makes, byte for byte against what the kernel read from 53 mdadm-made arrays, with every single member left out (every pair for RAID 6 and 10); a parity array that was not shut down cleanly is not rebuilt; reshaping, journals not yet replayed and unknown features are refused"),
    Cell::new(F::MultiDevice, L::GeneratedImages)
        .proof("test:mdadm_arrays_match_what_mdadm_says")
        .note("superblocks 0.90, 1.0, 1.1 and 1.2; members grouped by array, stale and rebuilding members left out, degraded arrays named"),
    Cell::new(F::Check, L::GeneratedImages)
        .proof("test:damaged_superblocks_stay_members_but_take_no_part")
        .note("superblock checksums, slot, size and chunk bounds, stale and rebuilding members"),
];

const MD_WRITE: &[Cell] = &[Cell::new(F::Overwrite, L::GeneratedImages)
    .proof("test:random_writes_match_a_model_and_touch_only_the_data_areas")
    .note("RAID 0, 1 and 10 of a complete, clean array with no journal; array bytes go into the data areas only; RAID 1 and 10 are marked dirty (superblocks, all members alike) before the first write and clean after the flush, and every bit of an internal write-intent bitmap is set for as long, so a cut is resynchronised whole by Linux; the kernel's own check finds no mismatch; parity arrays, journals and bitmaps of another version (clustered) stay read only")];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] =
    &[
        Capabilities::new("md-raid", "Linux MD RAID", Kind::Layer, MD_READ, MD_WRITE)
            .crate_name("atlas-raid"),
    ];
