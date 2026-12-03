//! The disk image (DECISIONS.md, 028): a Strata file system, made by the
//! very code the `fs` service runs (`strata`), with the programs that
//! aren't part of the boot chain and a file to read. QEMU attaches it as a
//! virtio disk; the loader finds it by its superblock and reads it whole.

use crate::Result;
use std::fs;
use std::path::Path;
use strata::{BLOCK_SIZE, Block, Disk, DiskError, FileSystem, Kind, ROOT_ID};

/// Where each program goes. `system`: services and init's checks – init
/// starts them, nobody else can. `bin`: what the shell may start.
pub const SYSTEM: [&str; 8] = [
    "dir", "shout", "vandal", "owner", "display", "keyboard", "terminal", "shell",
];
pub const BIN: [&str; 6] = ["hello", "count", "ask", "intruder", "giver", "paint"];

/// The shell's home: a file to `cat` on the first boot.
const README: &str = "Welcome to Hematite's file system.
Strata keeps two versions of everything: a crash never mixes them.
Try: ls, cat, echo text > file, mkdir, rm, cd.
";

/// Free room on top of what the files take.
const SPARE_BLOCKS: u64 = 2048; // 8 MiB

/// Builds `image` from the program binaries in `programs` (built with the
/// crate's name; `dir` is the crate `directory`).
pub fn build(programs: &Path, image: &Path) -> Result {
    let files: Vec<(&str, &str, Vec<u8>)> = SYSTEM
        .iter()
        .map(|name| ("system", *name))
        .chain(BIN.iter().map(|name| ("bin", *name)))
        .map(|(directory, name)| {
            let crate_name = if name == "dir" { "directory" } else { name };
            let path = programs.join(crate_name);
            fs::read(&path)
                .map(|bytes| (directory, name, bytes))
                .map_err(|error| format!("cannot read {}: {error}", path.display()))
        })
        .collect::<Result<_>>()?;
    let data_blocks: u64 = files
        .iter()
        .map(|(_, _, bytes)| (bytes.len() as u64).div_ceil(BLOCK_SIZE as u64))
        .sum();
    // Every file needs a node block, and an index block per 512 data blocks.
    let blocks = data_blocks + data_blocks / 256 + files.len() as u64 + SPARE_BLOCKS;

    let failed = |error: strata::Error| format!("building the disk image: {error:?}");
    let mut fs =
        FileSystem::format(ImageDisk(vec![[0; BLOCK_SIZE]; blocks as usize])).map_err(failed)?;
    let system = fs
        .create(ROOT_ID, "system", Kind::Directory)
        .map_err(failed)?;
    let bin = fs.create(ROOT_ID, "bin", Kind::Directory).map_err(failed)?;
    let home = fs
        .create(ROOT_ID, "home", Kind::Directory)
        .map_err(failed)?;
    for (directory, name, bytes) in &files {
        let directory = if *directory == "system" { system } else { bin };
        let file = fs.create(directory, name, Kind::File).map_err(failed)?;
        fs.write(file, 0, bytes).map_err(failed)?;
    }
    let readme = fs.create(home, "readme", Kind::File).map_err(failed)?;
    fs.write(readme, 0, README.as_bytes()).map_err(failed)?;

    let ImageDisk(blocks) = fs.into_disk();
    fs::write(image, blocks.as_flattened())
        .map_err(|error| format!("cannot write {}: {error}", image.display()))
}

/// The image while it is being made.
struct ImageDisk(Vec<Block>);

impl Disk for ImageDisk {
    fn block_count(&self) -> u64 {
        self.0.len() as u64
    }

    fn read(&mut self, block: u64, into: &mut Block) -> std::result::Result<(), DiskError> {
        *into = *self.0.get(block as usize).ok_or(DiskError)?;
        Ok(())
    }

    fn write(&mut self, block: u64, from: &Block) -> std::result::Result<(), DiskError> {
        *self.0.get_mut(block as usize).ok_or(DiskError)? = *from;
        Ok(())
    }

    fn flush(&mut self) -> std::result::Result<(), DiskError> {
        Ok(())
    }
}
