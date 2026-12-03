//! Talking to a block device driver (DECISIONS.md, 028) – today `ramdisk`,
//! later a real disk's. Blocks are 4 KiB, a page each, so a run of blocks
//! is a memory object of that many pages, lent for the call.
//!
//! Message word 0 is the operation:
//! - `INFO`: reply word 1 = how many blocks the device has.
//! - `READ`: word 1 = first block, word 2 = how many; lend `&mut` memory of
//!   at least that many pages.
//! - `WRITE`: the same with memory lent `&`.
//! - `FLUSH`: returns once everything written is on the medium.
//!
//! Reply word 0 = 0 or an `abi::ERROR_*`.

use crate::ipc::{Attach, Error, Handle, call, check};
use crate::memory::Memory;

pub const INFO: u64 = 1;
pub const READ: u64 = 2;
pub const WRITE: u64 = 3;
pub const FLUSH: u64 = 4;

/// A sending end of a block device driver.
#[derive(Clone, Copy)]
pub struct BlockDevice(pub Handle);

impl BlockDevice {
    pub fn block_count(self) -> Result<u64, Error> {
        let reply = call(self.0, Attach::Nothing, [INFO, 0, 0, 0])?;
        check(reply.words[0])?;
        Ok(reply.words[1])
    }

    /// Reads `count` blocks from `first` on into the start of `into`.
    pub fn read(self, first: u64, count: u64, into: &mut Memory) -> Result<(), Error> {
        let reply = call(self.0, Attach::LendMut(into), [READ, first, count, 0])?;
        check(reply.words[0])
    }

    /// Writes `count` blocks from the start of `from` to `first` on.
    pub fn write(self, first: u64, count: u64, from: &Memory) -> Result<(), Error> {
        let reply = call(self.0, Attach::Lend(from), [WRITE, first, count, 0])?;
        check(reply.words[0])
    }

    pub fn flush(self) -> Result<(), Error> {
        let reply = call(self.0, Attach::Nothing, [FLUSH, 0, 0, 0])?;
        check(reply.words[0])
    }
}
