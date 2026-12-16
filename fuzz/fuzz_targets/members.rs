// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Arbitrary bytes as one member and as two members of an array: probe, assemble and read.
#![no_main]

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockSource, MemSource};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let (first, second) = data.split_at(data.len() / 2);
    let members: Vec<_> = [data, first, second]
        .into_iter()
        .filter_map(|bytes| {
            let source: Arc<dyn BlockSource> = Arc::new(MemSource::new(bytes.to_vec()));
            let member = atlas_raid::probe(&*source).ok()??;
            Some((member, source))
        })
        .collect();
    if let Ok(array) = atlas_raid::assemble(&members)
        && let Some(source) = array.source
    {
        let mut buf = vec![0u8; 512];
        let _ = source.read_at(source.len().saturating_sub(512), &mut buf);
        let _ = source.read_at(0, &mut buf);
    }
});
