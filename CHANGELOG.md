# Changelog

## Unreleased (26.2.0-a)

- MD superblocks 0.90, 1.0, 1.1 and 1.2, array grouping and degraded state.
- Reading RAID 0, 1, 4, 5, 6 and 10 with every layout `mdadm` makes, a missing member rebuilt
  from parity (two for RAID 6) or read from its copy.
- Writing RAID 0, 1 and 10; RAID 1 and 10 are marked dirty while written.
- Nothing is written when two disks claim the same place (a copy of a member), or when any member
  says the array was not shut down cleanly. A failed flush leaves the array marked dirty.
- Arrays with an internal write-intent bitmap are written too: every bit is set before the first
  write and the old bits come back after a clean end.
- A member the newest superblock does not list in its place counts as behind, so two halves that
  ran apart are not used together.
