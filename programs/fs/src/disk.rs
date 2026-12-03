//! Strata's view of the block device: one block at a time, through a page
//! of ours that the driver borrows for each call.

use strata::{BLOCK_SIZE, Block, Disk, DiskError};
use userlib::block::BlockDevice;
use userlib::{Error, Memory};

pub struct DeviceDisk {
    device: BlockDevice,
    blocks: u64,
    page: Memory,
}

impl DeviceDisk {
    pub fn new(device: BlockDevice) -> Result<Self, Error> {
        Ok(Self {
            device,
            blocks: device.block_count()?,
            page: Memory::new(1)?,
        })
    }
}

impl Disk for DeviceDisk {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read(&mut self, block: u64, into: &mut Block) -> Result<(), DiskError> {
        self.device
            .read(block, 1, &mut self.page)
            .map_err(|_| DiskError)?;
        into.copy_from_slice(&self.page.bytes()[..BLOCK_SIZE]);
        Ok(())
    }

    fn write(&mut self, block: u64, from: &Block) -> Result<(), DiskError> {
        self.page.bytes_mut()[..BLOCK_SIZE].copy_from_slice(from);
        self.device
            .write(block, 1, &self.page)
            .map_err(|_| DiskError)
    }

    fn flush(&mut self) -> Result<(), DiskError> {
        self.device.flush().map_err(|_| DiskError)
    }
}
