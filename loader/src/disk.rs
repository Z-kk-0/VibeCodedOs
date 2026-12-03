//! Finding the file system disk and reading it into memory, whole
//! (DECISIONS.md, 028). The firmware already drives every disk it booted
//! from, so the loader asks it – Block I/O – instead of bringing a driver.
//! The kernel gets the copy as `boot_info::Ramdisk`; a driver in user space
//! serves its blocks. A real disk driver can take over later: the disk
//! keeps the very same format.

use crate::uefi::{BLOCK_IO_PROTOCOL, BlockIoProtocol, BootServices, MemoryType};
use boot_info::{PAGE_SIZE, Ramdisk};

/// The first bytes of a Strata superblock (`strata/src/layout.rs`). Either
/// of the two slots – blocks 0 and 1 – may be the valid one.
const MAGIC: [u8; 8] = *b"STRATA01";
const SLOTS: usize = 2;
/// Read in pieces of this size: some firmware drivers dislike huge reads.
const CHUNK: usize = 1 << 20;

pub type Error = &'static str;

/// The first disk with a Strata file system on it, in memory – or
/// `Ramdisk::NONE` if there is none (the system then runs without files).
pub fn load(boot_services: &BootServices) -> Result<Ramdisk, Error> {
    let scratch = boot_services
        .allocate_zeroed(MemoryType::LOADER_DATA, SLOTS * PAGE_SIZE as usize)
        .map_err(|_| "out of memory for reading disks")?;
    let mut found = None;
    boot_services.instances_of(BLOCK_IO_PROTOCOL, |protocol| {
        let protocol = protocol.cast::<BlockIoProtocol>();
        if found.is_none() && is_ours(protocol, scratch) {
            found = Some(protocol);
        }
    });
    let Some(protocol) = found else {
        return Ok(Ramdisk::NONE);
    };
    // SAFETY: `is_ours` checked that the media is there and readable.
    let media = unsafe { &*(*protocol).media };
    let block_size = u64::from(media.block_size);
    let size = (media.last_block + 1) * block_size / PAGE_SIZE * PAGE_SIZE;
    let memory = boot_services
        .allocate_zeroed(MemoryType::HEMATITE_RAMDISK, size as usize)
        .map_err(|_| "out of memory for the disk")?;
    for (index, chunk) in memory.chunks_mut(CHUNK).enumerate() {
        let lba = (index * CHUNK) as u64 / block_size;
        // SAFETY: a firmware protocol instance, valid until ExitBootServices.
        unsafe { BlockIoProtocol::read(protocol, lba, chunk) }
            .map_err(|_| "cannot read the disk")?;
    }
    Ok(Ramdisk {
        address: memory.as_ptr() as u64,
        size,
    })
}

/// Whether the disk behind `protocol` starts with a Strata superblock.
fn is_ours(protocol: *mut BlockIoProtocol, scratch: &mut [u8]) -> bool {
    // SAFETY: the firmware gave us this instance; its media pointer is
    // checked for null before use.
    let media = unsafe {
        if (*protocol).media.is_null() {
            return false;
        }
        &*(*protocol).media
    };
    let block_size = media.block_size as usize;
    let usable = media.media_present != 0
        && block_size > 0
        && (PAGE_SIZE as usize).is_multiple_of(block_size)
        && (media.last_block + 1) * block_size as u64 >= SLOTS as u64 * PAGE_SIZE;
    if !usable {
        return false;
    }
    // SAFETY: as above; `scratch` is a whole number of blocks long.
    if unsafe { BlockIoProtocol::read(protocol, 0, scratch) }.is_err() {
        return false;
    }
    scratch
        .chunks(PAGE_SIZE as usize)
        .any(|slot| slot[..MAGIC.len()] == MAGIC)
}
