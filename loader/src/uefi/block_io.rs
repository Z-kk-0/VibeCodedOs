//! The Block I/O protocol: read blocks of a disk, whatever drives it.
//! UEFI spec 2.10, §13.9.

use super::Status;
use super::configuration_table::Guid;
use core::ffi::c_void;

/// Spec §13.9, `EFI_BLOCK_IO_PROTOCOL_GUID`.
pub const BLOCK_IO_PROTOCOL: Guid = Guid {
    data1: 0x964e_5b21,
    data2: 0x6459,
    data3: 0x11d2,
    data4: [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
};

type Unused = *mut c_void;

#[repr(C)]
pub struct BlockIoProtocol {
    revision: u64,
    pub media: *const BlockIoMedia,
    reset: Unused,
    read_blocks: unsafe extern "efiapi" fn(
        this: *mut BlockIoProtocol,
        media_id: u32,
        lba: u64,
        buffer_size: usize,
        buffer: *mut c_void,
    ) -> Status,
    write_blocks: Unused,
    flush_blocks: Unused,
}

/// Spec §13.9, `EFI_BLOCK_IO_MEDIA` – only the fields of revision 1.
#[repr(C)]
pub struct BlockIoMedia {
    pub media_id: u32,
    pub removable_media: u8,
    pub media_present: u8,
    pub logical_partition: u8,
    pub read_only: u8,
    pub write_caching: u8,
    /// Bytes per block: 512 on most disks, 4096 on some.
    pub block_size: u32,
    pub io_align: u32,
    /// The last block's number: the disk has `last_block + 1` blocks.
    pub last_block: u64,
}

impl BlockIoProtocol {
    /// Reads whole blocks from `lba` on into `buffer` (a multiple of the
    /// block size long).
    ///
    /// # Safety
    /// `this` must be a protocol instance from the firmware, valid until
    /// `ExitBootServices`.
    pub unsafe fn read(this: *mut Self, lba: u64, buffer: &mut [u8]) -> Result<(), Status> {
        // SAFETY: by the caller's promise `this` and its media are valid;
        // the firmware writes at most `buffer.len()` bytes.
        unsafe {
            let media_id = (*(*this).media).media_id;
            ((*this).read_blocks)(
                this,
                media_id,
                lba,
                buffer.len(),
                buffer.as_mut_ptr().cast(),
            )
            .into_result()
        }
    }
}
