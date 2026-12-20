// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Marking an array dirty while it is written (filled in with the writer).

use atlas_fs_core::error::Result;

/// What runs around writes to the members.
pub(crate) trait Guard: Send + Sync {
    /// Before the first write goes out; does nothing after the first call.
    fn before_write(&self) -> Result<()>;
}
