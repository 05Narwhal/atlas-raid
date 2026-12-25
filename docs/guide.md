## Finding members

[`probe`] says whether a device, partition or image belongs to an array. `Ok(None)` means it does not. An error means only that reading failed.

**A member must never be mounted as a file system or written as one.** Superblocks 0.90 and 1.0 sit at the end of a device, so a RAID 1 member starts with the file system itself. Writing to one member puts the copies out of step. Treat anything `probe` returns as a member.

```rust,no_run
use std::path::Path;

use atlas_fs_core::io::file::FileSource;

# fn main() -> Result<(), atlas_fs_core::error::Error> {
let source = FileSource::open(Path::new("disk.img"))?;
if let Some(member) = atlas_raid::probe(&source)? {
    println!("{} of array {} ({})", member.level.label(), member.array, member.name);
    println!("role {:?}, update count {}", member.role, member.events);
    if let Some(why) = member.damage {
        println!("damaged: {why}");
    }
}
# Ok(())
# }
```

### Superblock versions

| [`Version`] | Where the superblock is |
|---|---|
| 1.1 | at the start |
| 1.2 | 4 KiB from the start |
| 1.0 | at least 8 KiB before the end |
| 0.90 | in the last whole 64 KiB block |

A 1.x superblock records its own position. One found anywhere else is not taken as this device's.

A [`Member`] gives the array's identifier and name, the level, layout and chunk size, the number of slots, this member's [`Role`], the update count and where the data lies. A superblock that does not hold up comes back with [`Member::damage`] set. Such a device is still a member, but takes no part in assembly.

## Assembling an array

[`assemble`] takes the members of one array and returns an [`Array`].

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockSource;
use atlas_raid::{Member, State};

fn show(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<()> {
    let array = atlas_raid::assemble(members)?;
    println!("{}: {} of {} slots, {} left out", array.name, array.present, array.slots, array.stale);
    match (&array.state, &array.source) {
        (State::Unreadable, _) => println!("{:?}", array.why_unreadable),
        (_, Some(source)) => println!("{} bytes", source.len()),
        _ => {}
    }
    Ok(())
}
```

All members must carry the same [`Member::array`]. `assemble` fails when there is no member, or they belong to different arrays.

### Which members are used

The intact superblock with the highest update count describes the array. A member is left out, and counted in [`Array::stale`], when:

- its update count is different;
- its level, slot count, chunk size or layout is different;
- the newest superblock does not list it, as when two halves ran apart;
- it is only partly rebuilt, or records bad blocks.

Spares, failed members and damaged superblocks are not used either. When two devices claim one slot, such as a disk and a copy of it, one is used and the array is not written.

[`Array::used`] gives the positions, in what you passed in, of the members that are read.

### State of an array

| [`State`] | Meaning |
|---|---|
| `Complete` | every slot is filled |
| `Degraded` | slots are empty, and the data can still be read |
| `Unreadable` | [`Array::why_unreadable`] says why; there is no [`Array::source`] |

The source is a [`BlockSource`](atlas_fs_core::io::block::BlockSource). Give it to a partition or file system reader.

## Levels and layouts

| Level | Read | Missing members allowed | Write |
|---|---|---|---|
| RAID 0 | yes | none | yes |
| RAID 1 | yes | all but one | yes |
| RAID 4 | yes | one | no |
| RAID 5 | yes | one | no |
| RAID 6 | yes | two | no |
| RAID 10 | yes | as long as every chunk keeps a copy | yes |
| linear and others | recognised, not read | | no |

A missing member of a parity array is rebuilt from the parity as you read. A mirror reads from any copy, and tries the next one when a read fails.

### Layouts

- **RAID 0:** members of unequal size too, with the original and alternate layouts. An array of unequal members that names neither is refused.
- **RAID 10:** near, far and offset.
- **RAID 4:** the layout `mdadm` makes.
- **RAID 5:** left and right, symmetric and asymmetric, parity first and parity last.
- **RAID 6:** those six, the same six with the second parity on the last member, and the three DDF layouts.

A layout outside this list is refused, never guessed. Chunks must be a power of two from 4 KiB to 1 GiB.

### Arrays that are not read

- one being reshaped;
- one whose superblock sets a feature this crate does not know;
- a degraded parity array that was not shut down cleanly, because its parity may not match the data;
- a parity array with a write journal that has not been replayed.

## Writing

[`assemble_writable`] takes the members as [`BlockTarget`](atlas_fs_core::io::block::BlockTarget)s. [`Array::target`] is set only when the array may be written. Otherwise [`Array::why_not_writable`] says why.

**You must have the members to yourself.** An array that the kernel has running must not be written this way.

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockTarget;
use atlas_raid::Member;

fn write(members: &[(Member, Arc<dyn BlockTarget>)]) -> Result<()> {
    let array = atlas_raid::assemble_writable(members)?;
    let Some(target) = &array.target else {
        println!("not writable: {:?}", array.why_not_writable);
        return Ok(());
    };
    target.write_at(0, &[0u8; 4096])?;
    target.flush()?;
    Ok(())
    // Dropping `array` marks it clean.
}
```

### What may be written

RAID 0, 1 and 10, when all of these hold:

- every member is present, in step and open for writing;
- the array was shut down cleanly;
- it has no write journal;
- no two devices claim the same slot;
- the superblocks were not written by a big-endian machine;
- the members have the same sector size;
- a write-intent bitmap, if there is one, is of the version `mdadm` makes on one host, is up to date and covers the whole array.

Parity arrays are read only.

### How a mirror is kept safe

Writes go only into the members' data areas. On RAID 1 and 10:

1. Before the first write, every bit of the write-intent bitmap is set, and every superblock is marked dirty.
2. Each write goes to every copy.
3. When the **last handle** to the array is dropped, the members are flushed. Then they are marked clean and the bitmap gets its old bits back.

After a power cut, Linux sees a dirty array and resynchronises all of it. If a write or a flush fails, the array stays marked dirty. `source` and `target` are handles too, so drop them all.

A RAID 0 has no second copy, so nothing is marked.

## Safety and limits

- **No `unsafe`.** The crate forbids it.
- **On-disk bytes are hostile.** Every size, offset and count is checked against the device before use.
- **Bounds.** Up to 1,920 slots. A write-intent bitmap of more than 1 MiB of bits is not written.
- **Parity read errors.** On RAID 4, 5 and 6, a read error from a member that is present is returned. It is not rebuilt from parity.
- **No management.** Arrays are not created, grown, reshaped or repaired, and nothing is resynchronised.
- **Tested** against 53 arrays made by `mdadm`, on image files, compared byte for byte with what the Linux kernel read. Physical disks have not been tested.

The layouts follow the public RAID superblock descriptions and H. Peter Anvin's "The mathematics of RAID-6". No kernel or `mdadm` source was read.

The `test-util` feature adds the `testing` module, which builds members by hand for your tests.

[`CAPABILITIES`] is the same information as data.
