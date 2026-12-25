// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Linux MD RAID (mdadm): finding a member's superblock and assembling an array from its
//! members, on any [`BlockSource`](atlas_fs_core::io::block::BlockSource). RAID 0, 1, 4, 5, 6
//! and 10 are read, degraded too; RAID 0, 1 and 10 can be written.
//!
//! The layouts follow the public "RAID superblock formats" description on the Linux RAID wiki
//! and were checked against arrays made by `mdadm`; no kernel or mdadm source was read.
//!
//! - [`probe`] says whether a device or partition is a member. A member must never be mounted as
//!   a plain filesystem: superblocks 0.90 and 1.0 sit at the end, so a mirror leg starts with the
//!   filesystem itself, and writing to one leg would corrupt the array.
//! - [`assemble`] puts members of one array together and names what is missing or wrong.
//! - [`assemble_writable`] does the same with the members open for writing.
//!
//! The guide below covers each topic.
#![doc = include_str!("../docs/guide.md")]
// On-disk values are hostile: no unchecked arithmetic, casts or indexing. CI denies warnings, so
// each lint is also the clippy gate. Unit tests are exempt.
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used
)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unwrap_used
    )
)]

mod array;
mod bitmap;
mod capabilities;
mod dirty;
mod geometry;
mod gf;
mod layout;
mod superblock;

/// Hand-built members, for tests here and in callers.
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

pub use array::{Array, State, assemble, assemble_writable};
pub use capabilities::CAPABILITIES;
pub use superblock::{Level, Member, Role, Uuid, Version, probe};
