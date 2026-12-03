//! The file system service (DECISIONS.md, 028): Strata (`strata`) on the
//! block device behind handle 2, and files and directories as handles
//! (protocol: `userlib::files`).
//!
//! Every handle a client holds is a sending end of our endpoint, minted by
//! us with a badge that names the node and the rights. The kernel hands us
//! that badge with every call – the only thing we trust about the caller.
//! So a client reaches exactly what it was given handles to, and what lies
//! below: opening a name inside a directory mints a new handle with at
//! most the directory's rights. When a node is removed, every handle to it
//! is revoked.
//!
//! Every change is one Strata commit; the reply comes after it. With a
//! real disk below, a reply will mean "it is on the disk".
//!
//! Handles: 0 = log, 1 = our endpoint (receive), 2 = the disk driver.

#![no_std]
#![no_main]

extern crate alloc;

mod disk;

use alloc::string::String;
use core::fmt::Write;
use disk::DeviceDisk;
use strata::{FileSystem, Kind};
use userlib::block::BlockDevice;
use userlib::files::{self, RIGHT_READ, RIGHT_WRITE, RIGHTS_ALL};
use userlib::{Attach, Error, Handle, Received, ReceivedMemory, abi, exit, println};
use userlib::{mint, receive, reply, revoke, set_log};

const LOG: Handle = Handle(0);
const REQUESTS: Handle = Handle(1);
const DISK: Handle = Handle(2);

type Fs = FileSystem<DeviceDisk>;

/// What a reply carries.
struct Answer {
    words: [u64; 4],
    /// A new handle, moved to the caller.
    handle: Option<Handle>,
}

impl Answer {
    fn words(words: [u64; 4]) -> Self {
        Self {
            words,
            handle: None,
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    set_log(LOG);
    let disk = match DeviceDisk::new(BlockDevice(DISK)) {
        Ok(disk) => disk,
        Err(error) => {
            println!("No disk: {error:?}");
            exit(1)
        }
    };
    let mut fs = match FileSystem::mount(disk) {
        Ok(fs) => fs,
        Err(error) => {
            println!("Cannot mount the disk: {error:?}");
            exit(2)
        }
    };
    println!(
        "Mounted Strata, version {}: {} of {} blocks free.",
        fs.generation(),
        fs.free_blocks(),
        fs.block_count()
    );
    loop {
        let Ok(mut request) = receive(REQUESTS) else {
            continue;
        };
        let Some(answer) = request.reply.take() else {
            continue;
        };
        let result = serve(&mut fs, &mut request);
        let _ = match result {
            Ok(Answer {
                words,
                handle: Some(handle),
            }) => reply(answer, Attach::MoveHandle(handle), words),
            Ok(Answer {
                words,
                handle: None,
            }) => reply(answer, Attach::Nothing, words),
            Err(error) => reply(answer, Attach::Nothing, [error.0, 0, 0, 0]),
        };
    }
}

fn serve(fs: &mut Fs, request: &mut Received) -> Result<Answer, Error> {
    let node = files::node_of(request.badge);
    let rights = files::rights_of(request.badge);
    if !fs.exists(node) {
        return Err(Error(abi::ERROR_NOT_FOUND)); // removed; its handles are revoked
    }
    let need = |right: u64| {
        if rights & right == right {
            Ok(())
        } else {
            Err(Error(abi::ERROR_DENIED))
        }
    };
    let [operation, first, second, _] = request.words;
    match operation {
        files::INFO => {
            let kind = kind_word(fs.kind(node).map_err(failed)?);
            Ok(Answer::words([0, kind, fs.size(node).map_err(failed)?, 0]))
        }
        files::LIST => {
            need(RIGHT_READ)?;
            let mut text = String::new();
            for entry in fs.list(node).map_err(failed)? {
                let tag = if entry.kind == Kind::Directory {
                    'd'
                } else {
                    'f'
                };
                let size = fs.size(entry.id).map_err(failed)?;
                let _ = writeln!(text, "{tag} {size} {}", entry.name());
            }
            let into = exclusive(request)?;
            let Some(into) = into.get_mut(..text.len()) else {
                return Ok(Answer::words([
                    abi::ERROR_TOO_LONG,
                    text.len() as u64,
                    0,
                    0,
                ]));
            };
            into.copy_from_slice(text.as_bytes());
            Ok(Answer::words([0, text.len() as u64, 0, 0]))
        }
        files::OPEN => {
            need(RIGHT_READ)?;
            let wanted = second & RIGHTS_ALL;
            need(wanted)?;
            let entry = fs.find(node, name(request, first)?).map_err(failed)?;
            let size = fs.size(entry.id).map_err(failed)?;
            opened(entry.id, wanted, kind_word(entry.kind), size)
        }
        files::CREATE => {
            need(RIGHT_WRITE)?;
            let kind = match second {
                files::KIND_FILE => Kind::File,
                files::KIND_DIRECTORY => Kind::Directory,
                _ => return Err(Error(abi::ERROR_BAD_ARGUMENT)),
            };
            let id = fs
                .create(node, name(request, first)?, kind)
                .map_err(failed)?;
            opened(id, rights, second, 0)
        }
        files::REMOVE => {
            need(RIGHT_WRITE)?;
            let name = name(request, first)?;
            let id = fs.find(node, name).map_err(failed)?.id;
            fs.remove(node, name).map_err(failed)?;
            for rights in 1..=RIGHTS_ALL {
                let _ = revoke(REQUESTS, files::badge(id, rights));
            }
            Ok(Answer::words([0; 4]))
        }
        files::READ => {
            need(RIGHT_READ)?;
            let into = exclusive(request)?;
            let length = (second as usize).min(into.len());
            let read = fs.read(node, first, &mut into[..length]).map_err(failed)?;
            Ok(Answer::words([0, read as u64, 0, 0]))
        }
        files::WRITE => {
            need(RIGHT_WRITE)?;
            let data = lent(request)?;
            let data = data
                .get(..second as usize)
                .ok_or(Error(abi::ERROR_TOO_LONG))?;
            fs.write(node, first, data).map_err(failed)?;
            Ok(Answer::words([0; 4]))
        }
        files::CLEAR => {
            need(RIGHT_WRITE)?;
            fs.clear(node).map_err(failed)?;
            Ok(Answer::words([0; 4]))
        }
        _ => Err(Error(abi::ERROR_UNKNOWN_CALL)),
    }
}

/// A new handle to `id` with `rights`, for the caller.
fn opened(id: u64, rights: u64, kind: u64, size: u64) -> Result<Answer, Error> {
    let handle = mint(REQUESTS, files::badge(id, rights))?;
    Ok(Answer {
        words: [0, kind, size, 0],
        handle: Some(handle),
    })
}

fn kind_word(kind: Kind) -> u64 {
    match kind {
        Kind::File => files::KIND_FILE,
        Kind::Directory => files::KIND_DIRECTORY,
    }
}

/// Memory lent to us, `&` or `&mut`.
fn lent(request: &Received) -> Result<&[u8], Error> {
    match &request.memory {
        Some(ReceivedMemory::Shared(memory) | ReceivedMemory::Exclusive(memory)) => {
            Ok(memory.bytes())
        }
        _ => Err(Error(abi::ERROR_BAD_MODE)),
    }
}

/// Memory lent to us `&mut`, to fill.
fn exclusive(request: &mut Received) -> Result<&mut [u8], Error> {
    match &mut request.memory {
        Some(ReceivedMemory::Exclusive(memory)) => {
            memory.bytes_mut().ok_or(Error(abi::ERROR_BAD_MODE))
        }
        _ => Err(Error(abi::ERROR_BAD_MODE)),
    }
}

/// The name in the lent memory, `length` bytes.
fn name(request: &Received, length: u64) -> Result<&str, Error> {
    let bytes = lent(request)?
        .get(..length as usize)
        .ok_or(Error(abi::ERROR_TOO_LONG))?;
    core::str::from_utf8(bytes).map_err(|_| Error(abi::ERROR_NOT_UTF8))
}

/// Strata's errors, as the protocol says them.
fn failed(error: strata::Error) -> Error {
    Error(match error {
        strata::Error::NotFound => abi::ERROR_NOT_FOUND,
        strata::Error::Exists => abi::ERROR_EXISTS,
        strata::Error::NotADirectory | strata::Error::NotAFile => abi::ERROR_WRONG_KIND,
        strata::Error::NotEmpty => abi::ERROR_NOT_EMPTY,
        strata::Error::BadName => abi::ERROR_BAD_ARGUMENT,
        strata::Error::NoSpace => abi::ERROR_NO_SPACE,
        strata::Error::NoFileSystem | strata::Error::Corrupt | strata::Error::Disk => {
            abi::ERROR_DISK
        }
    })
}
