# Changelog

## Unreleased (26.2.0-a)

- MD superblocks 0.90, 1.0, 1.1 and 1.2, array grouping and degraded state.
- Reading RAID 0, 1, 4, 5, 6 and 10 with every layout `mdadm` makes, a missing member rebuilt
  from parity (two for RAID 6) or read from its copy.
- Writing RAID 0, 1 and 10; RAID 1 and 10 are marked dirty while written.
