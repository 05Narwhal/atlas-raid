# atlas-raid

Linux MD RAID (the arrays `mdadm` makes), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source: a whole disk, a
partition, or an image of either. Reads RAID 0, 1, 4, 5, 6 and 10 (a missing member rebuilt from
parity or read from its copy); writes RAID 0, 1 and 10 through to the members.

- `probe` finds a member's superblock (0.90, 1.0, 1.1 or 1.2) and describes it. Superblocks
  0.90 and 1.0 sit at the end of a device, so a RAID 1 member starts with the filesystem itself:
  treat anything `probe` returns as a member, never as that filesystem.
- `assemble` puts members of one array together, leaving out stale, rebuilding and damaged
  ones, and says what is missing. Every layout `mdadm` makes is read, complete or degraded (one
  member gone for RAID 4 and 5, two for RAID 6, any number for a mirror or RAID 10 while a
  copy of everything remains); an array that cannot be read says why.
- `assemble_writable` is the same with the members open for writing. `Array::target` is set
  only for a complete, cleanly shut down RAID 0, 1 or 10 with no journal and no second disk
  claiming a member's place.
  RAID 1 and 10 are marked dirty in every member's superblock before the first write and clean
  after the flush (dropping the last handle), so a power cut leaves an array Linux resynchronises
  rather than copies that differ in silence. An internal write-intent bitmap has every bit set
  for as long, then gets its own bits back: after a cut Linux resynchronises the whole array, not
  only the chunks written.

The layouts follow the public RAID superblock descriptions and H. Peter Anvin's "The mathematics
of RAID-6", and were checked against arrays made by `mdadm` 4.6 (53 of them, byte for byte against
what the kernel read). No kernel or mdadm source was read.

## Quick start

Give it every disk you have, as `atlas-fs-core` block sources.

```rust,no_run
use std::collections::BTreeMap;
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;

fn arrays(disks: Vec<Arc<dyn BlockSource>>) -> atlas_fs_core::error::Result<()> {
    let mut groups = BTreeMap::new();
    for disk in disks {
        if let Some(member) = atlas_raid::probe(disk.as_ref())? {
            groups.entry(member.array.to_string()).or_insert_with(Vec::new).push((member, disk));
        }
    }
    for members in groups.values() {
        let array = atlas_raid::assemble(members)?;
        match &array.source {
            Some(source) => println!("{}: {} bytes", array.name, source.len()),
            None => println!("{}: {:?}", array.name, array.why_unreadable),
        }
    }
    Ok(())
}
```

## Capabilities

<!-- capabilities:md-raid -->
**Linux MD RAID** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | generated images (`test:every_level_reads_like_the_kernel_complete_and_degraded`): RAID 0, 1, 4, 5, 6 and 10, every layout mdadm makes, byte for byte against what the kernel read from 53 mdadm-made arrays, with every single member left out (every pair for RAID 6 and 10); a parity array that was not shut down cleanly is not rebuilt; reshaping, journals not yet replayed and unknown features are refused | - |
| Multi-device | generated images (`test:mdadm_arrays_match_what_mdadm_says`): superblocks 0.90, 1.0, 1.1 and 1.2; members grouped by array, stale and rebuilding members left out, degraded arrays named | - |
| Check | generated images (`test:damaged_superblocks_stay_members_but_take_no_part`): superblock checksums, slot, size and chunk bounds, stale and rebuilding members | - |
| Overwrite | - | generated images (`test:random_writes_match_a_model_and_touch_only_the_data_areas`): RAID 0, 1 and 10 of a complete, clean array with no journal; array bytes go into the data areas only; RAID 1 and 10 are marked dirty (superblocks, all members alike) before the first write and clean after the flush, and every bit of an internal write-intent bitmap is set for as long, so a cut is resynchronised whole by Linux; the kernel's own check finds no mismatch; parity arrays, journals and bitmaps of another version (clustered) stay read only |
<!-- /capabilities:md-raid -->

## Licence

MIT OR Apache-2.0, at your option.
