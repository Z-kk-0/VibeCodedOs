//! Strata – Hematite's file system format (DECISIONS.md, 028).
//!
//! Every change is written *next to* the old data, never over it (copy on
//! write): a changed block goes to a free block, so its node must point
//! somewhere new, so the node moves too, and so on up to the root. Only
//! then does a *commit* write a superblock that names the new root – into
//! the slot of the version before last. The disk always holds two complete
//! versions, like layers of rock; the newer one with a valid checksum is
//! the file system. A crash at any moment leaves either the old or the new
//! version, never a mix – no journal, no repair tool.
//!
//! Blocks the new version replaced still belong to the old one, which
//! stays as the fallback until the next commit overwrites its slot. Only
//! then are they free. Which blocks are free is never stored: mounting
//! walks both versions and marks what they use, so the record can't be
//! wrong after a crash.
//!
//! Pure logic over a `Disk`: the same code builds the disk image on the
//! host (`cargo xtask`), runs in the `fs` service, and is tested here –
//! crashes included.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod layout;
#[cfg(test)]
mod tests;

pub use layout::{Entry, Kind, MAX_NAME, ROOT_ID, check_name};

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use layout::{
    ENTRY_SIZE, INDEX_POINTERS, Node, SUPERBLOCK_SLOTS, Superblock, capacity, get, put, span,
};

/// Blocks are as big as a page, so a block is a page of memory.
pub const BLOCK_SIZE: usize = 4096;
pub type Block = [u8; BLOCK_SIZE];

/// Something that stores blocks: a ramdisk today, a real disk later.
pub trait Disk {
    fn block_count(&self) -> u64;
    fn read(&mut self, block: u64, into: &mut Block) -> Result<(), DiskError>;
    fn write(&mut self, block: u64, from: &Block) -> Result<(), DiskError>;
    /// Returns once everything written before is on the medium: a commit
    /// needs its blocks there before the superblock that names them.
    fn flush(&mut self) -> Result<(), DiskError>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiskError;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NotFound,
    Exists,
    NotADirectory,
    NotAFile,
    NotEmpty,
    BadName,
    NoSpace,
    /// No valid superblock: not a Strata disk.
    NoFileSystem,
    /// The disk holds something that can't be: a broken node, a block used
    /// twice.
    Corrupt,
    /// The disk failed. After a failed commit the file system refuses all
    /// changes: it can't know which version the disk now holds.
    Disk,
}

impl From<DiskError> for Error {
    fn from(_: DiskError) -> Self {
        Error::Disk
    }
}

/// Where a node is in the working version, and whose child it is.
#[derive(Clone, Copy)]
struct Place {
    block: u64,
    /// 0 for the root.
    parent: u64,
}

pub struct FileSystem<D: Disk> {
    disk: D,
    block_count: u64,
    /// Of the last commit.
    generation: u64,
    /// The working version's root node block.
    root: u64,
    next_id: u64,
    nodes: BTreeMap<u64, Place>,
    /// Blocks nobody may take: the last two versions' and the fresh ones.
    used: Bitmap,
    /// Taken since the last commit. No version names them yet, so they
    /// may be overwritten in place, and freed at once.
    fresh: BTreeSet<u64>,
    /// The last commit's blocks this transaction replaced.
    released: Vec<u64>,
    /// Replaced by the last commit: the version before it still uses them.
    pending: Vec<u64>,
    broken: bool,
}

impl<D: Disk> FileSystem<D> {
    /// Makes an empty file system on `disk` – whatever it held is gone.
    pub fn format(mut disk: D) -> Result<Self, Error> {
        let block_count = disk.block_count();
        if block_count < SUPERBLOCK_SLOTS + 1 {
            return Err(Error::NoSpace);
        }
        let root = SUPERBLOCK_SLOTS;
        disk.write(0, &[0; BLOCK_SIZE])?;
        disk.write(root, &Node::new(Kind::Directory, ROOT_ID).encode())?;
        disk.flush()?;
        let superblock = Superblock {
            generation: 1,
            block_count,
            root,
            next_id: ROOT_ID + 1,
        };
        disk.write(1, &superblock.encode())?;
        disk.flush()?;
        Self::mount(disk)
    }

    /// Opens the file system on `disk`: the newest valid version.
    pub fn mount(mut disk: D) -> Result<Self, Error> {
        let mut slots = [None; SUPERBLOCK_SLOTS as usize];
        let mut block = [0; BLOCK_SIZE];
        for (slot, found) in slots.iter_mut().enumerate() {
            disk.read(slot as u64, &mut block)?;
            *found = Superblock::decode(&block)
                .filter(|superblock| superblock.block_count <= disk.block_count());
        }
        let (current, previous) = match slots {
            [Some(a), Some(b)] if a.generation >= b.generation => (a, Some(b)),
            [Some(a), Some(b)] => (b, Some(a)),
            [Some(only), None] | [None, Some(only)] => (only, None),
            [None, None] => return Err(Error::NoFileSystem),
        };
        let mut fs = Self {
            disk,
            block_count: current.block_count,
            generation: current.generation,
            root: current.root,
            next_id: current.next_id,
            nodes: BTreeMap::new(),
            used: Bitmap::new(current.block_count),
            fresh: BTreeSet::new(),
            released: Vec::new(),
            pending: Vec::new(),
            broken: false,
        };
        for slot in 0..SUPERBLOCK_SLOTS {
            fs.used.set(slot);
        }
        fs.walk(current.root, 0, true)?;
        if fs.nodes.keys().any(|&id| id >= fs.next_id) {
            return Err(Error::Corrupt);
        }
        // The fallback's blocks stay untouched until the next commit. If it
        // is unreadable it is no fallback: then it protects nothing.
        if let Some(previous) = previous {
            let mut protected = Bitmap::new(fs.block_count);
            if fs.walk_other(previous.root, &mut protected).is_ok() {
                for block in protected.ones() {
                    if !fs.used.get(block) {
                        fs.used.set(block);
                        fs.pending.push(block);
                    }
                }
            }
        }
        Ok(fs)
    }

    /// Gives the disk back.
    pub fn into_disk(self) -> D {
        self.disk
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn free_blocks(&self) -> u64 {
        self.block_count - self.used.count()
    }

    pub fn block_count(&self) -> u64 {
        self.block_count
    }

    pub fn kind(&mut self, id: u64) -> Result<Kind, Error> {
        Ok(self.node(id)?.kind)
    }

    /// In bytes.
    pub fn size(&mut self, id: u64) -> Result<u64, Error> {
        Ok(self.node(id)?.size)
    }

    /// Whether the node still exists (a removed one doesn't).
    pub fn exists(&self, id: u64) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Reads from `offset` into `into`; returns how many bytes there were.
    pub fn read(&mut self, id: u64, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        let node = self.node(id)?;
        if node.kind != Kind::File {
            return Err(Error::NotAFile);
        }
        self.read_node(&node, offset, into)
    }

    /// Writes `data` at `offset`, growing the file if needed (a gap reads
    /// as zeros). One commit: all of it is there after a crash, or none.
    pub fn write(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.transaction(|fs| {
            if fs.node(id)?.kind != Kind::File {
                return Err(Error::NotAFile);
            }
            fs.write_bytes(id, offset, data)
        })
    }

    /// Makes the file empty.
    pub fn clear(&mut self, id: u64) -> Result<(), Error> {
        self.transaction(|fs| {
            let mut node = fs.node(id)?;
            if node.kind != Kind::File {
                return Err(Error::NotAFile);
            }
            fs.release_contents(&node)?;
            node.pointers = [0; layout::NODE_POINTERS];
            node.depth = 0;
            node.size = 0;
            fs.store_node(id, &node)
        })
    }

    /// The children of a directory, in the order they were made (a removed
    /// child's place is taken by the last one).
    pub fn list(&mut self, directory: u64) -> Result<Vec<Entry>, Error> {
        let node = self.node(directory)?;
        if node.kind != Kind::Directory {
            return Err(Error::NotADirectory);
        }
        let mut bytes = vec![0; node.size as usize];
        self.read_node(&node, 0, &mut bytes)?;
        bytes
            .as_chunks::<ENTRY_SIZE>()
            .0
            .iter()
            .map(|entry| Entry::decode(entry))
            .collect()
    }

    pub fn find(&mut self, directory: u64, name: &str) -> Result<Entry, Error> {
        self.list(directory)?
            .into_iter()
            .find(|entry| entry.name() == name)
            .ok_or(Error::NotFound)
    }

    /// A new, empty file or directory in `directory`; returns its id.
    pub fn create(&mut self, directory: u64, name: &str, kind: Kind) -> Result<u64, Error> {
        check_name(name)?;
        self.transaction(|fs| {
            match fs.find(directory, name) {
                Ok(_) => return Err(Error::Exists),
                Err(Error::NotFound) => {}
                Err(error) => return Err(error),
            }
            let id = fs.next_id;
            fs.next_id += 1;
            let block = fs.allocate()?;
            fs.disk.write(block, &Node::new(kind, id).encode())?;
            fs.nodes.insert(
                id,
                Place {
                    block,
                    parent: directory,
                },
            );
            let size = fs.node(directory)?.size;
            fs.write_bytes(
                directory,
                size,
                &Entry::new(block, id, kind, name)?.encode(),
            )?;
            Ok(id)
        })
    }

    /// Removes a file, or an empty directory.
    pub fn remove(&mut self, directory: u64, name: &str) -> Result<(), Error> {
        self.transaction(|fs| {
            let entries = fs.list(directory)?;
            let at = entries
                .iter()
                .position(|entry| entry.name() == name)
                .ok_or(Error::NotFound)?;
            let child = fs.node(entries[at].id)?;
            if child.kind == Kind::Directory && child.size > 0 {
                return Err(Error::NotEmpty);
            }
            fs.release_contents(&child)?;
            let place = fs.nodes.remove(&child.id).ok_or(Error::Corrupt)?;
            fs.drop_block(place.block);
            // The last entry takes the gap; the old last place is zeroed, so
            // everything past a node's size stays zero.
            let last = entries.len() - 1;
            if at != last {
                fs.write_bytes(directory, (at * ENTRY_SIZE) as u64, &entries[last].encode())?;
            }
            let end = (last * ENTRY_SIZE) as u64;
            fs.write_bytes(directory, end, &[0; ENTRY_SIZE])?;
            let mut node = fs.node(directory)?;
            node.size = end;
            fs.store_node(directory, &node)
        })
    }

    // --- Transactions ---------------------------------------------------

    /// Runs `work` as one commit. If it fails, the working version is put
    /// back as it was: blocks it took are free again, nothing changed.
    fn transaction<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.broken {
            return Err(Error::Disk);
        }
        let saved = (self.root, self.next_id, self.nodes.clone());
        let result = work(self).and_then(|value| self.commit().map(|()| value));
        if result.is_err() && !self.broken {
            for block in core::mem::take(&mut self.fresh) {
                self.used.clear(block);
            }
            self.released.clear();
            (self.root, self.next_id, self.nodes) = saved;
        }
        result
    }

    fn commit(&mut self) -> Result<(), Error> {
        if self.fresh.is_empty() && self.released.is_empty() {
            return Ok(()); // nothing changed
        }
        let superblock = Superblock {
            generation: self.generation + 1,
            block_count: self.block_count,
            root: self.root,
            next_id: self.next_id,
        };
        // New blocks first, then the superblock that names them: in this
        // order a crash can't leave a superblock pointing at nothing.
        self.disk.flush()?;
        let slot = superblock.generation % SUPERBLOCK_SLOTS;
        let written = self
            .disk
            .write(slot, &superblock.encode())
            .and_then(|()| self.disk.flush());
        if written.is_err() {
            self.broken = true;
            return Err(Error::Disk);
        }
        self.generation = superblock.generation;
        // The slot just overwritten held the version before last: what only
        // it used is free now. What this commit replaced is kept, for the
        // version that is the fallback now.
        for block in core::mem::take(&mut self.pending) {
            self.used.clear(block);
        }
        self.pending = core::mem::take(&mut self.released);
        self.fresh.clear();
        Ok(())
    }

    // --- Blocks ---------------------------------------------------------

    fn allocate(&mut self) -> Result<u64, Error> {
        let block = self.used.first_clear().ok_or(Error::NoSpace)?;
        self.used.set(block);
        self.fresh.insert(block);
        Ok(block)
    }

    /// The block is no longer part of the working version.
    fn drop_block(&mut self, block: u64) {
        if self.fresh.remove(&block) {
            self.used.clear(block);
        } else {
            self.released.push(block);
        }
    }

    /// Where to write a new version of `block`: the block itself if it is
    /// fresh, a free one if a committed version uses it.
    fn writable(&mut self, block: u64) -> Result<u64, Error> {
        if self.fresh.contains(&block) {
            return Ok(block);
        }
        let new = self.allocate()?;
        self.drop_block(block);
        Ok(new)
    }

    fn read_block(&mut self, block: u64) -> Result<Block, Error> {
        if block >= self.block_count {
            return Err(Error::Corrupt);
        }
        let mut data = [0; BLOCK_SIZE];
        self.disk.read(block, &mut data)?;
        Ok(data)
    }

    // --- Nodes ----------------------------------------------------------

    fn node(&mut self, id: u64) -> Result<Node, Error> {
        let place = *self.nodes.get(&id).ok_or(Error::NotFound)?;
        let node = Node::decode(&self.read_block(place.block)?)?;
        if node.id != id {
            return Err(Error::Corrupt);
        }
        Ok(node)
    }

    /// Writes the node's new version and points its parent at it – which
    /// changes the parent, and so on up to the root.
    fn store_node(&mut self, id: u64, node: &Node) -> Result<(), Error> {
        let place = *self.nodes.get(&id).ok_or(Error::NotFound)?;
        let block = self.writable(place.block)?;
        self.disk.write(block, &node.encode())?;
        if block == place.block {
            return Ok(());
        }
        self.nodes.insert(id, Place { block, ..place });
        if place.parent == 0 {
            self.root = block;
            return Ok(());
        }
        let entries = self.list(place.parent)?;
        let at = entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or(Error::Corrupt)?;
        let moved = entries[at].moved_to(block);
        self.write_bytes(place.parent, (at * ENTRY_SIZE) as u64, &moved.encode())
    }

    fn read_node(&mut self, node: &Node, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        let available = node.size.saturating_sub(offset).min(into.len() as u64) as usize;
        let mut done = 0;
        while done < available {
            let position = offset + done as u64;
            let in_block = (position % BLOCK_SIZE as u64) as usize;
            let length = (BLOCK_SIZE - in_block).min(available - done);
            let target = &mut into[done..done + length];
            match self.data_block(node, position / BLOCK_SIZE as u64)? {
                0 => target.fill(0),
                block => {
                    target.copy_from_slice(&self.read_block(block)?[in_block..in_block + length])
                }
            }
            done += length;
        }
        Ok(available)
    }

    fn write_bytes(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let mut node = self.node(id)?;
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::NoSpace)?;
        let mut done = 0;
        while done < data.len() {
            let position = offset + done as u64;
            let index = position / BLOCK_SIZE as u64;
            let in_block = (position % BLOCK_SIZE as u64) as usize;
            let length = (BLOCK_SIZE - in_block).min(data.len() - done);
            let mut content = match self.data_block(&node, index)? {
                0 => [0; BLOCK_SIZE],
                block => self.read_block(block)?,
            };
            content[in_block..in_block + length].copy_from_slice(&data[done..done + length]);
            self.put_block(&mut node, index, &content)?;
            done += length;
        }
        node.size = node.size.max(end);
        self.store_node(id, &node)
    }

    /// The data block at `index`, 0 for a hole.
    fn data_block(&mut self, node: &Node, index: u64) -> Result<u64, Error> {
        if index >= capacity(node.depth) {
            return Ok(0);
        }
        let per_pointer = span(node.depth);
        let mut pointer = node.pointers[(index / per_pointer) as usize];
        let mut index = index % per_pointer;
        for level in (0..node.depth).rev() {
            if pointer == 0 {
                return Ok(0);
            }
            let below = span(level);
            pointer = get(&self.read_block(pointer)?, (index / below) as usize * 8);
            index %= below;
        }
        Ok(pointer)
    }

    /// Writes `content` as the data block at `index`, copying every block
    /// on the way down (the node itself is the caller's to store).
    fn put_block(&mut self, node: &mut Node, index: u64, content: &Block) -> Result<(), Error> {
        while index >= capacity(node.depth) {
            self.deepen(node)?;
        }
        let per_pointer = span(node.depth);
        let slot = (index / per_pointer) as usize;
        node.pointers[slot] = self.put_below(
            node.pointers[slot],
            node.depth,
            index % per_pointer,
            content,
        )?;
        Ok(())
    }

    fn put_below(
        &mut self,
        pointer: u64,
        level: u8,
        index: u64,
        content: &Block,
    ) -> Result<u64, Error> {
        let mut data = match level {
            0 => *content,
            _ if pointer == 0 => [0; BLOCK_SIZE],
            _ => self.read_block(pointer)?,
        };
        if level > 0 {
            let below = span(level - 1);
            let at = (index / below) as usize * 8;
            let child = self.put_below(get(&data, at), level - 1, index % below, content)?;
            put(&mut data, at, child);
        }
        let block = if pointer == 0 {
            self.allocate()?
        } else {
            self.writable(pointer)?
        };
        self.disk.write(block, &data)?;
        Ok(block)
    }

    /// One more level of index blocks: the node's pointers move into a new
    /// index block, which becomes its first pointer.
    fn deepen(&mut self, node: &mut Node) -> Result<(), Error> {
        if node.depth == layout::MAX_DEPTH {
            return Err(Error::NoSpace);
        }
        if node.pointers.iter().any(|&pointer| pointer != 0) {
            let mut index = [0; BLOCK_SIZE];
            for (at, &pointer) in node.pointers.iter().enumerate() {
                put(&mut index, at * 8, pointer);
            }
            let block = self.allocate()?;
            self.disk.write(block, &index)?;
            node.pointers = [0; layout::NODE_POINTERS];
            node.pointers[0] = block;
        }
        node.depth += 1;
        Ok(())
    }

    /// Every block below the node (not the node block itself).
    fn release_contents(&mut self, node: &Node) -> Result<(), Error> {
        let mut blocks = Vec::new();
        for &pointer in &node.pointers {
            self.collect(pointer, node.depth, &mut blocks)?;
        }
        for block in blocks {
            self.drop_block(block);
        }
        Ok(())
    }

    fn collect(&mut self, pointer: u64, level: u8, into: &mut Vec<u64>) -> Result<(), Error> {
        if pointer == 0 {
            return Ok(());
        }
        into.push(pointer);
        if level > 0 {
            let index = self.read_block(pointer)?;
            for at in 0..INDEX_POINTERS as usize {
                self.collect(get(&index, at * 8), level - 1, into)?;
            }
        }
        Ok(())
    }

    // --- Mounting -------------------------------------------------------

    /// Marks every block of the tree at `block` as used (each only once –
    /// a block used twice is corruption) and, if `record`, learns where
    /// every node is.
    fn walk(&mut self, block: u64, parent: u64, record: bool) -> Result<(), Error> {
        let node = Node::decode(&self.read_block(block)?)?;
        let mut blocks = vec![block];
        for &pointer in &node.pointers {
            self.collect(pointer, node.depth, &mut blocks)?;
        }
        for block in blocks {
            if block < SUPERBLOCK_SLOTS || block >= self.block_count || self.used.get(block) {
                return Err(Error::Corrupt);
            }
            self.used.set(block);
        }
        if record
            && self
                .nodes
                .insert(node.id, Place { block, parent })
                .is_some()
        {
            return Err(Error::Corrupt);
        }
        if node.kind == Kind::Directory {
            let mut bytes = vec![0; node.size as usize];
            self.read_node(&node, 0, &mut bytes)?;
            for entry in bytes.as_chunks::<ENTRY_SIZE>().0 {
                let entry = Entry::decode(entry)?;
                let child = Node::decode(&self.read_block(entry.block)?)?;
                if child.id != entry.id || child.kind != entry.kind {
                    return Err(Error::Corrupt);
                }
                self.walk(entry.block, node.id, record)?;
            }
        }
        Ok(())
    }

    /// The same for the fallback version, into `protected`: its blocks may
    /// be shared with the current version, so nothing is checked twice.
    fn walk_other(&mut self, root: u64, protected: &mut Bitmap) -> Result<(), Error> {
        let mut stack = vec![root];
        while let Some(block) = stack.pop() {
            if block >= self.block_count || protected.get(block) {
                return Err(Error::Corrupt);
            }
            let node = Node::decode(&self.read_block(block)?)?;
            let mut blocks = vec![block];
            for &pointer in &node.pointers {
                self.collect(pointer, node.depth, &mut blocks)?;
            }
            for &block in &blocks {
                if block >= self.block_count {
                    return Err(Error::Corrupt);
                }
                protected.set(block);
            }
            if node.kind == Kind::Directory {
                let mut bytes = vec![0; node.size as usize];
                self.read_node(&node, 0, &mut bytes)?;
                for entry in bytes.as_chunks::<ENTRY_SIZE>().0 {
                    stack.push(Entry::decode(entry)?.block);
                }
            }
        }
        Ok(())
    }
}

/// One bit per block.
struct Bitmap {
    words: Vec<u64>,
    length: u64,
}

impl Bitmap {
    fn new(length: u64) -> Self {
        Self {
            words: vec![0; length.div_ceil(64) as usize],
            length,
        }
    }

    fn get(&self, bit: u64) -> bool {
        self.words[(bit / 64) as usize] & 1 << (bit % 64) != 0
    }

    fn set(&mut self, bit: u64) {
        self.words[(bit / 64) as usize] |= 1 << (bit % 64);
    }

    fn clear(&mut self, bit: u64) {
        self.words[(bit / 64) as usize] &= !(1 << (bit % 64));
    }

    fn count(&self) -> u64 {
        self.words
            .iter()
            .map(|word| u64::from(word.count_ones()))
            .sum()
    }

    fn first_clear(&self) -> Option<u64> {
        let (at, word) = self
            .words
            .iter()
            .enumerate()
            .find(|(_, word)| **word != u64::MAX)?;
        let bit = at as u64 * 64 + u64::from(word.trailing_ones());
        (bit < self.length).then_some(bit)
    }

    fn ones(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.length).filter(|&bit| self.get(bit))
    }
}
