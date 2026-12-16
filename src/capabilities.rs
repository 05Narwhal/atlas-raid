// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data (Y5 A1). The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const MD_READ: &[Cell] = &[
    Cell::new(F::ReadData, L::Partial)
        .proof("test:mdadm_arrays_match_what_mdadm_says")
        .note("RAID 1 only; other levels are recognised and reported, not read"),
    Cell::new(F::MultiDevice, L::Partial)
        .proof("test:mdadm_arrays_match_what_mdadm_says")
        .note("superblocks 0.90, 1.0, 1.1 and 1.2; RAID 1 assembly, degraded too"),
    Cell::new(F::Check, L::GeneratedImages)
        .proof("test:damaged_superblocks_stay_members_but_take_no_part")
        .note("superblock checksums, slot and data bounds, stale and rebuilding members"),
];

const MD_WRITE: &[Cell] = &[Cell::new(F::Overwrite, L::NotSupported)];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] =
    &[
        Capabilities::new("md-raid", "Linux MD RAID", Kind::Layer, MD_READ, MD_WRITE)
            .crate_name("atlas-raid"),
    ];
