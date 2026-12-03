//! What the blocks on disk look like. Every number is little-endian.
//!
//! ```text
//! block 0, 1   superblock slots – the newer valid one is the file system
//! block 2..    nodes, index blocks and data blocks, in any order
//! ```
//!
//! A *node* is a file or a directory: one block with a header and the
//! pointers to its contents. Its pointers form a radix tree of `depth`
//! levels of index blocks above the data blocks, so small files cost one
//! block plus their data, and big ones grow a level at a time. Pointer 0
//! means "nothing here": a hole that reads as zeros (block 0 is a
//! superblock, never a node's content).
//!
//! A directory's contents are `ENTRY_SIZE`-byte entries, one per child,
//! without gaps.

use crate::{BLOCK_SIZE, Block, Error};

/// First 8 bytes of a valid superblock.
pub const MAGIC: [u8; 8] = *b"STRATA01";
pub const SUPERBLOCK_SLOTS: u64 = 2;
/// First 4 bytes of every node block.
pub const NODE_MAGIC: [u8; 4] = *b"NODE";
const NODE_HEADER: usize = 32;
/// Pointers in a node block, after its header.
pub const NODE_POINTERS: usize = (BLOCK_SIZE - NODE_HEADER) / 8;
/// Pointers in an index block.
pub const INDEX_POINTERS: u64 = (BLOCK_SIZE / 8) as u64;
pub const ENTRY_SIZE: usize = 64;
const ENTRY_HEADER: usize = 18;
/// The longest name, in bytes of UTF-8.
pub const MAX_NAME: usize = ENTRY_SIZE - ENTRY_HEADER;
/// The root directory's node id. Ids are never 0, so 0 marks "no node".
pub const ROOT_ID: u64 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File = 1,
    Directory = 2,
}

impl Kind {
    fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            1 => Ok(Kind::File),
            2 => Ok(Kind::Directory),
            _ => Err(Error::Corrupt),
        }
    }
}

/// Which version of the file system a slot holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Superblock {
    /// Counts commits; the valid slot with the highest one wins.
    pub generation: u64,
    pub block_count: u64,
    /// The root directory's node block.
    pub root: u64,
    /// The id the next new node gets.
    pub next_id: u64,
}

const CHECKSUMMED: usize = 40;

impl Superblock {
    pub fn encode(&self) -> Block {
        let mut block = [0; BLOCK_SIZE];
        block[..8].copy_from_slice(&MAGIC);
        put(&mut block, 8, self.generation);
        put(&mut block, 16, self.block_count);
        put(&mut block, 24, self.root);
        put(&mut block, 32, self.next_id);
        let checksum = fnv1a(&block[..CHECKSUMMED]);
        put(&mut block, CHECKSUMMED, checksum);
        block
    }

    /// `None` unless the magic and the checksum are right – a slot torn by
    /// a crash in the middle of writing it doesn't count.
    pub fn decode(block: &Block) -> Option<Self> {
        let valid = block[..8] == MAGIC && get(block, CHECKSUMMED) == fnv1a(&block[..CHECKSUMMED]);
        valid.then(|| Self {
            generation: get(block, 8),
            block_count: get(block, 16),
            root: get(block, 24),
            next_id: get(block, 32),
        })
    }
}

/// A file or directory, as stored in its node block.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Node {
    pub kind: Kind,
    /// Levels of index blocks between the node and its data blocks.
    pub depth: u8,
    pub id: u64,
    /// In bytes.
    pub size: u64,
    pub pointers: [u64; NODE_POINTERS],
}

impl Node {
    pub fn new(kind: Kind, id: u64) -> Self {
        Self {
            kind,
            depth: 0,
            id,
            size: 0,
            pointers: [0; NODE_POINTERS],
        }
    }

    pub fn encode(&self) -> Block {
        let mut block = [0; BLOCK_SIZE];
        block[..4].copy_from_slice(&NODE_MAGIC);
        block[4] = self.kind as u8;
        block[5] = self.depth;
        put(&mut block, 8, self.id);
        put(&mut block, 16, self.size);
        for (index, &pointer) in self.pointers.iter().enumerate() {
            put(&mut block, NODE_HEADER + index * 8, pointer);
        }
        block
    }

    pub fn decode(block: &Block) -> Result<Self, Error> {
        if block[..4] != NODE_MAGIC {
            return Err(Error::Corrupt);
        }
        let mut pointers = [0; NODE_POINTERS];
        for (index, pointer) in pointers.iter_mut().enumerate() {
            *pointer = get(block, NODE_HEADER + index * 8);
        }
        let node = Self {
            kind: Kind::from_byte(block[4])?,
            depth: block[5],
            id: get(block, 8),
            size: get(block, 16),
            pointers,
        };
        let too_big = node.size > capacity(node.depth).saturating_mul(BLOCK_SIZE as u64);
        if node.id == 0 || node.depth > MAX_DEPTH || too_big {
            return Err(Error::Corrupt);
        }
        Ok(node)
    }
}

/// Index levels a node may have: 4 reach far beyond any disk we'll see.
pub const MAX_DEPTH: u8 = 4;

/// How many data blocks a node of `depth` can reach.
pub fn capacity(depth: u8) -> u64 {
    INDEX_POINTERS
        .checked_pow(u32::from(depth))
        .and_then(|per_pointer| per_pointer.checked_mul(NODE_POINTERS as u64))
        .unwrap_or(u64::MAX)
}

/// Data blocks one pointer covers at `level` (0 = it points at data).
pub fn span(level: u8) -> u64 {
    INDEX_POINTERS.pow(u32::from(level))
}

/// One child of a directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    /// Where the child's node block is in this version.
    pub block: u64,
    pub id: u64,
    pub kind: Kind,
    name: [u8; MAX_NAME],
    name_length: u8,
}

impl Entry {
    pub fn new(block: u64, id: u64, kind: Kind, name: &str) -> Result<Self, Error> {
        check_name(name)?;
        let mut bytes = [0; MAX_NAME];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self {
            block,
            id,
            kind,
            name: bytes,
            name_length: name.len() as u8,
        })
    }

    /// The same child, its node now at `block`.
    pub fn moved_to(self, block: u64) -> Self {
        Self { block, ..self }
    }

    pub fn name(&self) -> &str {
        // Checked when the entry was made or read.
        core::str::from_utf8(&self.name[..usize::from(self.name_length)]).unwrap_or("?")
    }

    pub fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut bytes = [0; ENTRY_SIZE];
        put(&mut bytes, 0, self.block);
        put(&mut bytes, 8, self.id);
        bytes[16] = self.kind as u8;
        bytes[17] = self.name_length;
        bytes[ENTRY_HEADER..].copy_from_slice(&self.name);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let length = usize::from(bytes[17]);
        if length > MAX_NAME || get(bytes, 8) == 0 {
            return Err(Error::Corrupt);
        }
        let name = core::str::from_utf8(&bytes[ENTRY_HEADER..ENTRY_HEADER + length])
            .map_err(|_| Error::Corrupt)?;
        Self::new(
            get(bytes, 0),
            get(bytes, 8),
            Kind::from_byte(bytes[16])?,
            name,
        )
        .map_err(|_| Error::Corrupt)
    }
}

/// A name is 1 to `MAX_NAME` bytes, not `.` or `..`, and has no `/` and no
/// control characters (listings separate names by newlines).
pub fn check_name(name: &str) -> Result<(), Error> {
    let fine = !name.is_empty()
        && name.len() <= MAX_NAME
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|character| character == '/' || character.is_control());
    if fine { Ok(()) } else { Err(Error::BadName) }
}

pub fn get(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

pub fn put(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// FNV-1a, 64 bits: enough to tell a torn superblock from a whole one.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
