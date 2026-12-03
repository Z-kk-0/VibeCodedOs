//! The ramdisk driver (DECISIONS.md, 028): the disk the loader read into
//! memory, served block by block (`userlib::block`).
//!
//! It owns the disk's memory – opened from the `Device` handle init moved
//! here, like `display` owns the screen – and nobody else can touch it.
//! Clients lend it pages: it copies blocks into them (`READ`) or out of
//! them (`WRITE`). The file system above can't tell this from a real disk
//! driver, which is the point: one can replace it later, and the disk keeps
//! its format. Until then, what is written lasts until the machine stops.
//!
//! Handles: 0 = log, 1 = its endpoint (receive), 2 = the disk (device).

#![no_std]
#![no_main]

use userlib::block::{FLUSH, INFO, READ, WRITE};
use userlib::{Attach, Error, Handle, Memory, Received, ReceivedMemory, abi, exit, println};
use userlib::{device, receive, reply, set_log};

const LOG: Handle = Handle(0);
const REQUESTS: Handle = Handle(1);
const DISK: Handle = Handle(2);
const BLOCK: usize = abi::PAGE_SIZE as usize;

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    set_log(LOG);
    let mut disk = match device::open(DISK) {
        Ok((memory, _)) => memory,
        Err(error) => {
            println!("No disk: {error:?}");
            exit(1)
        }
    };
    let blocks = (disk.len() / BLOCK) as u64;
    println!("Disk opened: {blocks} blocks of 4 KiB, in memory.");
    loop {
        let Ok(mut request) = receive(REQUESTS) else {
            continue;
        };
        let Some(answer) = request.reply.take() else {
            continue;
        };
        let words = match serve(&mut disk, &mut request) {
            Ok(words) => words,
            Err(error) => [error.0, 0, 0, 0],
        };
        let _ = reply(answer, Attach::Nothing, words);
    }
}

fn serve(disk: &mut Memory, request: &mut Received) -> Result<[u64; 4], Error> {
    let [operation, first, count, _] = request.words;
    match operation {
        INFO => Ok([0, (disk.len() / BLOCK) as u64, 0, 0]),
        FLUSH => Ok([0; 4]), // RAM: written is written
        READ | WRITE => {
            let range = blocks(disk, first, count)?;
            match (operation, &mut request.memory) {
                (READ, Some(ReceivedMemory::Exclusive(into))) => {
                    let into = into.bytes_mut().ok_or(Error(abi::ERROR_WRONG_KIND))?;
                    let into = into
                        .get_mut(..range.len())
                        .ok_or(Error(abi::ERROR_TOO_LONG))?;
                    into.copy_from_slice(&disk.bytes()[range]);
                }
                (WRITE, Some(ReceivedMemory::Shared(from) | ReceivedMemory::Exclusive(from))) => {
                    let from = from
                        .bytes()
                        .get(..range.len())
                        .ok_or(Error(abi::ERROR_TOO_LONG))?;
                    disk.bytes_mut()[range].copy_from_slice(from);
                }
                _ => return Err(Error(abi::ERROR_BAD_MODE)),
            }
            Ok([0; 4])
        }
        _ => Err(Error(abi::ERROR_UNKNOWN_CALL)),
    }
}

/// The bytes of blocks `first..first + count`, if the disk has them.
fn blocks(disk: &Memory, first: u64, count: u64) -> Result<core::ops::Range<usize>, Error> {
    let end = first
        .checked_add(count)
        .ok_or(Error(abi::ERROR_BAD_ARGUMENT))?;
    if end > (disk.len() / BLOCK) as u64 {
        return Err(Error(abi::ERROR_BAD_ARGUMENT));
    }
    Ok(first as usize * BLOCK..end as usize * BLOCK)
}
