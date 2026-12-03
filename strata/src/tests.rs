use super::*;
use alloc::string::String;

/// A disk in memory that can lose power: after `writes_left` writes, every
/// further write is silently lost – as if the machine died right there.
#[derive(Clone)]
struct MemoryDisk {
    blocks: Vec<Block>,
    writes_left: Option<usize>,
    writes: usize,
}

impl MemoryDisk {
    fn new(blocks: u64) -> Self {
        Self {
            blocks: vec![[0; BLOCK_SIZE]; blocks as usize],
            writes_left: None,
            writes: 0,
        }
    }
}

impl Disk for MemoryDisk {
    fn block_count(&self) -> u64 {
        self.blocks.len() as u64
    }

    fn read(&mut self, block: u64, into: &mut Block) -> Result<(), DiskError> {
        *into = *self.blocks.get(block as usize).ok_or(DiskError)?;
        Ok(())
    }

    fn write(&mut self, block: u64, from: &Block) -> Result<(), DiskError> {
        self.writes += 1;
        match &mut self.writes_left {
            Some(0) => return Ok(()), // the power is gone
            Some(left) => *left -= 1,
            None => {}
        }
        *self.blocks.get_mut(block as usize).ok_or(DiskError)? = *from;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DiskError> {
        Ok(())
    }
}

fn fresh(blocks: u64) -> FileSystem<MemoryDisk> {
    FileSystem::format(MemoryDisk::new(blocks)).unwrap()
}

fn read_all(fs: &mut FileSystem<MemoryDisk>, id: u64) -> Vec<u8> {
    let mut bytes = vec![0; fs.size(id).unwrap() as usize];
    assert_eq!(fs.read(id, 0, &mut bytes).unwrap(), bytes.len());
    bytes
}

/// Everything in the file system, as (path, contents) – for comparing.
fn snapshot(fs: &mut FileSystem<MemoryDisk>) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut stack = vec![(String::new(), ROOT_ID)];
    while let Some((path, directory)) = stack.pop() {
        for entry in fs.list(directory).unwrap() {
            let path = alloc::format!("{path}/{}", entry.name());
            match entry.kind {
                Kind::File => found.push((path, read_all(fs, entry.id))),
                Kind::Directory => {
                    found.push((path.clone(), Vec::new()));
                    stack.push((path, entry.id));
                }
            }
        }
    }
    found.sort();
    found
}

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[test]
fn an_empty_file_system_mounts_again() {
    let mut fs = fresh(64);
    assert!(fs.list(ROOT_ID).unwrap().is_empty());
    let mut fs = FileSystem::mount(fs.into_disk()).unwrap();
    assert!(fs.list(ROOT_ID).unwrap().is_empty());
    assert_eq!(fs.generation(), 1);
}

#[test]
fn a_blank_disk_is_no_file_system() {
    assert_eq!(
        FileSystem::mount(MemoryDisk::new(16)).err(),
        Some(Error::NoFileSystem)
    );
}

#[test]
fn files_and_directories_survive_a_remount() {
    let mut fs = fresh(256);
    let bin = fs.create(ROOT_ID, "bin", Kind::Directory).unwrap();
    let hello = fs.create(bin, "hello", Kind::File).unwrap();
    fs.write(hello, 0, b"Hello, disk!").unwrap();
    let note = fs.create(ROOT_ID, "note.txt", Kind::File).unwrap();
    fs.write(note, 0, &pattern(10_000, 7)).unwrap();

    let mut fs = FileSystem::mount(fs.into_disk()).unwrap();
    let bin = fs.find(ROOT_ID, "bin").unwrap();
    assert_eq!(bin.kind, Kind::Directory);
    let hello = fs.find(bin.id, "hello").unwrap();
    assert_eq!(read_all(&mut fs, hello.id), b"Hello, disk!");
    let note = fs.find(ROOT_ID, "note.txt").unwrap();
    assert_eq!(read_all(&mut fs, note.id), pattern(10_000, 7));
}

#[test]
fn writes_in_the_middle_append_and_leave_holes() {
    let mut fs = fresh(256);
    let file = fs.create(ROOT_ID, "f", Kind::File).unwrap();
    fs.write(file, 0, b"abcdef").unwrap();
    fs.write(file, 2, b"XY").unwrap();
    assert_eq!(read_all(&mut fs, file), b"abXYef");
    fs.write(file, 6, b"gh").unwrap();
    assert_eq!(read_all(&mut fs, file), b"abXYefgh");
    // Far past the end: the gap reads as zeros and costs no blocks.
    let free = fs.free_blocks();
    fs.write(file, 100_000, b"!").unwrap();
    let bytes = read_all(&mut fs, file);
    assert_eq!(bytes.len(), 100_001);
    assert!(bytes[8..100_000].iter().all(|&byte| byte == 0));
    assert!(free - fs.free_blocks() < 6);
    // Reading past the end gives what there is.
    let mut tail = [0; 10];
    assert_eq!(fs.read(file, 99_999, &mut tail).unwrap(), 2);
    assert_eq!(&tail[..2], b"\0!");
}

#[test]
fn big_files_grow_index_levels() {
    // More data blocks than a node has pointers: one level of index blocks.
    let length = (layout::NODE_POINTERS + 3) * BLOCK_SIZE + 123;
    let mut fs = fresh(1200);
    let file = fs.create(ROOT_ID, "big", Kind::File).unwrap();
    fs.write(file, 0, &pattern(length, 1)).unwrap();
    assert_eq!(read_all(&mut fs, file), pattern(length, 1));
    let mut fs = FileSystem::mount(fs.into_disk()).unwrap();
    let file = fs.find(ROOT_ID, "big").unwrap().id;
    assert_eq!(read_all(&mut fs, file), pattern(length, 1));
    // Growing a file that already has data keeps the data.
    let small = fs.create(ROOT_ID, "small", Kind::File).unwrap();
    fs.write(small, 0, b"first").unwrap();
    fs.write(small, (layout::NODE_POINTERS * BLOCK_SIZE) as u64, b"far")
        .unwrap();
    let mut start = [0; 5];
    fs.read(small, 0, &mut start).unwrap();
    assert_eq!(&start, b"first");
}

#[test]
fn names_are_checked_and_unique() {
    let mut fs = fresh(64);
    for bad in ["", ".", "..", "a/b", "new\nline", &"x".repeat(MAX_NAME + 1)] {
        assert_eq!(
            fs.create(ROOT_ID, bad, Kind::File),
            Err(Error::BadName),
            "{bad:?}"
        );
    }
    fs.create(ROOT_ID, &"y".repeat(MAX_NAME), Kind::File)
        .unwrap();
    fs.create(ROOT_ID, "ä", Kind::File).unwrap();
    assert_eq!(fs.create(ROOT_ID, "ä", Kind::Directory), Err(Error::Exists));
}

#[test]
fn kinds_are_respected() {
    let mut fs = fresh(64);
    let file = fs.create(ROOT_ID, "f", Kind::File).unwrap();
    let directory = fs.create(ROOT_ID, "d", Kind::Directory).unwrap();
    assert_eq!(fs.create(file, "x", Kind::File), Err(Error::NotADirectory));
    assert_eq!(fs.list(file).err(), Some(Error::NotADirectory));
    assert_eq!(fs.write(directory, 0, b"x"), Err(Error::NotAFile));
    assert_eq!(fs.read(directory, 0, &mut [0; 4]), Err(Error::NotAFile));
}

#[test]
fn removing_keeps_the_others_and_refuses_full_directories() {
    let mut fs = fresh(256);
    let directory = fs.create(ROOT_ID, "d", Kind::Directory).unwrap();
    let ids: Vec<u64> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            let id = fs.create(directory, name, Kind::File).unwrap();
            fs.write(id, 0, name.as_bytes()).unwrap();
            id
        })
        .collect();
    assert_eq!(fs.remove(ROOT_ID, "d"), Err(Error::NotEmpty));
    fs.remove(directory, "a").unwrap();
    assert!(!fs.exists(ids[0]));
    let names: Vec<String> = fs
        .list(directory)
        .unwrap()
        .iter()
        .map(|entry| entry.name().into())
        .collect();
    assert_eq!(names, ["c", "b"]); // the last one took the gap
    assert_eq!(read_all(&mut fs, ids[2]), b"c");
    fs.remove(directory, "b").unwrap();
    fs.remove(directory, "c").unwrap();
    assert_eq!(fs.remove(directory, "c"), Err(Error::NotFound));
    fs.remove(ROOT_ID, "d").unwrap();
    assert!(fs.list(ROOT_ID).unwrap().is_empty());
    let mut fs = FileSystem::mount(fs.into_disk()).unwrap();
    assert!(fs.list(ROOT_ID).unwrap().is_empty());
}

#[test]
fn freed_blocks_come_back_one_commit_later() {
    let mut fs = fresh(256);
    let keep = fs.create(ROOT_ID, "keep", Kind::File).unwrap();
    fs.write(keep, 0, b"x").unwrap();
    fs.write(keep, 0, b"y").unwrap(); // settle: the fallback is this file too
    let baseline = fs.free_blocks();
    for round in 0..50 {
        let file = fs.create(ROOT_ID, "temp", Kind::File).unwrap();
        fs.write(file, 0, &pattern(20_000, round)).unwrap();
        fs.clear(file).unwrap();
        fs.write(file, 0, b"short").unwrap();
        fs.remove(ROOT_ID, "temp").unwrap();
        // The fallback version still holds what the last commit replaced.
        fs.write(keep, 0, b"z").unwrap();
        fs.write(keep, 0, b"y").unwrap();
        assert_eq!(fs.free_blocks(), baseline, "round {round} leaked blocks");
    }
    // Mounting finds the same free space as the running file system.
    let free = fs.free_blocks();
    let fs = FileSystem::mount(fs.into_disk()).unwrap();
    assert_eq!(fs.free_blocks(), free);
}

#[test]
fn a_full_disk_changes_nothing() {
    let mut fs = fresh(40);
    let file = fs.create(ROOT_ID, "f", Kind::File).unwrap();
    fs.write(file, 0, b"before").unwrap();
    let before = snapshot(&mut fs);
    let free = fs.free_blocks();
    assert_eq!(fs.write(file, 0, &pattern(200_000, 3)), Err(Error::NoSpace));
    assert_eq!(snapshot(&mut fs), before);
    assert_eq!(fs.free_blocks(), free);
    assert_eq!(
        fs.create(ROOT_ID, "x", Kind::File).map(|_| ()),
        Ok(()),
        "still usable"
    );
}

#[test]
fn a_torn_superblock_falls_back_to_the_version_before() {
    let mut fs = fresh(64);
    let file = fs.create(ROOT_ID, "f", Kind::File).unwrap();
    fs.write(file, 0, b"old").unwrap();
    fs.write(file, 0, b"new").unwrap();
    let slot = fs.generation() % SUPERBLOCK_SLOTS;
    let mut disk = fs.into_disk();
    disk.blocks[slot as usize][20] ^= 0xFF; // half-written
    let mut fs = FileSystem::mount(disk).unwrap();
    let file = fs.find(ROOT_ID, "f").unwrap().id;
    assert_eq!(read_all(&mut fs, file), b"old");
}

/// The promise of copy on write: lose power after any single block write
/// of an operation, and the disk holds the old state or the new one.
#[test]
fn a_crash_at_any_write_leaves_the_old_or_the_new_version() {
    let mut fs = fresh(300);
    let bin = fs.create(ROOT_ID, "bin", Kind::Directory).unwrap();
    let file = fs.create(bin, "data", Kind::File).unwrap();
    fs.write(file, 0, &pattern(30_000, 5)).unwrap();
    fs.create(ROOT_ID, "other", Kind::File).unwrap();
    let disk = fs.into_disk();

    // After the power is gone the running file system reads blocks that
    // never arrived, so in the crashing run an operation may fail: it
    // returns its error instead of panicking. A real machine would stop.
    type Operation = fn(&mut FileSystem<MemoryDisk>) -> Result<(), Error>;
    let operations: [Operation; 5] = [
        |fs| {
            let bin = fs.find(ROOT_ID, "bin")?.id;
            let file = fs.find(bin, "data")?.id;
            fs.write(file, 5_000, &pattern(9_000, 9))
        },
        |fs| fs.create(ROOT_ID, "new", Kind::Directory).map(|_| ()),
        |fs| {
            let bin = fs.find(ROOT_ID, "bin")?.id;
            fs.remove(bin, "data")
        },
        |fs| fs.remove(ROOT_ID, "other"),
        |fs| {
            let bin = fs.find(ROOT_ID, "bin")?.id;
            let file = fs.find(bin, "data")?.id;
            fs.clear(file)
        },
    ];
    for (number, operation) in operations.iter().enumerate() {
        let mut fs = FileSystem::mount(disk.clone()).unwrap();
        let old = snapshot(&mut fs);
        operation(&mut fs).unwrap();
        let new = snapshot(&mut fs);
        assert_ne!(old, new);
        let writes = fs.into_disk().writes - disk.writes;
        for crash_after in 0..=writes {
            let mut crashing = disk.clone();
            crashing.writes_left = Some(crash_after);
            let mut fs = FileSystem::mount(crashing).unwrap();
            let _ = operation(&mut fs);
            let mut disk = fs.into_disk();
            disk.writes_left = None;
            let mut fs = FileSystem::mount(disk).unwrap();
            let state = snapshot(&mut fs);
            let expected = if crash_after == writes { &new } else { &old };
            assert_eq!(
                &state, expected,
                "operation {number}, crash after {crash_after} of {writes} writes"
            );
            // And it goes on working from there.
            fs.create(ROOT_ID, "after", Kind::File).unwrap();
        }
    }
}
