//! The file commands (DECISIONS.md, 028): `ls`, `cat`, `echo … > file`,
//! `mkdir`, `rm`, `cd`, `pwd`.
//!
//! The shell holds a handle to its home directory and nothing above it.
//! `cd` opens a child and keeps the handles on a stack; `cd ..` drops the
//! top one – there is no other way up, and above home there is nothing.
//! Names are single names in the current directory: there are no paths.

use alloc::string::String;
use alloc::vec::Vec;
use userlib::files::{Directory, File, RIGHT_READ, RIGHTS_ALL};
use userlib::{Error, Memory, abi, println};

pub struct Place {
    home: Directory,
    /// The directories `cd` went into, innermost last.
    below: Vec<(String, Directory)>,
}

impl Place {
    pub fn new(home: Directory) -> Self {
        Self {
            home,
            below: Vec::new(),
        }
    }

    fn current(&self) -> &Directory {
        self.below
            .last()
            .map_or(&self.home, |(_, directory)| directory)
    }

    pub fn pwd(&self) {
        let mut path = String::from("~");
        for (name, _) in &self.below {
            path.push('/');
            path.push_str(name);
        }
        println!("{path}");
    }

    pub fn cd(&mut self, name: &str) {
        match name {
            "" => self.below.clear(),
            ".." => {
                if self.below.pop().is_none() {
                    println!("cd: home is as far up as I can go.");
                }
            }
            name => match self.current().open_directory(name, RIGHTS_ALL) {
                Ok(directory) => self.below.push((String::from(name), directory)),
                Err(error) => complain("cd", name, error),
            },
        }
    }

    pub fn ls(&self, name: &str) {
        let opened;
        let directory = if name.is_empty() {
            self.current()
        } else {
            match self.current().open_directory(name, RIGHT_READ) {
                Ok(directory) => {
                    opened = directory;
                    &opened
                }
                Err(error) => return complain("ls", name, error),
            }
        };
        match directory.list() {
            Ok(entries) if entries.is_empty() => println!("(empty)"),
            Ok(entries) => {
                for entry in entries {
                    if entry.is_directory {
                        println!("{}/", entry.name);
                    } else {
                        println!("{}  ({} bytes)", entry.name, entry.size);
                    }
                }
            }
            Err(error) => complain("ls", name, error),
        }
    }

    pub fn cat(&self, name: &str) {
        let text = self
            .current()
            .open_file(name, RIGHT_READ)
            .and_then(|file| file.read_all());
        let (memory, length) = match text {
            Ok(read) => read,
            Err(error) => return complain("cat", name, error),
        };
        match core::str::from_utf8(&memory.bytes()[..length]) {
            Ok(text) => text.lines().for_each(|line| println!("{line}")),
            Err(_) => println!("cat: {name}: not text ({length} bytes)."),
        }
    }

    pub fn mkdir(&self, name: &str) {
        if let Err(error) = self.current().create_directory(name) {
            complain("mkdir", name, error);
        }
    }

    pub fn rm(&self, name: &str) {
        if let Err(error) = self.current().remove(name) {
            complain("rm", name, error);
        }
    }

    /// `echo text > name` (replace) or `>> name` (append): the text and a
    /// newline go into the file, which is made if it isn't there.
    pub fn write(&self, name: &str, text: &str, append: bool) {
        if let Err(error) = self.write_file(name, text, append) {
            complain("echo", name, error);
        }
    }

    fn write_file(&self, name: &str, text: &str, append: bool) -> Result<(), Error> {
        let file = match self.current().open_file(name, RIGHTS_ALL) {
            Ok(file) => file,
            Err(Error(abi::ERROR_NOT_FOUND)) => self.current().create_file(name)?,
            Err(error) => return Err(error),
        };
        let line = alloc::format!("{text}\n");
        let mut memory = Memory::new((line.len() as u64).div_ceil(abi::PAGE_SIZE))?;
        memory.bytes_mut()[..line.len()].copy_from_slice(line.as_bytes());
        let offset = if append {
            file.size()?
        } else {
            replace(&file)?
        };
        file.write(offset, &memory, line.len())
    }
}

/// Empties the file; writing starts at 0.
fn replace(file: &File) -> Result<u64, Error> {
    file.clear().map(|()| 0)
}

fn complain(command: &str, name: &str, error: Error) {
    match error.0 {
        abi::ERROR_WRONG_KIND => println!("{command}: {name}: wrong kind (file or directory?)."),
        _ => println!("{command}: {name}: {error:?}."),
    }
}
