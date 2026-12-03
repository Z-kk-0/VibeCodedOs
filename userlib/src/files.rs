//! Files and directories, as handles from the `fs` service (DECISIONS.md,
//! 028).
//!
//! There are no paths to ask for. A program holds handles to the
//! directories it was given and can reach only what lies below them – a
//! directory handle has no way up. Every handle is a sending end of the
//! service's endpoint whose badge says which node it is and what it may do
//! (`RIGHT_*`); the kernel delivers the badge with every call, so nobody
//! can claim another node or more rights. Opening a child never gives more
//! rights than the directory had. A removed node's id is never reused:
//! handles to it just fail.
//!
//! Message word 0 is the operation. Names and data travel in memory lent
//! for the call; reply word 0 = 0 or an `abi::ERROR_*`.
//! - On a directory: `LIST` (lend `&mut`; reply word 1 = bytes written, or
//!   `ERROR_TOO_LONG` with the bytes needed in word 1 – lines of
//!   `<f|d> <size> <name>`), `OPEN` (name lent `&`, word 1 = its length,
//!   word 2 = the rights wanted; reply: the handle, word 1 = `KIND_*`,
//!   word 2 = size), `CREATE` (the same, word 2 = the `KIND_*`), `REMOVE`.
//! - On a file: `READ` (lend `&mut`, word 1 = offset, word 2 = at most how
//!   many bytes; reply word 1 = how many), `WRITE` (lend `&`, word 1 =
//!   offset, word 2 = length), `CLEAR` (empty it).
//! - On both: `INFO` – reply word 1 = `KIND_*`, word 2 = size.
//!
//! Every change is one commit (`strata`): after a crash it happened
//! completely or not at all.

use crate::ipc::{Attach, Error, Handle, call, check, drop_handle};
use crate::memory::Memory;
use crate::program::program_new;
use alloc::string::String;
use alloc::vec::Vec;

pub const LIST: u64 = 1;
pub const OPEN: u64 = 2;
pub const CREATE: u64 = 3;
pub const REMOVE: u64 = 4;
pub const READ: u64 = 5;
pub const WRITE: u64 = 6;
pub const CLEAR: u64 = 7;
pub const INFO: u64 = 8;

pub const KIND_FILE: u64 = 1;
pub const KIND_DIRECTORY: u64 = 2;

pub const RIGHT_READ: u64 = 1;
pub const RIGHT_WRITE: u64 = 2;
pub const RIGHTS_ALL: u64 = RIGHT_READ | RIGHT_WRITE;

/// The root directory's node.
pub const ROOT: u64 = 1;
const NODE_BITS: u32 = 56;

/// A handle's badge: the node in the low 56 bits, the rights above.
pub fn badge(node: u64, rights: u64) -> u64 {
    node | rights << NODE_BITS
}

pub fn node_of(badge: u64) -> u64 {
    badge & ((1 << NODE_BITS) - 1)
}

pub fn rights_of(badge: u64) -> u64 {
    badge >> NODE_BITS
}

/// A directory handle. Dropping it gives the handle up.
pub struct Directory(pub Handle);

/// A file handle.
pub struct File(pub Handle);

/// One line of a listing.
pub struct Listed {
    pub name: String,
    pub is_directory: bool,
    pub size: u64,
}

impl Directory {
    pub fn handle(&self) -> Handle {
        self.0
    }

    /// The handle, without the duty to give it up – for passing it on.
    pub fn into_handle(self) -> Handle {
        let handle = self.0;
        core::mem::forget(self);
        handle
    }

    pub fn open_directory(&self, name: &str, rights: u64) -> Result<Directory, Error> {
        let (handle, kind) = self.named(OPEN, name, rights)?;
        expect_kind(handle, kind, KIND_DIRECTORY).map(Directory)
    }

    pub fn open_file(&self, name: &str, rights: u64) -> Result<File, Error> {
        let (handle, kind) = self.named(OPEN, name, rights)?;
        expect_kind(handle, kind, KIND_FILE).map(File)
    }

    /// A new, empty file; the handle has this directory's rights.
    pub fn create_file(&self, name: &str) -> Result<File, Error> {
        self.named(CREATE, name, KIND_FILE)
            .map(|(handle, _)| File(handle))
    }

    pub fn create_directory(&self, name: &str) -> Result<Directory, Error> {
        self.named(CREATE, name, KIND_DIRECTORY)
            .map(|(handle, _)| Directory(handle))
    }

    /// Removes a file or an empty directory.
    pub fn remove(&self, name: &str) -> Result<(), Error> {
        let page = name_page(name)?;
        let reply = call(
            self.0,
            Attach::Lend(&page),
            [REMOVE, name.len() as u64, 0, 0],
        )?;
        check(reply.words[0])
    }

    /// What is in it, in the order it was made.
    pub fn list(&self) -> Result<Vec<Listed>, Error> {
        let mut pages = 1;
        loop {
            let mut memory = Memory::new(pages)?;
            let reply = call(self.0, Attach::LendMut(&mut memory), [LIST, 0, 0, 0])?;
            match reply.words[0] {
                0 => return Ok(parse_listing(&memory.bytes()[..reply.words[1] as usize])),
                abi::ERROR_TOO_LONG => pages = reply.words[1].div_ceil(abi::PAGE_SIZE),
                error => return Err(Error(error)),
            }
        }
    }

    /// OPEN or CREATE `name`: the new handle and the node's kind.
    fn named(&self, operation: u64, name: &str, word: u64) -> Result<(Handle, u64), Error> {
        let page = name_page(name)?;
        let reply = call(
            self.0,
            Attach::Lend(&page),
            [operation, name.len() as u64, word, 0],
        )?;
        check(reply.words[0])?;
        let handle = reply.handle.ok_or(Error(abi::ERROR_WRONG_KIND))?;
        Ok((handle, reply.words[1]))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        drop_handle(self.0);
    }
}

impl File {
    pub fn size(&self) -> Result<u64, Error> {
        let reply = call(self.0, Attach::Nothing, [INFO, 0, 0, 0])?;
        check(reply.words[0])?;
        Ok(reply.words[2])
    }

    /// Reads at most `length` bytes from `offset` into the start of `into`;
    /// returns how many there were.
    pub fn read(&self, offset: u64, into: &mut Memory, length: usize) -> Result<usize, Error> {
        let words = [READ, offset, length as u64, 0];
        let reply = call(self.0, Attach::LendMut(into), words)?;
        check(reply.words[0])?;
        Ok(reply.words[1] as usize)
    }

    /// Writes the first `length` bytes of `from` at `offset`.
    pub fn write(&self, offset: u64, from: &Memory, length: usize) -> Result<(), Error> {
        let reply = call(
            self.0,
            Attach::Lend(from),
            [WRITE, offset, length as u64, 0],
        )?;
        check(reply.words[0])
    }

    pub fn clear(&self) -> Result<(), Error> {
        let reply = call(self.0, Attach::Nothing, [CLEAR, 0, 0, 0])?;
        check(reply.words[0])
    }

    /// The whole file, in memory of its own, and its length.
    pub fn read_all(&self) -> Result<(Memory, usize), Error> {
        let size = self.size()? as usize;
        let pages = (size as u64).div_ceil(abi::PAGE_SIZE).max(1);
        let mut memory = Memory::new(pages)?;
        let length = self.read(0, &mut memory, size)?;
        Ok((memory, length))
    }
}

impl Drop for File {
    fn drop(&mut self) {
        drop_handle(self.0);
    }
}

/// The program file `name` in `directory`, made a `Program` handle the
/// kernel can start (`spawn`). The kernel calls it `name` too.
pub fn load_program(directory: &Directory, name: &str) -> Result<Handle, Error> {
    let file = directory.open_file(name, RIGHT_READ)?;
    let (memory, length) = file.read_all()?;
    program_new(memory, length, name)
}

fn expect_kind(handle: Handle, kind: u64, wanted: u64) -> Result<Handle, Error> {
    if kind == wanted {
        return Ok(handle);
    }
    drop_handle(handle);
    Err(Error(abi::ERROR_WRONG_KIND))
}

fn name_page(name: &str) -> Result<Memory, Error> {
    let mut page = Memory::new(1)?;
    let bytes = name.as_bytes();
    if bytes.len() > page.len() {
        return Err(Error(abi::ERROR_TOO_LONG));
    }
    page.bytes_mut()[..bytes.len()].copy_from_slice(bytes);
    Ok(page)
}

fn parse_listing(text: &[u8]) -> Vec<Listed> {
    let text = core::str::from_utf8(text).unwrap_or("");
    text.lines()
        .filter_map(|line| {
            let (kind, rest) = line.split_once(' ')?;
            let (size, name) = rest.split_once(' ')?;
            Some(Listed {
                name: String::from(name),
                is_directory: kind == "d",
                size: size.parse().ok()?,
            })
        })
        .collect()
}
