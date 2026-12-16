# atlas-raid

Linux MD RAID (the arrays `mdadm` makes), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source: a whole disk, a
partition, or an image of either. **Read only.**

- `probe` finds a member's superblock (0.90, 1.0, 1.1 or 1.2) and describes it. Superblocks
  0.90 and 1.0 sit at the end of a device, so a RAID 1 member starts with the filesystem itself:
  treat anything `probe` returns as a member, never as that filesystem.
- `assemble` puts members of one array together, leaving out stale, rebuilding and damaged
  ones, and says what is missing. RAID 1 reads; the other levels are recognised.

The layouts follow the public RAID superblock descriptions and were checked against arrays made
by `mdadm` 4.6. No kernel or mdadm source was read.

## Capabilities

<!-- capabilities:md-raid -->
**Linux MD RAID** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | partial (`test:mdadm_arrays_match_what_mdadm_says`): RAID 1 only; other levels are recognised and reported, not read | - |
| Multi-device | partial (`test:mdadm_arrays_match_what_mdadm_says`): superblocks 0.90, 1.0, 1.1 and 1.2; RAID 1 assembly, degraded too | - |
| Check | generated images (`test:damaged_superblocks_stay_members_but_take_no_part`): superblock checksums, slot and data bounds, stale and rebuilding members | - |
| Overwrite | - | not supported |
<!-- /capabilities:md-raid -->

## Licence

MIT OR Apache-2.0, at your option.
